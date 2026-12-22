//! The command palette's entries: every Quarry action (from the registry's
//! specs) and the app's own UI commands (grouped: Query, Workspace,
//! Navigation), the top bar's connection and workspace pickers, and the
//! input an action starts with, inferred from what the window shows.

use std::path::{Path, PathBuf};

use gpui::Window;
use serde_json::{Map, Value, json};
use windlass_core::action::ActionSpec;
use windlass_ui::{
    palette::{Inferred, PaletteEntry},
    settings::short_path,
};

use crate::{
    model::{WorkspaceNode, connection_detail},
    sidebar::ActiveConnection,
};

/// What a palette row does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// A registry action, by id.
    Action(String),
    Ui(UiCommand),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiCommand {
    Run,
    Explain,
    Save,
    OpenWorkspace,
    SwitchWorkspace,
    SwitchConnection,
    Refresh,
    ToggleSidebar,
    FocusApprovals,
    Settings,
}

/// The palette's groups, in order (the registry's actions come last).
pub const QUERY_GROUP: &str = "Query";
pub const WORKSPACE_GROUP: &str = "Workspace";
pub const NAVIGATION_GROUP: &str = "Navigation";

/// A UI command's row: title, group, command and the action whose key
/// binding the row shows.
type UiRow = (
    &'static str,
    &'static str,
    UiCommand,
    Option<Box<dyn gpui::Action>>,
);

/// The UI commands, in the palette's order.
fn ui_commands() -> Vec<UiRow> {
    use crate::actions as a;
    vec![
        (
            "Run Statement",
            QUERY_GROUP,
            UiCommand::Run,
            Some(Box::new(a::RunStatement)),
        ),
        (
            "Explain Statement",
            QUERY_GROUP,
            UiCommand::Explain,
            Some(Box::new(a::ExplainStatement)),
        ),
        (
            "Save Query…",
            QUERY_GROUP,
            UiCommand::Save,
            Some(Box::new(a::SaveQuery)),
        ),
        (
            "Switch Connection…",
            WORKSPACE_GROUP,
            UiCommand::SwitchConnection,
            None,
        ),
        (
            "Switch Workspace…",
            WORKSPACE_GROUP,
            UiCommand::SwitchWorkspace,
            None,
        ),
        (
            "Open Workspace…",
            WORKSPACE_GROUP,
            UiCommand::OpenWorkspace,
            Some(Box::new(a::OpenWorkspace)),
        ),
        (
            "Refresh Connections",
            WORKSPACE_GROUP,
            UiCommand::Refresh,
            Some(Box::new(a::Refresh)),
        ),
        (
            "Toggle Sidebar",
            NAVIGATION_GROUP,
            UiCommand::ToggleSidebar,
            Some(Box::new(a::ToggleSidebar)),
        ),
        (
            "Focus Approvals",
            NAVIGATION_GROUP,
            UiCommand::FocusApprovals,
            None,
        ),
        (
            "Settings…",
            NAVIGATION_GROUP,
            UiCommand::Settings,
            Some(Box::new(a::OpenSettings)),
        ),
    ]
}

/// The UI commands first, by group, with their key bindings in `window`;
/// then every action.
pub fn entries(specs: &[ActionSpec], window: &Window) -> Vec<PaletteEntry<Command>> {
    ui_commands()
        .into_iter()
        .map(|(title, group, command, action)| {
            let entry = PaletteEntry::ui(title, Command::Ui(command)).group(group);
            match action {
                // In the app's key context: the palette may open while
                // nothing in the window has focus.
                Some(action) => match windlass_ui::ui::binding_label(
                    action.as_ref(),
                    Some(crate::actions::APP_CONTEXT),
                    window,
                ) {
                    Some(keys) => entry.shortcut(keys),
                    None => entry,
                },
                None => entry,
            }
        })
        .chain(
            specs
                .iter()
                .map(|spec| PaletteEntry::action(spec, Command::Action(spec.id.to_string()))),
        )
        .collect()
}

/// What the top bar's pickers offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Pick {
    Connection(ActiveConnection),
    Workspace(PathBuf),
    OpenWorkspace,
}

