//! `windlass mcp`: one MCP server (stdio) in front of every running app.
//!
//! # How
//!
//! For each discovered app whose entry offers an MCP command (`mcp` in its
//! discovery entry: `<app> --socket <its socket> mcp`), the proxy starts
//! that command as a child and talks MCP to it. The child is the app's own
//! stdio server, proxying to the app's daemon, so everything the app
//! decides stays the app's: its tool groups (`--tools APP=GROUPS` passes
//! `--tools GROUPS` to it), the tools it hides, its schemas and its
//! instructions. Calls run in the app's daemon as `Caller::Mcp` named
//! after this server's own MCP client (the children are started once the
//! client has said who it is), so each app's policy, approvals and audit
//! see `mcp:claude-code`, not `mcp:windlass`.
//!
//! # Tool names
//!
//! A tool is `<app>.<tool>`: `quarry.query.run` is Quarry's `query.run`.
//! The MCP tool name rules (SEP-986, `2025-11-25`) allow
//! `A-Z a-z 0-9 _ - .`, and every app already names its tools with dotted
//! action ids, so one more dotted segment needs no mapping, reads like the
//! app's own name for the tool, and splits back at the first `.` (app
//! names have none: `windlass_protocol::mesh::valid_app_name`). The longest
//! names stay far below the 128-character limit. (`__` would also be
//! valid, but would mix two separators in one name.)
//!
//! # Lifecycle
//!
//! Apps are discovered when the client initializes, on each `tools/list`,
//! and every few seconds after that: an app that starts later is linked
//! and the client gets `notifications/tools/list_changed`. A child that
//! exits is dropped; its tools go with it. Every child runs in its own
//! process group and is killed when the proxy exits.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, ClientCapabilities, ClientConfig, Implementation,
    InitializeRequestParams, InitializeResult, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext, RunningService};
use rmcp::transport::TokioChildProcess;
use rmcp::{ClientHandler, ErrorData, Peer, RoleClient, RoleServer, ServerHandler, ServiceExt};
use windlass_protocol::mesh::{self, AppEntry};

use crate::WINDLASS;

/// How often the proxy looks for apps that started or stopped.
pub const REDISCOVER_EVERY: Duration = Duration::from_secs(3);

/// The client name used until the MCP client says its own.
pub const UNKNOWN_CLIENT: &str = "unknown";

/// What `windlass mcp` serves.
#[derive(Debug, Clone, Default)]
pub struct ProxyOptions {
    /// Tool groups per app (`--tools APP=GROUPS`), passed to the app's MCP
    /// command as `--tools GROUPS`. Apps not named get their defaults.
    pub tools: HashMap<String, String>,
    /// Only these apps (`--app NAME`, repeatable); empty: every app.
    pub only: Vec<String>,
}

impl ProxyOptions {
    fn wants(&self, entry: &AppEntry) -> bool {
        entry.mcp.is_some() && (self.only.is_empty() || self.only.contains(&entry.name))
    }
}

/// A linked app: its entry and the MCP session with its stdio server.
struct Linked {
    entry: AppEntry,
    service: RunningService<RoleClient, Child>,
}

/// Receives a child's notifications: a changed tool list is passed on to
/// our client.
#[derive(Clone)]
struct Child {
    info: Implementation,
    outer: Arc<Mutex<Option<Peer<RoleServer>>>>,
}

impl ClientHandler for Child {
    fn get_info(&self) -> ClientConfig {
        ClientConfig::new(ClientCapabilities::default(), self.info.clone())
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        let peer = self
            .outer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(peer) = peer {
            let _ = peer.notify_tool_list_changed().await;
        }
    }
}

struct State {
    client: String,
    linked: BTreeMap<String, Linked>,
}

/// The `windlass mcp` server (see the module docs).
#[derive(Clone)]
pub struct MeshProxy {
    options: Arc<ProxyOptions>,
    state: Arc<tokio::sync::Mutex<State>>,
    outer: Arc<Mutex<Option<Peer<RoleServer>>>>,
}

