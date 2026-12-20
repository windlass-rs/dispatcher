//! `quarry connection list | add NAME | test NAME | password NAME | trust NAME`.

use std::io::{IsTerminal, Read};

use clap::{Args, Subcommand};
use quarry_core::Engine;
use quarry_core::actions::{
    ConnectionAddOutput, ConnectionListOutput, ConnectionTestOutput, SecretOutput,
    TrustConnectionOutput,
};
use serde_json::json;

use super::{Ctx, invoke_and_print};
use crate::output::table;
use windlass_cli::{Code, Exit};

#[derive(Debug, Args)]
pub struct ConnectionArgs {
    #[command(subcommand)]
    pub command: ConnectionCommand,
}

#[derive(Debug, Subcommand)]
pub enum ConnectionCommand {
    /// List connections (never passwords).
    List,
    /// Create connections/NAME.toml. Never takes a password: set it with
    /// `quarry connection password NAME` afterwards.
    #[command(after_help = "Examples:
  quarry connection add app --engine postgres --host db.internal --database app \\
      --user agent_ro --tag prod
  quarry connection add shop --engine mysql --host db.internal --database shop --user agent_ro
  quarry connection add scratch --engine sqlite --path scratch.db
  quarry connection add events --engine duckdb --path events.duckdb
  quarry connection add neon --engine postgres --host ep-x.eu-central-1.aws.neon.tech \
      --database app --user app --sslmode require --neon-project autumn-disk-484331 --tag prod

For connections agents use, a read-only database role is the strongest guard.")]
    Add {
        /// The connection name.
        name: String,
        #[arg(long, value_enum)]
        engine: EngineArg,
        /// Postgres/MySQL: server host.
        #[arg(long)]
        host: Option<String>,
        /// Postgres/MySQL: server port (default 5432 / 3306).
        #[arg(long)]
        port: Option<u16>,
        /// Postgres/MySQL: database name.
        #[arg(long)]
        database: Option<String>,
        /// Postgres/MySQL: user (a read-only role for agents).
        #[arg(long)]
        user: Option<String>,
        /// SQLite/DuckDB: the database file, relative to the workspace.
        #[arg(long)]
        path: Option<String>,
        /// Postgres/MySQL: disable, allow, prefer, require, verify-ca, verify-full.
        #[arg(long)]
        sslmode: Option<String>,
        /// A tag (repeatable); `prod` makes every agent call ask.
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
        /// Postgres on Neon: the project id, for `quarry branch` (then set
        /// the API key with `quarry connection password NAME --neon-api-key`).
        #[arg(long, value_name = "PROJECT_ID")]
        neon_project: Option<String>,
        /// Postgres on Neon: the branch the connection points at (id or
        /// name; default: the project's default branch).
        #[arg(long, value_name = "BRANCH", requires = "neon_project")]
        neon_branch: Option<String>,
    },
    /// Connect read-only and print the server version.
    Test {
        /// The connection name (connections/<NAME>.toml).
        name: String,
    },
    /// Store a connection's password (or Neon API key) in the OS keychain
    /// (you only, never an agent). Reads it from a prompt, or from stdin
    /// when piped.
    #[command(
        after_help = "In CI, set QUARRY_SECRET_<CONNECTION> instead (the connection name \
uppercased, other characters `_`; `app-db` reads QUARRY_SECRET_APP_DB), and \
QUARRY_SECRET_<CONNECTION>_NEON_API_KEY for a Neon API key."
    )]
    Password {
        name: String,
        /// Remove the stored password instead.
        #[arg(long)]
        delete: bool,
        /// The connection's Neon API key (for `quarry branch`), not its
        /// password.
        #[arg(long)]
        neon_api_key: bool,
    },
    /// Confirm a connection as connections/NAME.toml says now (you only,
    /// never an agent): its stored password and Neon API key go to this
    /// server, and its `prod` tags are pinned.
    #[command(
        after_help = "A connection's password is only sent to the server (engine, user, \
host, port, database, Neon project) it was confirmed for, and a `prod` tag you set keeps \
counting even if the file loses it. After you change the server or drop the tag yourself, run \
this; if you didn't, someone else edited the file.

Examples:
  quarry connection trust app"
    )]
    Trust {
        /// The connection name (connections/<NAME>.toml).
        name: String,
    },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum EngineArg {
    Sqlite,
    Postgres,
    /// MySQL or MariaDB.
    Mysql,
    Duckdb,
}

impl From<EngineArg> for Engine {
    fn from(e: EngineArg) -> Self {
        match e {
            EngineArg::Sqlite => Engine::Sqlite,
            EngineArg::Postgres => Engine::Postgres,
            EngineArg::Mysql => Engine::Mysql,
            EngineArg::Duckdb => Engine::Duckdb,
        }
    }
}

