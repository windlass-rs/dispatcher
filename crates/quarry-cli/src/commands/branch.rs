//! `quarry branch list | create | delete | reset | use`: Neon branches of a
//! connection with a `[neon]` block (`branch.*`, `connection.use_branch`).

use clap::{Args, Subcommand};
use quarry_core::actions::{BranchCreateOutput, BranchListOutput, BranchOutput, UseBranchOutput};
use serde_json::json;
use windlass_cli::Code;

use super::{Ctx, invoke_and_print};
use crate::output::table;

#[derive(Debug, Args)]
pub struct BranchArgs {
    #[command(subcommand)]
    pub command: BranchCommand,
}

#[derive(Debug, Subcommand)]
pub enum BranchCommand {
    /// List the project's branches (`*`: the one the connection uses).
    List {
        /// A connection with a `[neon]` block.
        connection: String,
    },
    /// Create a branch from the connection's branch (or `--parent`), now
    /// or as of `--at`.
    #[command(after_help = "Examples:
  quarry branch create neon agent/add-index
  quarry branch create neon agent/yesterday --at 2026-12-18T09:00:00Z
  quarry branch create neon agent/at-lsn --parent main --at 0/1F2A3B8

Agents may create branches named agent/* without asking, except from a
connection tagged prod.")]
    Create {
        connection: String,
        /// The new branch's name.
        name: String,
        /// The branch to branch from (id or name; default: the connection's).
        #[arg(long)]
        parent: Option<String>,
        /// A point in the parent's history: an RFC 3339 timestamp or an LSN.
        #[arg(long)]
        at: Option<String>,
    },
    /// Delete a branch (never the default branch, for agents).
    Delete {
        connection: String,
        /// The branch's id (`br-...`) or name.
        branch: String,
    },
    /// Reset a branch to its parent's latest state; its changes are lost.
    Reset {
        connection: String,
        /// The branch's id (`br-...`) or name.
        branch: String,
    },
    /// Point the connection at a branch: rewrites `host` and `[neon] branch`
    /// in connections/<CONNECTION>.toml.
    #[command(
        after_help = "Every later call on the connection, yours included, hits that \
branch, so agents are asked every time."
    )]
    Use {
        connection: String,
        /// The branch's id (`br-...`) or name.
        branch: String,
    },
}

pub async fn run(ctx: &Ctx, args: &BranchArgs) -> anyhow::Result<Code> {
    match &args.command {
        BranchCommand::List { connection } => {
            invoke_and_print(
                ctx,
                "branch.list",
                json!({ "connection": connection }),
                |out: &BranchListOutput| {
                    let rows: Vec<Vec<String>> = out
                        .branches
                        .iter()
                        .map(|b| {
                            let mut flags = Vec::new();
                            if b.branch.default {
                                flags.push("default");
                            }
                            if b.branch.protected {
                                flags.push("protected");
                            }
                            vec![
                                if b.current { "*" } else { "" }.to_owned(),
                                b.branch.name.clone(),
                                b.branch.id.clone(),
                                b.branch.parent_id.clone().unwrap_or_default(),
                                flags.join(","),
                            ]
                        })
                        .collect();
                    table(&["", "NAME", "ID", "PARENT", ""].map(String::from), &rows)
                },
            )
            .await
        }
        BranchCommand::Create {
            connection,
            name,
            parent,
            at,
        } => {
            let mut input = json!({ "connection": connection, "name": name });
            if let Some(parent) = parent {
                input["parent"] = json!(parent);
            }
            if let Some(at) = at {
                input["at"] = json!(at);
            }
            invoke_and_print(ctx, "branch.create", input, |out: &BranchCreateOutput| {
                format!(
                    "Created {:?} ({}) from {:?}.\nUse it: quarry branch use {} {}",
                    out.branch.name, out.branch.id, out.parent, out.connection, out.branch.name
                )
            })
            .await
        }
        BranchCommand::Delete { connection, branch } => {
            invoke_and_print(
                ctx,
                "branch.delete",
                json!({ "connection": connection, "branch": branch }),
                |out: &BranchOutput| format!("Deleted {:?} ({}).", out.branch.name, out.branch.id),
            )
            .await
        }
        BranchCommand::Reset { connection, branch } => {
            invoke_and_print(
                ctx,
                "branch.reset",
                json!({ "connection": connection, "branch": branch }),
                |out: &BranchOutput| {
                    format!(
                        "Reset {:?} ({}) to its parent.",
                        out.branch.name, out.branch.id
                    )
                },
            )
            .await
        }
        BranchCommand::Use { connection, branch } => {
            invoke_and_print(
                ctx,
                "connection.use_branch",
                json!({ "connection": connection, "branch": branch }),
                |out: &UseBranchOutput| {
                    format!(
                        "{} now points at {:?} ({}): host {} ({}).",
                        out.connection, out.branch.name, out.branch.id, out.host, out.path
                    )
                },
            )
            .await
        }
    }
}