impl std::fmt::Debug for MeshProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MeshProxy")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl MeshProxy {
    pub fn new(options: ProxyOptions) -> Self {
        Self {
            options: Arc::new(options),
            state: Arc::new(tokio::sync::Mutex::new(State {
                client: UNKNOWN_CLIENT.to_owned(),
                linked: BTreeMap::new(),
            })),
            outer: Arc::default(),
        }
    }

    /// Serves on stdin and stdout until the client disconnects, then stops
    /// every child.
    pub async fn serve_stdio(self) -> anyhow::Result<()> {
        let running = self
            .clone()
            .serve(rmcp::transport::stdio())
            .await
            .map_err(|e| anyhow::anyhow!("the MCP handshake failed: {e}"))?;
        let watcher = tokio::spawn(self.clone().watch());
        let quit = running.waiting().await;
        watcher.abort();
        self.shutdown().await;
        quit.map_err(|e| anyhow::anyhow!("the MCP stdio server failed: {e}"))?;
        Ok(())
    }

    /// Stops every child.
    pub async fn shutdown(&self) {
        let linked = std::mem::take(&mut self.state.lock().await.linked);
        for (_, app) in linked {
            let _ = app.service.cancel().await;
        }
    }

    /// Links apps that started and drops children that exited. Returns
    /// whether the set of linked apps changed.
    async fn refresh(&self) -> bool {
        let mut state = self.state.lock().await;
        let before: Vec<String> = state.linked.keys().cloned().collect();
        state.linked.retain(|name, app| {
            let alive = !app.service.is_closed();
            if !alive {
                tracing::info!(app = %name, "the app's MCP server exited");
            }
            alive
        });
        for entry in mesh::discover() {
            if !self.options.wants(&entry) || state.linked.contains_key(&entry.name) {
                continue;
            }
            match self.link(&entry, &state.client).await {
                Ok(service) => {
                    tracing::info!(app = %entry.name, "linked");
                    state
                        .linked
                        .insert(entry.name.clone(), Linked { entry, service });
                }
                Err(e) => tracing::warn!(app = %entry.name, error = %e, "cannot link the app"),
            }
        }
        let after: Vec<&String> = state.linked.keys().collect();
        after.len() != before.len() || after.iter().zip(&before).any(|(a, b)| *a != b)
    }

    /// Starts `entry`'s MCP command and completes the MCP handshake with it
    /// as `client`.
    async fn link(
        &self,
        entry: &AppEntry,
        client: &str,
    ) -> anyhow::Result<RunningService<RoleClient, Child>> {
        let Some((program, args)) = entry.mcp.as_deref().and_then(<[String]>::split_first) else {
            anyhow::bail!("no MCP command");
        };
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        if let Some(groups) = self.options.tools.get(&entry.name) {
            cmd.args(["--tools", groups]);
        }
        let mut wrap = process_wrap::tokio::CommandWrap::from(cmd);
        wrap.wrap(process_wrap::tokio::KillOnDrop);
        wrap.wrap(process_wrap::tokio::ProcessGroup::leader());
        let (child, _) = TokioChildProcess::builder(wrap)
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| anyhow::anyhow!("cannot start `{program}`: {e}"))?;
        let handler = Child {
            info: Implementation::new(client.to_owned(), WINDLASS.version),
            outer: Arc::clone(&self.outer),
        };
        handler
            .serve(child)
            .await
            .map_err(|e| anyhow::anyhow!("`{program}` did not complete the MCP handshake: {e}"))
    }

    /// Rediscovers apps every [`REDISCOVER_EVERY`] and tells the client
    /// when the tool list changed.
    async fn watch(self) {
        loop {
            tokio::time::sleep(REDISCOVER_EVERY).await;
            if self.refresh().await {
                let peer = self
                    .outer
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone();
                if let Some(peer) = peer {
                    let _ = peer.notify_tool_list_changed().await;
                }
            }
        }
    }

    /// The server instructions: how names work, then each app's own.
    async fn instructions(&self) -> String {
        let state = self.state.lock().await;
        let mut text = String::from(
            "The tools of every Windlass app running on this computer, through one server. \
             Each tool is named `<app>.<tool>`: `quarry.query.run` is the `query.run` tool of \
             the app `quarry`. Each app's own instructions follow; the tool names they mention \
             take that prefix here. Approvals and the audit log stay each app's own: the user \
             answers them in `windlass approvals watch` or the app's own approvals view.",
        );
        if state.linked.is_empty() {
            text.push_str(
                "\n\nNo app is running yet. Its tools appear here once its daemon runs \
                 (`<app> daemon start`).",
            );
        }
        for (name, app) in &state.linked {
            text.push_str(&format!(
                "\n\n## {} (`{name}.*`, version {})",
                app.entry.display_name, app.entry.version
            ));
            if let Some(own) = app
                .service
                .peer()
                .peer_info()
                .and_then(|info| info.instructions.clone())
            {
                text.push_str("\n\n");
                text.push_str(own.trim());
            }
        }
        text
    }
}

