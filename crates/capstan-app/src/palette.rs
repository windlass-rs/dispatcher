//! The command palette's entries: every Capstan action (from the
//! registry's specs) and the app's own UI commands, plus the input an
//! action starts with, inferred from what the window shows (the context,
//! the namespace, the selected object).

use gpui::Window;
use serde_json::{Map, Value, json};
use windlass_core::action::ActionSpec;
use windlass_ui::palette::{Inferred, PaletteEntry};

use crate::{
    actions::{
        APP_CONTEXT, OpenSettings, PickContext, PickNamespace, Refresh, ShowApply, ShowForwards,
        ShowResources,
    },
    model::{self, Picked},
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
    PickContext,
    PickNamespace,
    Refresh,
    ToggleAutoRefresh,
    Apply,
    Forwards,
    /// Shows a kind in the browser (an index into [`model::KINDS`]).
    Kind(usize),
    FocusApprovals,
    Settings,
}

/// Shows the keys bound to `action` in the main window's key context.
trait Keys: Sized {
    fn keys(self, action: &dyn gpui::Action, window: &Window) -> Self;
}

impl Keys for PaletteEntry<Command> {
    fn keys(self, action: &dyn gpui::Action, window: &Window) -> Self {
        match windlass_ui::ui::binding_label(action, Some(APP_CONTEXT), window) {
            Some(keys) => self.shortcut(keys),
            None => self,
        }
    }
}

/// The palette's headings.
pub const NAVIGATION: &str = "Navigation";
pub const CONTEXT: &str = "Context";

/// Navigation (every kind, the apply page, the forwards), the context and
/// namespace pickers, the window's commands, then every action; each with
/// its key binding in `window`, when it has one.
pub fn entries(specs: &[ActionSpec], window: &Window) -> Vec<PaletteEntry<Command>> {
    let ui = |title: &str, command: UiCommand| PaletteEntry::ui(title, Command::Ui(command));
    let nav = |title: String, command: UiCommand| ui(&title, command).group(NAVIGATION);
    let mut out: Vec<PaletteEntry<Command>> = model::KINDS
        .iter()
        .enumerate()
        .map(|(ix, kind)| {
            let entry = nav(format!("Show {}", kind.label), UiCommand::Kind(ix));
            if ix == 0 {
                entry.keys(&ShowResources, window)
            } else {
                entry
            }
        })
        .collect();
    out.extend([
        nav("Apply a manifest…".into(), UiCommand::Apply).keys(&ShowApply, window),
        nav("Show port forwards".into(), UiCommand::Forwards).keys(&ShowForwards, window),
        ui("Switch context…", UiCommand::PickContext)
            .group(CONTEXT)
            .keys(&PickContext, window),
        ui("Switch namespace…", UiCommand::PickNamespace)
            .group(CONTEXT)
            .keys(&PickNamespace, window),
        ui("Refresh", UiCommand::Refresh).keys(&Refresh, window),
        ui("Turn auto-refresh on or off", UiCommand::ToggleAutoRefresh),
        ui("Focus approvals", UiCommand::FocusApprovals),
        ui("Settings…", UiCommand::Settings).keys(&OpenSettings, window),
    ]);
    out.extend(
        specs
            .iter()
            .map(|spec| PaletteEntry::action(spec, Command::Action(spec.id.to_string()))),
    );
    out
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
