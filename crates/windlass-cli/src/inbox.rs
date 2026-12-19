//! One approvals inbox for every app on the mesh (`windlass approvals`,
//! `<program> approvals --all-apps`): the pending approvals of every
//! discovered app (`windlass_protocol::mesh`), labeled by app, each
//! answered through its own app's daemon, so each app's policy and audit
//! still apply. Opt-in: the per-app `approvals` commands stay as they are.
//!
//! Approval ids are shown as `<app>:<id>`; `allow` and `deny` take that or
//! the bare id (looked up in every app).

use std::collections::VecDeque;
use std::io::IsTerminal;
use std::time::Duration;

use anstream::{eprintln, println};
use anstyle::AnsiColor;
use futures::StreamExt;
use futures::stream::{BoxStream, SelectAll};
use serde::Serialize;
use serde_json::{Value, json};
use windlass_core::action::{ActionError, ApprovalDecision, ErrorCode, PendingApproval};
use windlass_core::events::Event;
use windlass_protocol::mesh::{self, AppEntry};
use windlass_protocol::{Backend, Client, kernel_event};

use crate::approvals::decision_word;
use crate::console::{
    StdinLines, caller_label, dim, invoke, parse_answer, print_approval_prompt, respond,
    short_json, style,
};
use crate::{CliApp, Code, code_for};

/// How often `watch` looks for apps that started since.
const REDISCOVER_EVERY: Duration = Duration::from_secs(3);

/// What to do across apps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxCommand {
    /// Every app's pending approvals (as JSON with `json`).
    List { json: bool },
    /// Prompt for each pending and new approval of every app until Ctrl-C.
    Watch,
    /// Allow `id` (`<app>:<id>` or a bare id); `session` as in `approvals
    /// allow --session`.
    Allow { id: String, session: bool },
    /// Deny `id`, telling the caller `reason`.
    Deny { id: String, reason: Option<String> },
}

/// A connected app of the mesh.
#[derive(Debug, Clone)]
pub struct MeshApp {
    /// Its discovery entry.
    pub entry: AppEntry,
    /// The connection, initialized as this CLI ([`CliApp::client_info`]).
    pub client: Client<Value>,
}

/// A pending approval and the app it belongs to.
#[derive(Debug, Clone, Serialize)]
pub struct AppApproval {
    /// The app's name.
    pub app: String,
    #[serde(flatten)]
    pub approval: PendingApproval,
}

impl AppApproval {
    /// `<app>:<approval id>`.
    pub fn qualified_id(&self) -> String {
        format!("{}:{}", self.app, self.approval.approval_id)
    }
}

/// Connects to every discovered app as `cli`. Apps that can't be reached
/// are returned with the reason.
pub async fn connect_all(cli: &CliApp) -> (Vec<MeshApp>, Vec<(AppEntry, String)>) {
    connect_entries(cli, mesh::discover()).await
}

async fn connect_entries(
    cli: &CliApp,
    entries: Vec<AppEntry>,
) -> (Vec<MeshApp>, Vec<(AppEntry, String)>) {
    let mut apps = Vec::new();
    let mut failed = Vec::new();
    for entry in entries {
        match mesh::connect_entry(&entry, cli.client_info()).await {
            Ok((client, _)) => apps.push(MeshApp { entry, client }),
            Err(e) => failed.push((entry, e.to_string())),
        }
    }
    (apps, failed)
}

/// Runs `command` over every discovered app. Exits 3 when no app runs.
pub async fn run(cli: &CliApp, command: &InboxCommand) -> anyhow::Result<Code> {
    let (apps, failed) = connect_all(cli).await;
    for (entry, why) in &failed {
        eprintln!("warning: skipping {} ({why})", entry.display_name);
    }
    if apps.is_empty() && *command != InboxCommand::Watch {
        println!(
            "no Windlass app is running (an app joins once its daemon runs: `<app> daemon start`)"
        );
        return Ok(Code::NOT_RUNNING);
    }
    match command {
        InboxCommand::List { json } => list(cli, &apps, *json).await,
        InboxCommand::Watch => watch(cli, apps).await,
        InboxCommand::Allow { id, session } => {
            let decision = if *session {
                ApprovalDecision::AllowSession
            } else {
                ApprovalDecision::AllowOnce
            };
            answer(cli, &apps, id, decision, None).await
        }
        InboxCommand::Deny { id, reason } => {
            answer(cli, &apps, id, ApprovalDecision::Deny, reason.as_deref()).await
        }
    }
}

