//! The command palette's entries: every Quarry action (from the registry's
//! specs) and the app's own UI commands, plus the input an action starts
//! with, inferred from what the window shows.

use std::path::Path;

use serde_json::{Map, Value, json};
use windlass_core::action::ActionSpec;
use windlass_ui::palette::{Inferred, PaletteEntry};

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
    Refresh,
    ToggleSidebar,
    FocusApprovals,
    Settings,
}

const UI: &[(&str, UiCommand)] = &[
    ("Run Statement", UiCommand::Run),
    ("Explain Statement", UiCommand::Explain),
    ("Save Query…", UiCommand::Save),
    ("Open Workspace…", UiCommand::OpenWorkspace),
    ("Refresh Connections", UiCommand::Refresh),
    ("Toggle Sidebar", UiCommand::ToggleSidebar),
    ("Focus Approvals", UiCommand::FocusApprovals),
    ("Settings…", UiCommand::Settings),
];

/// The UI commands first, then every action.
pub fn entries(specs: &[ActionSpec]) -> Vec<PaletteEntry<Command>> {
    UI.iter()
        .map(|(title, command)| PaletteEntry::ui(*title, Command::Ui(*command)))
        .chain(
            specs
                .iter()
                .map(|spec| PaletteEntry::action(spec, Command::Action(spec.id.to_string()))),
        )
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
