//! `capstan`: the Kubernetes console your coding agent can't hurt prod
//! with. The domain commands (`contexts`, `get`, `logs`, `apply`, ...) are
//! Capstan's; `windlass-cli`'s `commands` (feature `clap`) brings the rest:
//! `daemon`, `approvals`, `mcp`, `mcp config`, `actions`, `call`,
//! `policy`, `setup`, `completions`, with the daemon wiring, agent
//! detection, exit codes and the audit log. `windlass-docs` (opt-in) adds
//! the hidden `docs export`.

mod mcp;
mod output;

use std::io::Read;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, LazyLock};

use capstan_core::{CAPSTAN, Capstan, Clusters, ConfigStore, Options, Registry};
use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use windlass_cli::backend::{BusyDaemon, open_backend_at};
use windlass_cli::commands::{self, AppRuntime, GlobalArgs, StandardCommand};
use windlass_cli::spawn::SpawnOptions;
use windlass_cli::{CliApp, Code, Exit};
use windlass_core::action::{ApprovalBroker, Invocation};
use windlass_core::file_audit::FileAudit;
use windlass_docs::FileSchema;
use windlass_docs::command::DocsConfig;
use windlass_mcp::McpProduct;

/// Capstan joins the app mesh: its daemon is listed by `windlass
/// approvals` and `windlass mcp`.
static APP: LazyLock<CliApp> =
    LazyLock::new(|| CliApp::new(CAPSTAN, "capstan", env!("CARGO_PKG_VERSION")).with_mesh(true));

/// What the kernel's commands need from Capstan.
struct CapstanApp;

impl CapstanApp {
    fn registry(broker: ApprovalBroker<Capstan>) -> anyhow::Result<Arc<Registry>> {
        let audit = windlass_cli::audit::open(|| {
            // Masked as approvals are: manifests' Secret values, exec's
            // stdin and credential-looking arguments.
            FileAudit::for_product::<Capstan>(CAPSTAN.audit_log_path()?)
                .open()
                .ok()
        });
        Ok(capstan_core::registry(Options {
            clusters: Arc::new(Clusters::from_env()),
            config: ConfigStore::new(capstan_core::config_path()),
            policy_file: CAPSTAN.policy_path(),
            audit,
            broker,
        })?)
    }
}

impl AppRuntime for CapstanApp {
    type Product = Capstan;

    fn cli(&self) -> &CliApp {
        &APP
    }

    /// Nobody can answer an approval here: an agent's "ask" is denied at
    /// once (and the CLI exits 3).
    fn embedded_registry(&self, _root: Option<&Path>) -> anyhow::Result<Arc<Registry>> {
        Self::registry(ApprovalBroker::no_responder())
    }

    /// Agents' asks wait for `capstan approvals watch`. The daemon reads
    /// the kubeconfig of the environment that started it.
    fn daemon_registry(&self) -> anyhow::Result<Arc<Registry>> {
        Self::registry(ApprovalBroker::interactive())
    }

    fn mcp_product(&self) -> Arc<McpProduct> {
        mcp::product()
    }

    /// Dispatcher has 7377, Quarry 7378, Notes 7379.
    fn mcp_http_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 7380))
    }

    fn setup_next_steps(&self) -> Option<String> {
        Some(
            "Then: `capstan contexts` to see which contexts are prod (`capstan tag CONTEXT prod` \
             to mark one), and `capstan daemon start` with `capstan approvals watch` to answer \
             agents' changes. Agents learn the rest from `capstan help agents`."
                .into(),
        )
    }
}

/// `capstan help agents`: how a coding agent uses Capstan.
const AGENTS_GUIDE: &str = include_str!("agents-guide.txt");