/// Every app's pending approvals, app by app.
pub async fn pending_all(cli: &CliApp, apps: &[MeshApp]) -> Vec<Result<AppApproval, String>> {
    let mut out = Vec::new();
    for app in apps {
        match pending(cli, &app.client).await {
            Ok(list) => out.extend(list.into_iter().map(|approval| {
                Ok(AppApproval {
                    app: app.entry.name.clone(),
                    approval,
                })
            })),
            Err(e) => out.push(Err(format!("{}: {}", app.entry.display_name, e.message))),
        }
    }
    out
}

async fn pending(
    cli: &CliApp,
    client: &Client<Value>,
) -> Result<Vec<PendingApproval>, ActionError> {
    let backend: &dyn Backend<Event = Value> = client;
    let out = invoke(cli, backend, "approval.list", json!({})).await?;
    serde_json::from_value(out["approvals"].clone())
        .map_err(|e| ActionError::internal(format!("unexpected approval.list output: {e}")))
}

async fn list(cli: &CliApp, apps: &[MeshApp], json: bool) -> anyhow::Result<Code> {
    let mut approvals = Vec::new();
    for item in pending_all(cli, apps).await {
        match item {
            Ok(a) => approvals.push(a),
            Err(e) => eprintln!("warning: {e}"),
        }
    }
    if json {
        let names: Vec<&str> = apps.iter().map(|a| a.entry.name.as_str()).collect();
        let value = json!({ "apps": names, "approvals": approvals });
        println!("{}", crate::output::json(&value)?);
        return Ok(Code::OK);
    }
    if approvals.is_empty() {
        let names: Vec<&str> = apps.iter().map(|a| a.entry.display_name.as_str()).collect();
        println!("no pending approvals ({})", names.join(", "));
        return Ok(Code::OK);
    }
    let now = now_ms();
    let rows: Vec<Vec<String>> = approvals
        .iter()
        .map(|a| {
            vec![
                a.qualified_id(),
                caller_label(&a.approval.caller),
                a.approval.action.clone(),
                format!("in {}", remaining(now, a.approval.expires_ms)),
                short_json(&a.approval.input, 80),
            ]
        })
        .collect();
    println!(
        "{}",
        crate::output::table(
            &["ID", "CALLER", "ACTION", "EXPIRES", "INPUT"].map(String::from),
            &rows
        )
    );
    Ok(Code::OK)
}

/// The app and the bare id `id` names: `<app>:<id>`, or a bare id found
/// in exactly one app's pending approvals.
async fn resolve<'a>(
    cli: &CliApp,
    apps: &'a [MeshApp],
    id: &str,
) -> Result<(&'a MeshApp, String), ActionError> {
    if let Some((name, bare)) = id.split_once(':')
        && mesh::valid_app_name(name)
    {
        let app = apps
            .iter()
            .find(|a| a.entry.name == name)
            .ok_or_else(|| ActionError::not_found(format!("no running app named {name:?}")))?;
        return Ok((app, bare.to_owned()));
    }
    let mut owners = Vec::new();
    for app in apps {
        if pending(cli, &app.client)
            .await
            .is_ok_and(|list| list.iter().any(|p| p.approval_id == id))
        {
            owners.push(app);
        }
    }
    match owners.as_slice() {
        [one] => Ok((one, id.to_owned())),
        [] => Err(ActionError::not_found(format!(
            "no pending approval {id} in any running app"
        ))),
        _ => Err(ActionError::invalid_input(format!(
            "approval {id} is pending in several apps; name it as <app>:{id}"
        ))),
    }
}

