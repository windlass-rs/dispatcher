//! `windlass`: the app mesh's command line (see the crate docs).

use std::collections::HashMap;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use serde_json::json;
use tracing::level_filters::LevelFilter;
use windlass_cli::commands::{apply, stdio_command};
use windlass_cli::inbox::{self, InboxCommand};
use windlass_cli::mcp_config::{self, McpClient, Transport};
use windlass_cli::{Code, Exit};
use windlass_daemon::{LogTarget, init_logging};
use windlass_mesh::app;
use windlass_mesh::proxy::{MeshProxy, ProxyOptions};
use windlass_protocol::mesh;

#[derive(Debug, Parser)]
#[command(
    name = "windlass",
    version,
    about = "Every Windlass app on this computer in one place: their approvals in one inbox, \
             their MCP tools behind one optional server",
    after_help = "Each app keeps its own daemon, policy and audit log; `windlass` only finds \
                  the running ones (their daemons advertise themselves) and talks to each."
)]
struct Cli {
    /// Print JSON instead of text.
    #[arg(long, global = true)]
    json: bool,
    /// More logging on stderr (repeat for more).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// The running apps.
    Apps,
    /// Answer every app's approvals in one place (ids are `<app>:<id>`).
    #[command(after_help = "Examples:
  windlass approvals
  windlass approvals watch
  windlass approvals allow quarry:01JF...
  windlass approvals deny notes:01JF... --reason \"not that one\"")]
    Approvals(ApprovalsArgs),
    /// Serve every running app's MCP tools over stdio, as `<app>.<tool>`;
    /// `mcp config` prints or writes a client's config.
    #[command(after_help = "Examples:
  windlass mcp
  windlass mcp --tools quarry=all --app quarry --app notes
  windlass mcp config --client claude-code --apply")]
    Mcp(McpArgs),
}

#[derive(Debug, Args)]
struct ApprovalsArgs {
    #[command(subcommand)]
    command: Option<ApprovalsCommand>,
}

#[derive(Debug, Subcommand)]
enum ApprovalsCommand {
    /// Every app's pending approvals (the default).
    List,
    /// Prompt for each pending and new approval of every app until Ctrl-C.
    Watch,
    /// Allow a pending approval.
    Allow {
        /// `<app>:<id>` (from `list`), or the bare id.
        id: String,
        /// Also allow what the approval's grant covers until the app's
        /// daemon restarts.
        #[arg(long)]
        session: bool,
    },
    /// Deny a pending approval.
    Deny {
        /// `<app>:<id>` (from `list`), or the bare id.
        id: String,
        /// Told to the caller (the agent sees it).
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
    },
}

#[derive(Debug, Args)]
struct McpArgs {
    /// An app's tool groups, passed to its own `mcp --tools` (repeat per
    /// app). Default: each app's default groups.
    #[arg(long, value_name = "APP=GROUPS")]
    tools: Vec<String>,
    /// Only this app (repeat for several). Default: every running app.
    #[arg(long = "app", value_name = "NAME")]
    apps: Vec<String>,
    #[command(subcommand)]
    command: Option<McpCommand>,
}

#[derive(Debug, Subcommand)]
enum McpCommand {
    /// Print an MCP client's config for `windlass mcp`, or merge it into the
    /// client's config file (`--apply`).
    #[command(after_help = "Examples:
  windlass mcp config --client claude-code
  windlass mcp config --client codex --apply
  windlass mcp config --client cursor --apply --project --yes")]
    Config(ConfigArgs),
}

