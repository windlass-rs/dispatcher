//! The Neon branch actions (`branch.list`, `branch.create`,
//! `branch.delete`, `branch.reset`) and `connection.use_branch`, for
//! Postgres connections with a `[neon]` block. They call the Neon API
//! ([`crate::neon`]) with the connection's API key from the secret store.
//!
//! For agents, the policy decides on the branch the call names
//! ([`BranchTarget`]); the actions then refuse to touch any other branch,
//! and refuse agents the project's default branch and protected branches
//! whatever the policy said.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windlass_core::action::{
    Action, ActionContext, ActionError, ErrorCode, SideEffect, TargetCheck,
};
use windlass_core::secrets::Secret;

use crate::actions::{connection_for, open, relative, store, workspace_error};
use crate::neon::{BRANCH_ID_PREFIX, Branch, NeonApi, NeonError, NeonState, PointInTime};
use crate::policy::{self, BranchTarget};
use crate::trust::ConnectionTrust;
use crate::workspace::{Connection, NeonConfig, Workspace};

fn neon_error(e: NeonError) -> ActionError {
    match &e {
        NeonError::Api { status: 404, .. } | NeonError::NoBranch(_) => {
            ActionError::not_found(e.to_string())
        }
        NeonError::Api {
            status: 400 | 409 | 422,
            ..
        } => ActionError::invalid_input(e.to_string()),
        NeonError::Api { .. } | NeonError::Decode(_) => ActionError::failed(e.to_string()),
        NeonError::Transport(_) => ActionError::transport(e.to_string()),
    }
}

/// What every branch action needs.
struct Neon {
    workspace: Workspace,
    connection: Connection,
    config: NeonConfig,
    key: Secret,
    api: Arc<NeonApi>,
    state: Arc<NeonState>,
    /// The branch target the policy decided on, if it decided on one.
    target: Option<BranchTarget>,
}

impl Neon {
    /// Opens the workspace and connection, checks the call is the one the
    /// policy decided on, and reads the API key.
    fn open(
        cx: &ActionContext,
        workspace: Option<&str>,
        connection: &str,
        raw: &Value,
    ) -> Result<Self, ActionError> {
        let workspace = open(cx, workspace)?;
        let state = cx.service::<NeonState>()?;
        let target = check_branch_target(cx, &workspace, raw, &state)?;
        let connection = connection_for(cx, &workspace, connection)?;
        let config = connection.file.neon.clone().ok_or_else(|| {
            ActionError::invalid_input(format!(
                "connection {:?} has no [neon] block: add `[neon] project_id = \"...\"` to \
                 connections/{}.toml to use branches",
                connection.name, connection.name
            ))
        })?;
        let key = store(cx)?
            .get(&workspace.neon_api_key(&connection.name))
            .map_err(|e| ActionError::failed(e.to_string()))?
            .ok_or_else(|| {
                ActionError::invalid_input(format!(
                    "no Neon API key is stored for {:?}: the user sets it with `quarry \
                     connection password {} --neon-api-key`",
                    connection.name, connection.name
                ))
            })?;
        // Only for the project the user stored it for (`crate::trust`).
        cx.service::<ConnectionTrust>()?
            .check_secret(cx.caller(), &workspace, &connection)?;
        Ok(Self {
            workspace,
            connection,
            config,
            key,
            api: cx.service::<NeonApi>()?,
            state,
            target,
        })
    }

    fn project(&self) -> &str {
        &self.config.project_id
    }

    /// Every branch of the project; remembers the default one.
    async fn branches(&self) -> Result<Vec<Branch>, ActionError> {
        let branches = self
            .api
            .branches(&self.key, self.project())
            .await
            .map_err(neon_error)?;
        self.state.saw_branches(self.project(), &branches);
        Ok(branches)
    }

    /// The branch `given` names (an id `br-...`, else a name).
    async fn find(&self, given: &str) -> Result<Branch, ActionError> {
        self.branches()
            .await?
            .into_iter()
            .find(|b| b.is(given))
            .ok_or_else(|| neon_error(NeonError::NoBranch(given.to_owned())))
    }