pub async fn run(ctx: &Ctx, args: &ConnectionArgs) -> anyhow::Result<Code> {
    match &args.command {
        ConnectionCommand::Add {
            name,
            engine,
            host,
            port,
            database,
            user,
            path,
            sslmode,
            tags,
            neon_project,
            neon_branch,
        } => {
            let mut input = json!({
                "name": name,
                "engine": Engine::from(*engine),
                "tags": tags,
            });
            for (key, value) in [
                ("host", host),
                ("database", database),
                ("user", user),
                ("path", path),
                ("sslmode", sslmode),
            ] {
                if let Some(value) = value {
                    input[key] = json!(value);
                }
            }
            if let Some(port) = port {
                input["port"] = json!(port);
            }
            if let Some(project) = neon_project {
                input["neon"] = json!({ "project_id": project });
                if let Some(branch) = neon_branch {
                    input["neon"]["branch"] = json!(branch);
                }
            }
            invoke_and_print(ctx, "connection.add", input, |out: &ConnectionAddOutput| {
                let mut text = format!("Added {:?} ({}).", out.name, out.path);
                if out.needs_password {
                    text.push_str(&format!(
                        "\nSet its password: quarry connection password {}",
                        out.name
                    ));
                }
                if neon_project.is_some() {
                    text.push_str(&format!(
                        "\nSet its Neon API key: quarry connection password {} --neon-api-key",
                        out.name
                    ));
                }
                text
            })
            .await
        }
        ConnectionCommand::List => {
            invoke_and_print(
                ctx,
                "connection.list",
                json!({}),
                |out: &ConnectionListOutput| {
                    if out.connections.is_empty() {
                        return format!(
                            "No connections in {:?}. Add connections/<name>.toml.",
                            out.workspace
                        );
                    }
                    let rows: Vec<Vec<String>> = out
                        .connections
                        .iter()
                        .map(|c| {
                            let target = match (&c.path, &c.host) {
                                (Some(path), _) => path.clone(),
                                (None, Some(host)) => format!(
                                    "{}{host}{}/{}",
                                    c.user.as_ref().map_or(String::new(), |u| format!("{u}@")),
                                    c.port.map_or(String::new(), |p| format!(":{p}")),
                                    c.database.clone().unwrap_or_default()
                                ),
                                (None, None) => String::new(),
                            };
                            vec![
                                c.name.clone(),
                                c.engine.as_str().to_owned(),
                                target,
                                c.tags.join(","),
                                if c.password_stored { "stored" } else { "-" }.to_owned(),
                            ]
                        })
                        .collect();
                    table(
                        &["NAME", "ENGINE", "TARGET", "TAGS", "PASSWORD"].map(String::from),
                        &rows,
                    )
                },
            )
            .await
        }
        ConnectionCommand::Test { name } => {
            invoke_and_print(
                ctx,
                "connection.test",
                json!({ "connection": name }),
                |out: &ConnectionTestOutput| {
                    format!(
                        "ok: {} ({}) in {} ms\n{}",
                        out.connection,
                        out.engine.as_str(),
                        out.elapsed_ms,
                        out.server_version
                    )
                },
            )
            .await
        }
        ConnectionCommand::Trust { name } => {
            ctx.user_only("quarry connection trust")?;
            invoke_and_print(
                ctx,
                "connection.trust",
                json!({ "connection": name }),
                |out: &TrustConnectionOutput| {
                    let mut text = match &out.replaced {
                        Some(before) => format!(
                            "Trusted {:?}: {} (was {before}).",
                            out.connection, out.fingerprint
                        ),
                        None => format!("Trusted {:?}: {}.", out.connection, out.fingerprint),
                    };
                    if !out.pinned_tags.is_empty() {
                        text.push_str(&format!("\nPinned tags: {}.", out.pinned_tags.join(", ")));
                    }
                    text
                },
            )
            .await
        }
        ConnectionCommand::Password {
            name,
            delete,
            neon_api_key,
        } => {
            ctx.user_only("quarry connection password")?;
            let (kind, what) = if *neon_api_key {
                ("neon_api_key", "Neon API key")
            } else {
                ("password", "password")
            };
            if *delete {
                return invoke_and_print(
                    ctx,
                    "secret.delete",
                    json!({ "connection": name, "kind": kind }),
                    |out: &SecretOutput| {
                        format!(
                            "Removed the {what} of {:?} ({}).",
                            out.connection, out.store
                        )
                    },
                )
                .await;
            }
            let value = if std::io::stdin().is_terminal() {
                let prompt = if *neon_api_key {
                    format!("Neon API key for {name}: ")
                } else {
                    format!("Password for {name}: ")
                };
                rpassword::prompt_password(prompt)?
            } else {
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                text.trim_end_matches(['\n', '\r']).to_owned()
            };
            if value.is_empty() {
                return Err(Exit::usage(format!("empty {what}")).into());
            }
            invoke_and_print(
                ctx,
                "secret.set",
                json!({ "connection": name, "value": value, "kind": kind }),
                |out: &SecretOutput| {
                    format!("Stored the {what} of {:?} ({}).", out.connection, out.store)
                },
            )
            .await
        }
    }
}