#[derive(Debug, Parser)]
#[command(
    name = "capstan",
    version,
    about = "The Kubernetes console your coding agent can't hurt prod with",
    after_help = "Coding agents: `capstan help agents` prints a short guide.",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,
    /// The kubeconfig context. Default: the kubeconfig's current context
    /// (printed on stderr); agents must always name one.
    #[arg(long, global = true, value_name = "CONTEXT")]
    context: Option<String>,
    /// The namespace. Default: the context's, else `default`.
    #[arg(short, long, global = true, value_name = "NAMESPACE")]
    namespace: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Format {
    Yaml,
    Json,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// List the kubeconfig's contexts: which are prod, their tags and
    /// protected namespaces.
    #[command(after_help = "Examples:\n  capstan contexts\n  capstan contexts --check")]
    Contexts {
        /// Also ask each cluster for its version.
        #[arg(long)]
        check: bool,
    },
    /// List objects of a kind as a table, or show one (Secret values
    /// masked).
    #[command(
        after_help = "Examples:\n  capstan get pods\n  capstan get deploy -A -l app=api\n  capstan get secret db -o json"
    )]
    Get {
        /// A kind, plural or short name: pods, deploy, svc, ...
        kind: String,
        /// One object (default: list them).
        name: Option<String>,
        /// Every namespace.
        #[arg(short = 'A', long)]
        all_namespaces: bool,
        /// A label selector.
        #[arg(short = 'l', long)]
        selector: Option<String>,
        /// A field selector.
        #[arg(long)]
        field_selector: Option<String>,
        /// yaml (default) or json, for one object.
        #[arg(short, long, value_enum)]
        output: Option<Format>,
        /// At most this many rows.
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Show one object with its events.
    Describe { kind: String, name: String },
    /// Print a pod's (or a workload's pods') last log lines.
    #[command(
        after_help = "Examples:\n  capstan logs api-7d9f-x2\n  capstan logs deployment/api --since 10m --grep error"
    )]
    Logs {
        /// A pod, or kind/name of a workload (deployment/api).
        name: String,
        #[arg(short, long)]
        container: Option<String>,
        /// The last lines of each pod (default 200).
        #[arg(long)]
        tail: Option<u32>,
        /// Only lines newer than this: 30s, 10m, 2h.
        #[arg(long)]
        since: Option<String>,
        /// The previous (crashed) container's logs.
        #[arg(short, long)]
        previous: bool,
        /// Only lines containing this text.
        #[arg(long)]
        grep: Option<String>,
    },
    /// List recent events.
    Events {
        /// Only one object's: kind/name.
        #[arg(long = "for", value_name = "KIND/NAME")]
        object: Option<String>,
        #[arg(short = 'A', long)]
        all_namespaces: bool,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Show what applying a manifest would change (server-side dry run).
    #[command(after_help = "Example:\n  capstan diff -f deploy.yaml")]
    Diff {
        /// The manifest (`-`: stdin).
        #[arg(short, long, value_name = "FILE")]
        file: PathBuf,
        #[arg(long)]
        force: bool,
    },
    /// Server-side apply a manifest (agents: asks you, with the diff).
    #[command(
        after_help = "Examples:\n  capstan apply -f deploy.yaml --dry-run\n  capstan apply -f deploy.yaml"
    )]
    Apply {
        /// The manifest (`-`: stdin).
        #[arg(short, long, value_name = "FILE")]
        file: PathBuf,
        /// Only show the diff.
        #[arg(long)]
        dry_run: bool,
        /// Take over fields another manager owns.
        #[arg(long)]
        force: bool,
    },
    /// Delete an object, or every object a label selector matches.
    Delete {
        kind: String,
        name: Option<String>,
        #[arg(short = 'l', long)]
        selector: Option<String>,
    },
    /// Set a Deployment's, StatefulSet's or ReplicaSet's replicas.
    Scale {
        kind: String,
        name: String,
        #[arg(long)]
        replicas: u32,
    },
    /// Rollout restart a Deployment, StatefulSet or DaemonSet.
    Restart { kind: String, name: String },
    /// Roll a Deployment back to its previous revision.
    Undo {
        name: String,
        #[arg(long)]
        to_revision: Option<u64>,
    },
    /// Tag a context (`prod` makes it prod; no tags on a prod-looking
    /// context marks it as not prod), and protect namespaces. For you only.
    #[command(
        after_help = "Examples:\n  capstan tag eks-shop prod\n  capstan tag kind-dev dev --protect payments\n  capstan tag eks-sandbox-prod    # not prod after all"
    )]
    Tag {
        context: String,
        tags: Vec<String>,
        /// A namespace agents may never change on this context (repeat).
        #[arg(long = "protect", value_name = "NAMESPACE")]
        protect: Vec<String>,
        /// Clear the context's own protected namespaces.
        #[arg(long, conflicts_with = "protect")]
        clear_protected: bool,
    },
    /// Show a Secret's values. For you only.
    Reveal {
        name: String,
        #[arg(long)]
        key: Option<String>,
    },
    /// Run a command in a pod's container, non-interactively: its output
    /// (Secret values masked) and exit code.
    #[command(
        after_help = "Examples:\n  capstan exec api-7d9f -- ls -la /app\n  capstan exec deployment/api -c app -- sh -c 'ps aux | grep node'\n  echo 'select 1;' | capstan exec svc/db -i -- psql -U app\n\nAgents: asks the user every time; never on a prod context or in a protected namespace."
    )]
    Exec {
        /// A pod, or one running pod of a workload or Service
        /// (deployment/api, svc/api).
        name: String,
        /// The container (default: the pod's default, else its first).
        #[arg(short, long)]
        container: Option<String>,
        /// Pass this command's stdin to it.
        #[arg(short = 'i', long)]
        stdin: bool,
        /// An interactive terminal: not in Capstan yet.
        #[arg(short = 't', long, hide = true)]
        tty: bool,
        /// How long it may run: 30s (default), at most 10m.
        #[arg(long)]
        timeout: Option<String>,
        /// The command and its arguments, after `--`.
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Forward a local port (127.0.0.1) to a pod, Service or workload. It
    /// runs in the daemon until `capstan forwards stop`, its pod goes
    /// away, or it is idle.
    #[command(
        after_help = "Examples:\n  capstan forward svc/api              # the Service's first port, any local port\n  capstan forward svc/api 8080:80      # 127.0.0.1:8080 → the Service's port 80\n  capstan forward api-7d9f 5432 --idle-timeout 2h\n  capstan forwards                     # what runs\n  capstan forwards stop ID\n\nAgents: asks the user (a session grant covers the same target; on prod, every time); never in a protected namespace."
    )]
    Forward {
        /// A pod, or a Service or workload (svc/api, deployment/api).
        name: String,
        /// [LOCAL:]PORT: the port (a Service's own), and the local one
        /// (default: any free one).
        #[arg(value_name = "[LOCAL:]PORT")]
        ports: Option<String>,
        /// Stop after this long without a connection: 30m (default), at
        /// most 24h.
        #[arg(long)]
        idle_timeout: Option<String>,
    },
    /// List the running port forwards, or stop one.
    #[command(
        after_help = "Examples:\n  capstan forwards\n  capstan forwards --stopped\n  capstan forwards stop 1a2b3c4d\n  capstan forwards stop --all"
    )]
    Forwards {
        /// Also the recently stopped ones, and why.
        #[arg(long)]
        stopped: bool,
        #[command(subcommand)]
        command: Option<ForwardsCommand>,
    },
    /// Help for a command, or a topic: `capstan help agents`.
    Help {
        /// `agents`, or a command (`help forward`).
        topic: Vec<String>,
    },
    /// The reference docs (`docs export --out DIR`): opt-in, from
    /// `windlass-docs`.
    #[command(hide = true)]
    Docs(windlass_docs::command::DocsArgs),
    #[command(flatten)]
    Standard(StandardCommand),
}