/// `<app>.<tool>`.
pub fn mesh_tool_name(app: &str, tool: &str) -> String {
    format!("{app}.{tool}")
}

/// The app and its tool for a mesh tool name, split at the first `.`.
pub fn split_tool_name(name: &str) -> Option<(&str, &str)> {
    name.split_once('.')
        .filter(|(app, tool)| mesh::valid_app_name(app) && !tool.is_empty())
}

fn info(instructions: String) -> ServerConfig {
    ServerConfig::new(
        ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .build(),
    )
    .with_server_info(
        Implementation::new(WINDLASS.mcp_server_name, WINDLASS.version)
            .with_title(WINDLASS.display_name),
    )
    .with_instructions(instructions)
}

impl ServerHandler for MeshProxy {
    fn get_info(&self) -> ServerConfig {
        info(String::new())
    }

    /// Learns the client's name, links the running apps as that client,
    /// then answers with every app's instructions.
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, ErrorData> {
        context.peer.set_peer_info(request.clone());
        // Never in the reserved `app:` namespace: a client can't pass for
        // an app through the proxy (each app's server checks it too).
        let name = request.client_info.name.trim();
        self.state.lock().await.client = if name.is_empty() {
            UNKNOWN_CLIENT.to_owned()
        } else {
            windlass_protocol::reported_client_name(name)
        };
        *self.outer.lock().unwrap_or_else(PoisonError::into_inner) = Some(context.peer.clone());
        self.refresh().await;
        let mut result = self.negotiate_initialize(&request)?;
        result.instructions = Some(self.instructions().await);
        Ok(result)
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.refresh().await;
        let state = self.state.lock().await;
        let mut tools: Vec<Tool> = Vec::new();
        for (name, app) in &state.linked {
            match app.service.peer().list_all_tools().await {
                Ok(list) => tools.extend(list.into_iter().map(|mut tool| {
                    tool.name = Cow::Owned(mesh_tool_name(name, &tool.name));
                    tool.description = Some(Cow::Owned(match tool.description.as_deref() {
                        Some(d) if !d.is_empty() => format!("{}: {d}", app.entry.display_name),
                        _ => app.entry.display_name.clone(),
                    }));
                    tool
                })),
                Err(e) => tracing::warn!(app = %name, error = %e, "tools/list failed"),
            }
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some((app, tool)) = split_tool_name(&request.name) else {
            return Err(ErrorData::invalid_params(
                format!(
                    "unknown tool: {} (tools are named <app>.<tool>)",
                    request.name
                ),
                None,
            ));
        };
        let (app, tool) = (app.to_owned(), tool.to_owned());
        let peer = {
            let mut found = self
                .state
                .lock()
                .await
                .linked
                .get(&app)
                .map(|l| l.service.peer().clone());
            if found.is_none() {
                self.refresh().await;
                found = self
                    .state
                    .lock()
                    .await
                    .linked
                    .get(&app)
                    .map(|l| l.service.peer().clone());
            }
            found.ok_or_else(|| {
                ErrorData::invalid_params(
                    format!(
                        "unknown tool: {} (no running app named {app:?})",
                        request.name
                    ),
                    None,
                )
            })?
        };
        let mut forwarded = request;
        forwarded.name = Cow::Owned(tool);
        let call = peer.call_tool_once(forwarded);
        tokio::pin!(call);
        tokio::select! {
            result = &mut call => result.map_err(|e| {
                ErrorData::internal_error(format!("{app}: {e}"), None)
            }),
            // Dropping the call cancels it in the child.
            () = context.ct.cancelled() => Err(ErrorData::internal_error("cancelled", None)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_names_split_at_the_app() {
        assert_eq!(mesh_tool_name("quarry", "query.run"), "quarry.query.run");
        assert_eq!(
            split_tool_name("quarry.query.run"),
            Some(("quarry", "query.run"))
        );
        assert_eq!(
            split_tool_name("notes.note.list"),
            Some(("notes", "note.list"))
        );
        assert_eq!(split_tool_name("query"), None);
        assert_eq!(split_tool_name("Quarry.x"), None);
        assert_eq!(split_tool_name("quarry."), None);
    }
}