#[derive(Debug, Args)]
struct ConfigArgs {
    /// The MCP client.
    #[arg(long, value_enum, default_value_t = McpClient::Generic)]
    client: McpClient,
    /// Write the config into the client's config file (shows a diff and
    /// asks first).
    #[arg(long)]
    apply: bool,
    /// With --apply: configure the project (the git root around the
    /// current directory) instead of every project for this user.
    #[arg(long, requires = "apply")]
    project: bool,
    /// With --apply: don't ask.
    #[arg(short, long, requires = "apply")]
    yes: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    windlass_cli::run_main(app(), || run(&cli))
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

fn run(cli: &Cli) -> anyhow::Result<Code> {
    match &cli.command {
        Command::Apps => apps(cli.json),
        Command::Approvals(args) => {
            windlass_cli::user_only(app().detected(), "windlass", "windlass approvals")?;
            let json = cli.json;
            let command = match &args.command {
                None | Some(ApprovalsCommand::List) => InboxCommand::List { json },
                Some(ApprovalsCommand::Watch) => InboxCommand::Watch,
                Some(ApprovalsCommand::Allow { id, session }) => InboxCommand::Allow {
                    id: id.clone(),
                    session: *session,
                },
                Some(ApprovalsCommand::Deny { id, reason }) => InboxCommand::Deny {
                    id: id.clone(),
                    reason: reason.clone(),
                },
            };
            runtime()?.block_on(inbox::run(app(), &command))
        }
        Command::Mcp(args) => match &args.command {
            Some(McpCommand::Config(config)) => mcp_config(args, config),
            None => {
                let options = proxy_options(args)?;
                // stdout is the MCP channel: logs go to stderr.
                let level = match cli.verbose {
                    0 => LevelFilter::WARN,
                    1 => LevelFilter::INFO,
                    2 => LevelFilter::DEBUG,
                    _ => LevelFilter::TRACE,
                };
                init_logging(level, LogTarget::Stderr)?;
                runtime()?.block_on(MeshProxy::new(options).serve_stdio())?;
                Ok(Code::OK)
            }
        },
    }
}

fn proxy_options(args: &McpArgs) -> anyhow::Result<ProxyOptions> {
    let mut tools = HashMap::new();
    for item in &args.tools {
        let Some((app, groups)) = item.split_once('=') else {
            return Err(Exit::usage(format!("--tools {item}: expected APP=GROUPS")).into());
        };
        if !mesh::valid_app_name(app) || groups.is_empty() {
            return Err(Exit::usage(format!("--tools {item}: expected APP=GROUPS")).into());
        }
        tools.insert(app.to_owned(), groups.to_owned());
    }
    for name in &args.apps {
        if !mesh::valid_app_name(name) {
            return Err(Exit::usage(format!("--app {name}: not an app name")).into());
        }
    }
    Ok(ProxyOptions {
        tools,
        only: args.apps.clone(),
    })
}

/// `apps`: each running app, its version, pid and socket.
fn apps(json: bool) -> anyhow::Result<Code> {
    let entries = mesh::discover();
    if json {
        println!(
            "{}",
            windlass_cli::output::json(&json!({ "apps": entries }))?
        );
        return Ok(Code::OK);
    }
    if entries.is_empty() {
        println!("no Windlass app is running");
        return Ok(Code::OK);
    }
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|e| {
            vec![
                e.name.clone(),
                e.display_name.clone(),
                e.version.clone(),
                e.pid.to_string(),
                if e.mcp.is_some() { "yes" } else { "no" }.to_owned(),
                e.socket.display().to_string(),
            ]
        })
        .collect();
    println!(
        "{}",
        windlass_cli::output::table(
            &["APP", "NAME", "VERSION", "PID", "MCP", "SOCKET"].map(String::from),
            &rows
        )
    );
    Ok(Code::OK)
}

/// `mcp config`: the client's config for `windlass mcp` (with the same
/// `--tools` and `--app` arguments).
fn mcp_config(args: &McpArgs, config: &ConfigArgs) -> anyhow::Result<Code> {
    proxy_options(args)?;
    let mut mcp_args = vec!["mcp".to_owned()];
    for tools in &args.tools {
        mcp_args.extend(["--tools".to_owned(), tools.clone()]);
    }
    for name in &args.apps {
        mcp_args.extend(["--app".to_owned(), name.clone()]);
    }
    let transport = Transport::Stdio {
        command: stdio_command("windlass"),
        args: mcp_args,
    };
    if config.apply {
        return apply(app(), config.client, &transport, config.project, config.yes);
    }
    let snippet = mcp_config::snippet(app(), config.client, &transport);
    if let Some(hint) = snippet.hint {
        eprintln!("{hint}");
    }
    print!("{}", snippet.text);
    Ok(Code::OK)
}