#[derive(Debug, Subcommand)]
enum ForwardsCommand {
    /// Stop a forward by id (or every one).
    Stop {
        id: Option<String>,
        #[arg(long, conflicts_with = "id")]
        all: bool,
    },
}

fn main() -> ExitCode {
    let cli: Cli = commands::parse(&CapstanApp);
    windlass_cli::run_main(&APP, || run(&cli))
}

/// The context of a call: `--context`, else (for the user only) the
/// kubeconfig's current one, said on stderr.
fn context(cli: &Cli) -> anyhow::Result<String> {
    if let Some(context) = &cli.context {
        return Ok(context.clone());
    }
    if APP.detected().is_some() {
        return Err(Exit::new(
            Code::USAGE,
            "name the context with --context: agents get no default context (`capstan contexts` \
             lists them)",
        )
        .into());
    }
    let contexts = Clusters::from_env()
        .contexts()
        .map_err(|e| Exit::new(Code::USAGE, e.to_string()))?;
    let current = contexts.current.ok_or_else(|| {
        Exit::new(
            Code::USAGE,
            "the kubeconfig has no current context: name one with --context",
        )
    })?;
    eprintln!("context: {current}");
    Ok(current)
}

fn read_manifest(path: &Path) -> anyhow::Result<String> {
    if path == Path::new("-") {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        Ok(text)
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| Exit::new(Code::USAGE, format!("{}: {e}", path.display())).into())
    }
}