async fn answer(
    cli: &CliApp,
    apps: &[MeshApp],
    id: &str,
    decision: ApprovalDecision,
    reason: Option<&str>,
) -> anyhow::Result<Code> {
    let (app, bare) = match resolve(cli, apps, id).await {
        Ok(found) => found,
        Err(e) => return Ok(fail(&e)),
    };
    let backend: &dyn Backend<Event = Value> = &app.client;
    match respond(cli, backend, &bare, decision, reason).await {
        Ok(out) => {
            let caller = serde_json::from_value(out["caller"].clone())
                .map(|c| caller_label(&c))
                .unwrap_or_else(|_| "?".into());
            println!(
                "{} {}:{bare} ({} by {caller}, in {})",
                decision_word(decision),
                app.entry.name,
                out["action"].as_str().unwrap_or("?"),
                app.entry.display_name,
            );
            Ok(Code::OK)
        }
        Err(e) => Ok(fail(&e)),
    }
}

fn fail(e: &ActionError) -> Code {
    if e.code == ErrorCode::NotFound {
        eprintln!(
            "error: {} (already answered, expired or cancelled?)",
            e.message
        );
    } else {
        eprintln!("error: {}", e.message);
    }
    code_for(e.code)
}

/// An app's events, tagged with its name; `None` once its daemon is gone.
type Tagged = BoxStream<'static, (String, Option<Value>)>;

fn tagged(app: &MeshApp) -> Tagged {
    let name = app.entry.name.clone();
    let end = name.clone();
    app.client
        .events()
        .map(move |event| (name.clone(), Some(event)))
        .chain(futures::stream::once(async move { (end, None) }))
        .boxed()
}