/// The connection picker: every loaded connection, under its workspace.
pub fn connection_entries(workspaces: &[WorkspaceNode]) -> Vec<PaletteEntry<Pick>> {
    let mut out = Vec::new();
    for ws in workspaces {
        for conn in ws.connections.loaded().into_iter().flatten() {
            let mut entry = PaletteEntry::ui(
                conn.summary.name.clone(),
                Pick::Connection(ActiveConnection {
                    root: ws.root.clone(),
                    name: conn.summary.name.clone(),
                    engine: conn.summary.engine,
                    prod: conn.summary.prod,
                }),
            )
            .group(ws.label());
            entry.detail = if conn.summary.prod {
                format!("{} · prod", connection_detail(&conn.summary))
            } else {
                connection_detail(&conn.summary)
            };
            out.push(entry);
        }
    }
    out.push(PaletteEntry::ui("Open Workspace…", Pick::OpenWorkspace).group(WORKSPACE_GROUP));
    out
}

/// The workspace picker: the tree's workspaces, then Open Workspace….
pub fn workspace_entries(workspaces: &[WorkspaceNode]) -> Vec<PaletteEntry<Pick>> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    workspaces
        .iter()
        .map(|ws| {
            let mut entry =
                PaletteEntry::ui(ws.label(), Pick::Workspace(ws.root.clone())).group("Workspaces");
            entry.detail = short_path(&ws.root, home.as_deref());
            entry
        })
        .chain(std::iter::once(
            PaletteEntry::ui("Open Workspace…", Pick::OpenWorkspace).group(WORKSPACE_GROUP),
        ))
        .collect()
}

/// What the window knows that an action's input may take.
#[derive(Clone, Debug, Default)]
pub struct InputContext<'a> {
    pub workspace: Option<&'a Path>,
    pub connection: Option<&'a str>,
    pub sql: Option<&'a str>,
    /// The saved query open in the editor.
    pub query: Option<&'a str>,
}

/// The fields of `schema` the context fills, and the required ones it
/// can't.
pub fn infer(action: &str, schema: &Value, context: &InputContext<'_>) -> Inferred {
    let properties = schema.get("properties").and_then(Value::as_object);
    let has = |name: &str| properties.is_some_and(|p| p.contains_key(name));
    let mut input = Map::new();
    if has("workspace")
        && let Some(root) = context.workspace
    {
        input.insert("workspace".into(), json!(root.display().to_string()));
    }
    if has("connection")
        && let Some(connection) = context.connection
    {
        input.insert("connection".into(), json!(connection));
    }
    let takes_sql = matches!(action, "query.run" | "query.explain" | "query.save");
    if takes_sql
        && has("sql")
        && let Some(sql) = context.sql.filter(|s| !s.trim().is_empty())
    {
        input.insert("sql".into(), json!(sql));
    }
    if action == "query.save"
        && let Some(name) = context.query
    {
        input.insert("name".into(), json!(name));
    }
    let missing = schema
        .get("required")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|name| !input.contains_key(*name))
        .map(str::to_owned)
        .collect();
    Inferred { input, missing }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn fills_workspace_connection_and_sql() {
        let schema = json!({
            "properties": {
                "workspace": {}, "connection": {}, "sql": {}, "limit": {}
            },
            "required": ["connection"],
        });
        let root = PathBuf::from("/w");
        let context = InputContext {
            workspace: Some(&root),
            connection: Some("local"),
            sql: Some("select 1"),
            query: None,
        };
        let inferred = infer("query.run", &schema, &context);
        assert_eq!(
            Value::Object(inferred.input),
            json!({ "workspace": "/w", "connection": "local", "sql": "select 1" })
        );
        assert!(inferred.missing.is_empty());

        let save = json!({
            "properties": { "workspace": {}, "name": {}, "sql": {} },
            "required": ["name", "sql"],
        });
        let inferred = infer("query.save", &save, &InputContext::default());
        assert_eq!(inferred.missing, ["name", "sql"]);
    }
}