fn run(cli: &Cli) -> anyhow::Result<Code> {
    let on = |cli: &Cli| -> anyhow::Result<Value> {
        Ok(json!({ "context": context(cli)?, "namespace": cli.namespace }))
    };
    let with = |mut base: Value, extra: Value| {
        if let (Value::Object(b), Value::Object(e)) = (&mut base, extra) {
            b.extend(e);
        }
        base
    };
    let (action, input) = match &cli.command {
        Command::Standard(command) => {
            return commands::run::<_, Cli>(&CapstanApp, &cli.global, None, command);
        }
        Command::Docs(args) => {
            return windlass_docs::command::run::<_, Cli>(&CapstanApp, &docs(), args);
        }
        Command::Help { topic } => return help(topic),
        Command::Contexts { check } => ("context.list", json!({ "check": check })),
        Command::Get {
            kind,
            name: Some(name),
            output,
            ..
        } => {
            let format = match output {
                Some(Format::Json) => "json",
                _ => "yaml",
            };
            let input = json!({ "kind": kind, "name": name, "format": format });
            ("resource.get", with(on(cli)?, input))
        }
        Command::Get {
            kind,
            name: None,
            all_namespaces,
            selector,
            field_selector,
            limit,
            ..
        } => {
            let input = json!({
                "kind": kind, "all_namespaces": all_namespaces, "selector": selector,
                "field_selector": field_selector, "limit": limit,
            });
            ("resource.list", with(on(cli)?, input))
        }
        Command::Describe { kind, name } => {
            let input = json!({ "kind": kind, "name": name, "events": true });
            ("resource.get", with(on(cli)?, input))
        }
        Command::Logs {
            name,
            container,
            tail,
            since,
            previous,
            grep,
        } => {
            let input = json!({
                "name": name, "container": container, "tail": tail, "since": since,
                "previous": previous, "grep": grep,
            });
            ("log.read", with(on(cli)?, input))
        }
        Command::Events {
            object,
            all_namespaces,
            limit,
        } => {
            let input =
                json!({ "object": object, "all_namespaces": all_namespaces, "limit": limit });
            ("event.list", with(on(cli)?, input))
        }
        Command::Diff { file, force } => {
            let input = json!({ "manifest": read_manifest(file)?, "force": force });
            ("resource.diff", with(on(cli)?, input))
        }
        Command::Apply {
            file,
            dry_run,
            force,
        } => {
            let input =
                json!({ "manifest": read_manifest(file)?, "dry_run": dry_run, "force": force });
            ("resource.apply", with(on(cli)?, input))
        }
        Command::Delete {
            kind,
            name,
            selector,
        } => {
            let input = json!({ "kind": kind, "name": name, "selector": selector });
            ("resource.delete", with(on(cli)?, input))
        }
        Command::Scale {
            kind,
            name,
            replicas,
        } => {
            let input = json!({ "kind": kind, "name": name, "replicas": replicas });
            ("workload.scale", with(on(cli)?, input))
        }
        Command::Restart { kind, name } => {
            let input = json!({ "kind": kind, "name": name });
            ("workload.restart", with(on(cli)?, input))
        }
        Command::Undo { name, to_revision } => {
            let input = json!({ "name": name, "to_revision": to_revision });
            ("rollout.undo", with(on(cli)?, input))
        }
        Command::Tag {
            context,
            tags,
            protect,
            clear_protected,
        } => {
            windlass_cli::user_only(APP.detected(), "capstan", &format!("capstan tag {context}"))?;
            let protected = if *clear_protected {
                Some(Vec::new())
            } else if protect.is_empty() {
                None
            } else {
                Some(protect.clone())
            };
            let input =
                json!({ "context": context, "tags": tags, "protected_namespaces": protected });
            ("context.tag", input)
        }
        Command::Reveal { name, key } => {
            windlass_cli::user_only(APP.detected(), "capstan", &format!("capstan reveal {name}"))?;
            (
                "resource.reveal",
                with(on(cli)?, json!({ "name": name, "key": key })),
            )
        }
        Command::Exec {
            name,
            container,
            stdin,
            tty,
            timeout,
            command,
        } => {
            if *tty {
                return Err(Exit::new(
                    Code::USAGE,
                    "interactive terminals aren't in Capstan yet: use `kubectl exec -it` for a \
                     shell (agents never get one)",
                )
                .into());
            }
            let stdin = if *stdin {
                let mut text = String::new();
                std::io::stdin()
                    .read_to_string(&mut text)
                    .map_err(|e| Exit::new(Code::USAGE, format!("stdin: {e}")))?;
                Some(text)
            } else {
                None
            };
            let input = json!({
                "name": name, "container": container, "command": command, "stdin": stdin,
                "timeout": timeout,
            });
            ("pod.exec", with(on(cli)?, input))
        }
        Command::Forward {
            name,
            ports,
            idle_timeout,
        } => {
            let (local, port) = match ports.as_deref().map(parse_ports).transpose()? {
                Some((local, port)) => (local, Some(port)),
                None => (None, None),
            };
            let input = json!({
                "name": name, "port": port, "local_port": local, "idle_timeout": idle_timeout,
            });
            ("port.forward", with(on(cli)?, input))
        }
        Command::Forwards {
            stopped,
            command: None,
        } => (
            "port.list",
            json!({ "context": cli.context, "stopped": stopped }),
        ),
        Command::Forwards {
            command: Some(ForwardsCommand::Stop { id, all }),
            ..
        } => {
            if id.is_none() && !all {
                return Err(Exit::new(
                    Code::USAGE,
                    "name the forward (`capstan forwards` lists them), or --all",
                )
                .into());
            }
            ("port.stop", json!({ "id": id, "all": all }))
        }
    };
    // Optional arguments the user left out are absent, not `null`.
    let mut input = input;
    if let Value::Object(map) = &mut input {
        map.retain(|_, v| !v.is_null());
    }
    // A forward outlives the command: it runs in the daemon (started if
    // needed), unless `--no-daemon` keeps it here until Ctrl-C.
    let mut global = cli.global.clone();
    let forward = action == "port.forward";
    if forward && !global.no_daemon {
        global.daemon = true;
    }
    // Forwards live in the daemon: their commands keep using it even when
    // it is an older build that can't be replaced while they run.
    let keep = matches!(action, "port.forward" | "port.list" | "port.stop");
    let runtime = tokio::runtime::Runtime::new()?;
    let (out, held_here) = runtime.block_on(async {
        let backend = if keep {
            let socket = global.socket_path(&APP)?;
            let spawn = SpawnOptions {
                verbose: global.verbose,
                ..SpawnOptions::default()
            };
            open_backend_at::<Capstan>(
                &APP,
                global.mode(),
                &socket,
                &spawn,
                BusyDaemon::Keep,
                None,
                || commands::embedded(&CapstanApp, None),
            )
            .await?
        } else {
            commands::open(&CapstanApp, &global, None).await?
        };
        let call = Invocation::new(action, input, APP.caller());
        let out = backend.backend.invoke(call).await.map_err(Exit::from)?;
        anyhow::Ok((out, !backend.kind.is_daemon()))
    })?;
    if cli.global.json {
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        output::print(action, &out);
    }
    if forward && held_here {
        eprintln!("forwarding in this process (--no-daemon): Ctrl-C stops it");
        runtime.block_on(tokio::signal::ctrl_c())?;
        return Ok(Code::INTERRUPTED);
    }
    if action == "pod.exec" {
        return Ok(match out["exit_code"].as_i64() {
            Some(0) => Code::OK,
            Some(code) => Code(u8::try_from(code).unwrap_or(1).max(1)),
            // Timed out.
            None => Code::FAILED,
        });
    }
    Ok(Code::OK)
}