/// Prompts for every app's pending approvals, then for each new one, until
/// Ctrl-C (exit 130). Apps that start meanwhile join; apps that stop leave.
pub async fn watch(cli: &CliApp, mut apps: Vec<MeshApp>) -> anyhow::Result<Code> {
    let mut streams: SelectAll<Tagged> = SelectAll::new();
    let mut queue: VecDeque<AppApproval> = VecDeque::new();
    for app in &apps {
        join(cli, app, &mut streams, &mut queue).await;
    }
    let names: Vec<&str> = apps.iter().map(|a| a.entry.display_name.as_str()).collect();
    let d = dim();
    eprintln!(
        "{d}watching for approvals in {} ({} pending); Ctrl-C to stop{d:#}",
        if names.is_empty() {
            "no app yet".to_owned()
        } else {
            names.join(", ")
        },
        queue.len()
    );
    let interactive = std::io::stdin().is_terminal();
    let mut stdin = StdinLines::new();
    let mut current: Option<AppApproval> = None;
    let mut rediscover = tokio::time::interval(REDISCOVER_EVERY);
    rediscover.tick().await;
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    loop {
        if current.is_none()
            && let Some(next) = queue.pop_front()
        {
            if now_ms() < next.approval.expires_ms {
                stdin.discard_pending();
                prompt(&apps, &next);
                if stdin.at_eof() {
                    eprintln!();
                } else {
                    current = Some(next);
                }
            }
            continue;
        }
        let answering = current.is_some() && !stdin.at_eof();
        tokio::select! {
            biased;
            _ = &mut ctrl_c => {
                eprintln!();
                return Ok(Code::INTERRUPTED);
            }
            line = stdin.recv(), if answering => {
                let Some(pending) = &current else { continue };
                let Some(line) = line else {
                    eprintln!();
                    if interactive {
                        return Ok(Code::OK);
                    }
                    current = None;
                    continue;
                };
                let Some(decision) = parse_answer(&line) else {
                    prompt(&apps, pending);
                    continue;
                };
                let pending = pending.clone();
                current = None;
                let Some(app) = apps.iter().find(|a| a.entry.name == pending.app) else {
                    eprintln!("error: {} stopped", pending.app);
                    continue;
                };
                let backend: &dyn Backend<Event = Value> = &app.client;
                match respond(cli, backend, &pending.approval.approval_id, decision, None).await {
                    Ok(_) => eprintln!("{} {}", decision_word(decision), pending.qualified_id()),
                    Err(e) => {
                        fail(&e);
                    }
                }
            }
            item = streams.next(), if !streams.is_empty() => {
                let Some((name, event)) = item else { continue };
                let Some(event) = event else {
                    // The app's daemon went away.
                    if let Some(app) = apps.iter().find(|a| a.entry.name == name) {
                        eprintln!("{d}{} stopped{d:#}", app.entry.display_name);
                    }
                    apps.retain(|a| a.entry.name != name);
                    queue.retain(|p| p.app != name);
                    if current.as_ref().is_some_and(|p| p.app == name) {
                        current = None;
                        eprintln!();
                    }
                    continue;
                };
                match kernel_event(&event) {
                    Some(Event::ApprovalRequested { approval_id, caller, action, summary, input, created_ms, expires_ms, grantable, grant_scope, context, invocation_id }) => {
                        let known = |p: &AppApproval| p.app == name && p.approval.approval_id == approval_id;
                        if !queue.iter().any(known) && !current.as_ref().is_some_and(known) {
                            queue.push_back(AppApproval { app: name, approval: PendingApproval { approval_id, caller, action, summary, input, created_ms, expires_ms, grantable, grant_scope, context, invocation_id } });
                        }
                    }
                    Some(Event::ApprovalResolved { approval_id, decision, by, .. }) => {
                        queue.retain(|p| !(p.app == name && p.approval.approval_id == approval_id));
                        if current.as_ref().is_some_and(|p| p.app == name && p.approval.approval_id == approval_id) {
                            current = None;
                            let decision = serde_json::to_value(decision).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
                            let who = by.as_ref().map(caller_label).unwrap_or_else(|| "nobody".into());
                            let y = style(AnsiColor::Yellow);
                            eprintln!();
                            eprintln!("{y}answered elsewhere ({decision} by {who}){y:#}");
                        }
                    }
                    _ => {}
                }
            }
            _ = rediscover.tick() => {
                let fresh: Vec<AppEntry> = mesh::discover()
                    .into_iter()
                    .filter(|e| !apps.iter().any(|a| a.entry.name == e.name && a.entry.pid == e.pid))
                    .collect();
                if fresh.is_empty() {
                    continue;
                }
                let (joined, _) = connect_entries(cli, fresh).await;
                for app in joined {
                    eprintln!("{d}{} joined{d:#}", app.entry.display_name);
                    apps.retain(|a| a.entry.name != app.entry.name);
                    join(cli, &app, &mut streams, &mut queue).await;
                    apps.push(app);
                }
            }
        }
    }
}

/// Subscribes to `app`'s events (which makes this watcher one of its
/// approval responders) and queues its pending approvals.
async fn join(
    cli: &CliApp,
    app: &MeshApp,
    streams: &mut SelectAll<Tagged>,
    queue: &mut VecDeque<AppApproval>,
) {
    // The stream exists before the subscription, so nothing is missed.
    let events = tagged(app);
    if let Err(e) = app.client.subscribe_events(None).await {
        eprintln!("warning: cannot watch {}: {e}", app.entry.display_name);
        return;
    }
    streams.push(events);
    match pending(cli, &app.client).await {
        Ok(list) => queue.extend(list.into_iter().map(|approval| AppApproval {
            app: app.entry.name.clone(),
            approval,
        })),
        Err(e) => eprintln!("warning: {}: {}", app.entry.display_name, e.message),
    }
}

/// The approval prompt, under a line naming its app.
fn prompt(apps: &[MeshApp], pending: &AppApproval) {
    let display = apps
        .iter()
        .find(|a| a.entry.name == pending.app)
        .map_or(pending.app.as_str(), |a| a.entry.display_name.as_str());
    let b = style(AnsiColor::Cyan).bold();
    eprintln!("{b}[{display}]{b:#} {}", pending.qualified_id());
    print_approval_prompt(&pending.approval);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// `9m`, `42s`: time left until `deadline_ms`.
fn remaining(now: u64, deadline_ms: u64) -> String {
    let secs = deadline_ms.saturating_sub(now) / 1000;
    if secs >= 60 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}