    /// The branch the connection points at (`[neon] branch`, else the
    /// project's default), from `branches`.
    fn current<'b>(&self, branches: &'b [Branch]) -> Option<&'b Branch> {
        match &self.config.branch {
            Some(given) => branches.iter().find(|b| b.is(given)),
            None => branches.iter().find(|b| b.default),
        }
    }

    /// For agents: never the default or a protected branch (`touch`:
    /// deleting or resetting), and only the branch the policy decided on.
    fn check_agent(
        &self,
        cx: &ActionContext,
        branch: &Branch,
        touch: bool,
    ) -> Result<(), ActionError> {
        if cx.caller().acts_for_user() {
            return Ok(());
        }
        if touch && branch.default {
            return Err(ActionError::denied(format!(
                "{:?} is the project's default branch: agents can never delete or reset it",
                branch.name
            )));
        }
        if touch && branch.protected {
            return Err(ActionError::denied(format!(
                "{:?} is a protected branch: agents can never delete or reset it",
                branch.name
            )));
        }
        if let Some(target) = &self.target {
            let same_id = target
                .created_in_session
                .as_ref()
                .is_none_or(|id| *id == branch.id);
            let same_name = target.name.as_ref().is_none_or(|n| *n == branch.name);
            if !same_id || !same_name {
                return Err(ActionError::new(
                    ErrorCode::Conflict,
                    "the branch changed after the call was approved; retry",
                ));
            }
        }
        Ok(())
    }
}

/// Refuses a branch call other than the one the policy decided on (and a
/// person may have approved): like the database actions' target check.
fn check_branch_target(
    cx: &ActionContext,
    workspace: &Workspace,
    input: &Value,
    state: &NeonState,
) -> Result<Option<BranchTarget>, ActionError> {
    let approved = match cx.policy_check() {
        TargetCheck::NotApplicable => return Ok(None),
        TargetCheck::Unresolved => None,
        TargetCheck::Resolved(_) => {
            Some(cx.approved_target::<BranchTarget>().ok_or_else(|| {
                ActionError::internal("the approved target is not a Neon branch target")
            })?)
        }
    };
    let now = policy::resolve_branch(
        workspace,
        cx.action().as_str(),
        input,
        Some(state),
        cx.caller(),
    )
    .ok()
    .flatten();
    if now.is_some() && now.as_ref() != approved {
        return Err(ActionError::new(
            ErrorCode::Conflict,
            "the connection or branch changed after the call was approved; retry",
        ));
    }
    Ok(approved.cloned())
}