/// `8080:80` (local 8080, port 80) or `80`.
fn parse_ports(text: &str) -> anyhow::Result<(Option<u16>, u16)> {
    let bad = || {
        Exit::new(
            Code::USAGE,
            format!("{text:?}: expected PORT or LOCAL:PORT, like 8080:80"),
        )
    };
    let port = |p: &str| p.trim().parse::<u16>().map_err(|_| bad());
    Ok(match text.split_once(':') {
        Some((local, remote)) => (Some(port(local)?), port(remote)?),
        None => (None, port(text)?),
    })
}

/// `capstan help agents`, or a command's help.
fn help(topic: &[String]) -> anyhow::Result<Code> {
    if topic.len() == 1 && topic[0] == "agents" {
        print!("{AGENTS_GUIDE}");
        return Ok(Code::OK);
    }
    let mut command = commands::command::<Cli>(&CapstanApp);
    for word in topic {
        command = command.find_subcommand(word).cloned().ok_or_else(|| {
            Exit::new(
                Code::USAGE,
                format!(
                    "no command or topic {word:?}: try `capstan help agents` or `capstan --help`"
                ),
            )
        })?;
    }
    command.print_long_help()?;
    Ok(Code::OK)
}

/// What the reference documents beyond actions and commands.
fn docs() -> DocsConfig {
    DocsConfig {
        files: vec![FileSchema::new(
            "config",
            "capstan.toml",
            "Your Capstan settings ($CAPSTAN_CONFIG, else <config dir>/capstan/capstan.toml): \
             context tags (which contexts are prod), bound to where each context points, and \
             protected namespaces. Written by `capstan tag`; agents can't change it.",
            windlass_core::action::input_schema_for::<capstan_core::config::ConfigFile>(),
        )],
        ..DocsConfig::default()
    }
}
