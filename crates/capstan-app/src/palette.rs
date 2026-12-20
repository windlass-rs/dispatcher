//! The command palette's entries: every Capstan action (from the
//! registry's specs) and the app's own UI commands, plus the input an
//! action starts with, inferred from what the window shows (the context,
//! the namespace, the selected object).

use serde_json::{Map, Value, json};
use windlass_core::action::ActionSpec;
use windlass_ui::palette::{Inferred, PaletteEntry};

use crate::model::{self, Picked};

/// What a palette row does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// A registry action, by id.
    Action(String),
    Ui(UiCommand),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiCommand {
    PickContext,
    Refresh,
    ToggleAutoRefresh,
    Resources,
    Apply,
    Forwards,
    /// Shows a kind in the browser (an index into [`model::KINDS`]).
    Kind(usize),
    FocusApprovals,
    Settings,
}

const UI: &[(&str, UiCommand)] = &[
    ("Switch Context…", UiCommand::PickContext),
    ("Refresh", UiCommand::Refresh),
    ("Toggle Auto-Refresh", UiCommand::ToggleAutoRefresh),
    ("Show Resources", UiCommand::Resources),
    ("Apply a Manifest…", UiCommand::Apply),
    ("Show Port Forwards", UiCommand::Forwards),
    ("Focus Approvals", UiCommand::FocusApprovals),
    ("Settings…", UiCommand::Settings),
];

/// The UI commands first (with one "Show <kind>" per kind), then every
/// action.
pub fn entries(specs: &[ActionSpec]) -> Vec<PaletteEntry<Command>> {
    UI.iter()
        .map(|(title, command)| PaletteEntry::ui(*title, Command::Ui(*command)))
        .chain(model::KINDS.iter().enumerate().map(|(ix, kind)| {
            PaletteEntry::ui(
                format!("Show {}", kind.label),
                Command::Ui(UiCommand::Kind(ix)),
            )
        }))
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
    pub context: Option<&'a str>,
    /// None: every namespace.
    pub namespace: Option<&'a str>,
    pub picked: Option<&'a Picked>,
}

/// The fields of `schema` the window fills, and the required ones it
/// can't.
pub fn infer(action: &str, schema: &Value, context: &InputContext<'_>) -> Inferred {
    let properties = schema.get("properties").and_then(Value::as_object);
    let has = |name: &str| properties.is_some_and(|p| p.contains_key(name));
    let mut input = Map::new();
    if has("context")
        && let Some(ctx) = context.context
    {
        input.insert("context".into(), json!(ctx));
    }
    let namespace = context
        .picked
        .and_then(|p| p.namespace.as_deref())
        .or(context.namespace);
    if has("namespace")
        && let Some(ns) = namespace
    {
        input.insert("namespace".into(), json!(ns));
    }
    if let Some(picked) = context.picked {
        // `name` is a pod or `kind/name` for these; a bare name elsewhere.
        let by_target = matches!(action, "log.read" | "pod.exec" | "port.forward");
        // `resource.reveal`'s name is a Secret's.
        let fits = action != "resource.reveal" || picked.kind.kind == "Secret";
        if has("name") && fits {
            let name = if by_target {
                model::pod_target(picked)
            } else {
                picked.name.clone()
            };
            input.insert("name".into(), json!(name));
        }
        if has("kind") {
            input.insert("kind".into(), json!(picked.kind.arg));
        }
        if has("object") {
            input.insert("object".into(), json!(picked.label()));
        }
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
    use super::*;

    #[test]
    fn fills_context_namespace_and_the_selection() {
        let schema = json!({
            "properties": { "context": {}, "namespace": {}, "name": {}, "kind": {}, "replicas": {} },
            "required": ["context", "kind", "name", "replicas"],
        });
        let picked = Picked {
            kind: &model::KINDS[1],
            name: "api".into(),
            namespace: Some("shop".into()),
        };
        let context = InputContext {
            context: Some("kind-dev"),
            namespace: Some("default"),
            picked: Some(&picked),
        };
        let inferred = infer("workload.scale", &schema, &context);
        assert_eq!(
            Value::Object(inferred.input),
            json!({ "context": "kind-dev", "namespace": "shop", "name": "api", "kind": "deployments" })
        );
        assert_eq!(inferred.missing, ["replicas"]);

        let logs = json!({ "properties": { "context": {}, "namespace": {}, "name": {} } });
        let inferred = infer("log.read", &logs, &context);
        assert_eq!(inferred.input["name"], json!("deployment/api"));

        let none = infer(
            "context.list",
            &json!({ "properties": { "check": {} } }),
            &context,
        );
        assert!(none.input.is_empty() && none.missing.is_empty());
    }
}