// ---------------------------------------------------------------- branch.list

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BranchListInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// A connection with a `[neon]` block.
    pub connection: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BranchEntry {
    #[serde(flatten)]
    pub branch: Branch,
    /// The connection points at this branch.
    pub current: bool,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BranchListOutput {
    pub connection: String,
    pub project_id: String,
    pub branches: Vec<BranchEntry>,
}

/// `branch.list`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BranchList;

impl Action for BranchList {
    const ID: &'static str = "branch.list";
    const TITLE: &'static str = "List Neon Branches";
    const DESCRIPTION: &'static str = "Lists the branches of a Neon connection's project: id, \
        name, parent, whether it is the default branch, and which one the connection points at.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = BranchListInput;
    type Output = BranchListOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: BranchListInput,
    ) -> BoxFuture<'static, Result<BranchListOutput, ActionError>> {
        async move {
            let raw = serde_json::to_value(&input).unwrap_or_default();
            let neon = Neon::open(&cx, input.workspace.as_deref(), &input.connection, &raw)?;
            let branches = neon.branches().await?;
            let current = neon.current(&branches).map(|b| b.id.clone());
            Ok(BranchListOutput {
                connection: neon.connection.name.clone(),
                project_id: neon.config.project_id.clone(),
                branches: branches
                    .into_iter()
                    .map(|b| BranchEntry {
                        current: current.as_ref() == Some(&b.id),
                        branch: b,
                    })
                    .collect(),
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- branch.create

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BranchCreateInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// A connection with a `[neon]` block.
    pub connection: String,
    /// The new branch's name. Agents may create `agent/<anything>` without
    /// asking (except from a connection tagged prod).
    pub name: String,
    /// The branch to branch from, an id or a name. Default: the one the
    /// connection points at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Branch from the parent as it was at this point: an RFC 3339
    /// timestamp (`2026-12-01T10:00:00Z`) or an LSN (`0/1F2A3B8`). Default:
    /// its latest state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BranchCreateOutput {
    pub connection: String,
    pub branch: Branch,
    /// The parent it was created from.
    pub parent: String,
    /// The host of its read-write compute endpoint. Point a connection at
    /// the branch with `connection.use_branch`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// `branch.create`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BranchCreate;

impl Action for BranchCreate {
    const ID: &'static str = "branch.create";
    const TITLE: &'static str = "Create Neon Branch";
    const DESCRIPTION: &'static str = "Creates a Neon branch (a copy-on-write copy of the \
        database) from the connection's branch or `parent`, now or as of `at` (a timestamp or \
        LSN), with a compute endpoint. Agents may create branches named `agent/*` without \
        asking, except from a connection tagged prod; other names ask.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = BranchCreateInput;
    type Output = BranchCreateOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: BranchCreateInput,
    ) -> BoxFuture<'static, Result<BranchCreateOutput, ActionError>> {
        async move {
            let name = input.name.trim();
            if name.is_empty() || name.chars().any(char::is_control) {
                return Err(ActionError::invalid_input("give the new branch a name"));
            }
            if name.starts_with(BRANCH_ID_PREFIX) {
                return Err(ActionError::invalid_input(format!(
                    "branch names can't start with {BRANCH_ID_PREFIX:?}: Quarry reads those as ids"
                )));
            }
            let at = input
                .at
                .as_deref()
                .map(PointInTime::parse)
                .transpose()
                .map_err(ActionError::invalid_input)?;
            let raw = serde_json::to_value(&input).unwrap_or_default();
            let neon = Neon::open(&cx, input.workspace.as_deref(), &input.connection, &raw)?;
            let branches = neon.branches().await?;
            let parent = match &input.parent {
                Some(given) => branches.iter().find(|b| b.is(given)),
                None => neon.current(&branches),
            }
            .ok_or_else(|| {
                neon_error(NeonError::NoBranch(
                    input
                        .parent
                        .clone()
                        .or_else(|| neon.config.branch.clone())
                        .unwrap_or_else(|| "(the default branch)".to_owned()),
                ))
            })?;
            let (branch, host) = neon
                .api
                .create_branch(&neon.key, neon.project(), name, &parent.id, at.as_ref())
                .await
                .map_err(neon_error)?;
            neon.state
                .record_created(cx.caller(), neon.project(), &branch);
            Ok(BranchCreateOutput {
                connection: neon.connection.name.clone(),
                parent: parent.name.clone(),
                branch,
                host,
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- branch.delete / branch.reset

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BranchInput {
    /// The workspace: the absolute path of the directory holding
    /// quarry.toml. Default: the one the CLI or `quarry mcp` runs in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// A connection with a `[neon]` block.
    pub connection: String,
    /// The branch: its id (`br-...`) or its name.
    pub branch: String,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct BranchOutput {
    pub connection: String,
    pub branch: Branch,
}

/// `branch.delete`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BranchDelete;

impl Action for BranchDelete {
    const ID: &'static str = "branch.delete";
    const TITLE: &'static str = "Delete Neon Branch";
    const DESCRIPTION: &'static str = "Deletes a Neon branch and its compute. Agents may delete \
        branches named `agent/*` or ones they created in this session; others ask every time, \
        and the default branch never.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = BranchInput;
    type Output = BranchOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: BranchInput,
    ) -> BoxFuture<'static, Result<BranchOutput, ActionError>> {
        async move {
            let raw = serde_json::to_value(&input).unwrap_or_default();
            let neon = Neon::open(&cx, input.workspace.as_deref(), &input.connection, &raw)?;
            let branch = neon.find(&input.branch).await?;
            neon.check_agent(&cx, &branch, true)?;
            neon.api
                .delete_branch(&neon.key, neon.project(), &branch.id)
                .await
                .map_err(neon_error)?;
            neon.state.forget(neon.project(), &branch.id);
            Ok(BranchOutput {
                connection: neon.connection.name.clone(),
                branch,
            })
        }
        .boxed()
    }
}

/// `branch.reset`.
#[derive(Debug, Clone, Copy, Default)]
pub struct BranchReset;

impl Action for BranchReset {
    const ID: &'static str = "branch.reset";
    const TITLE: &'static str = "Reset Neon Branch";
    const DESCRIPTION: &'static str = "Resets a Neon branch to the latest state of its parent; \
        its own changes are lost. Agents may reset branches named `agent/*` or ones they \
        created in this session; others ask every time, and the default branch never.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = BranchInput;
    type Output = BranchOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: BranchInput,
    ) -> BoxFuture<'static, Result<BranchOutput, ActionError>> {
        async move {
            let raw = serde_json::to_value(&input).unwrap_or_default();
            let neon = Neon::open(&cx, input.workspace.as_deref(), &input.connection, &raw)?;
            let branch = neon.find(&input.branch).await?;
            neon.check_agent(&cx, &branch, true)?;
            let parent = branch.parent_id.clone().ok_or_else(|| {
                ActionError::invalid_input(format!(
                    "{:?} has no parent to reset from (it is the root branch)",
                    branch.name
                ))
            })?;
            neon.api
                .reset_branch(&neon.key, neon.project(), &branch.id, &parent)
                .await
                .map_err(neon_error)?;
            Ok(BranchOutput {
                connection: neon.connection.name.clone(),
                branch,
            })
        }
        .boxed()
    }
}

// ---------------------------------------------------------------- connection.use_branch

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct UseBranchOutput {
    pub connection: String,
    pub branch: Branch,
    /// The branch's compute endpoint, now the connection's `host`.
    pub host: String,
    /// The connection file, relative to the workspace root.
    pub path: String,
}

/// `connection.use_branch`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConnectionUseBranch;

impl Action for ConnectionUseBranch {
    const ID: &'static str = "connection.use_branch";
    const TITLE: &'static str = "Point Connection at Neon Branch";
    const DESCRIPTION: &'static str = "Points a Neon connection at a branch: writes the \
        branch's endpoint as `host` and the branch as `[neon] branch` in \
        connections/<name>.toml (nothing changes in Neon). Its password stays the same: \
        branches keep their parent's roles. Agents may point a connection at branches named \
        `agent/*` or ones they created in this session; others ask every time, and so does any \
        connection tagged prod.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = BranchInput;
    type Output = UseBranchOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: BranchInput,
    ) -> BoxFuture<'static, Result<UseBranchOutput, ActionError>> {
        async move {
            let raw = serde_json::to_value(&input).unwrap_or_default();
            let neon = Neon::open(&cx, input.workspace.as_deref(), &input.connection, &raw)?;
            let branch = neon.find(&input.branch).await?;
            neon.check_agent(&cx, &branch, false)?;
            let host = neon
                .api
                .branch_host(&neon.key, neon.project(), &branch.id)
                .await
                .map_err(neon_error)?
                .ok_or_else(|| {
                    ActionError::failed(format!(
                        "branch {:?} has no compute endpoint to connect to",
                        branch.name
                    ))
                })?;
            let path = neon
                .workspace
                .set_neon_branch(&neon.connection.name, &branch.id, &host)
                .map_err(workspace_error)?;
            // The host came from the Neon API for the connection's own
            // project: if the user trusted the connection, it stays trusted.
            let after = neon
                .workspace
                .connection(&neon.connection.name)
                .map_err(workspace_error)?;
            cx.service::<ConnectionTrust>()?
                .moved(
                    &neon.workspace,
                    &neon.connection.name,
                    &neon.connection.file,
                    &after.file,
                )
                .map_err(|e| {
                    ActionError::failed(format!(
                        "pointed {:?} at {:?}, but cannot keep it trusted: {e}",
                        neon.connection.name, branch.name
                    ))
                })?;
            Ok(UseBranchOutput {
                connection: neon.connection.name.clone(),
                path: relative(&neon.workspace, &path),
                branch,
                host,
            })
        }
        .boxed()
    }
}
