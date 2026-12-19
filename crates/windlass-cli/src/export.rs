//! The action schema export: every action an app registers, with its JSON
//! Schemas, in one versioned JSON document (`<program> actions export`,
//! feature `clap`, wraps [`actions_export`] and [`write_json`]).
//!
//! Format 1:
//!
//! ```json
//! {
//!   "format": 1,
//!   "app": {
//!     "name": "notes",
//!     "display_name": "Notes",
//!     "program": "notes",
//!     "version": "0.1.0"
//!   },
//!   "actions": [
//!     {
//!       "id": "note.create",
//!       "title": "Create Note",
//!       "description": "...",
//!       "side_effect": "write",
//!       "long_running": false,
//!       "input_schema": { "...": "JSON Schema 2020-12" },
//!       "output_schema": { "...": "JSON Schema 2020-12" }
//!     }
//!   ]
//! }
//! ```
//!
//! - `actions` are the specs of the app's own registry (built in-process,
//!   never a daemon's, whose runtime actions vary), sorted by id; each one
//!   is an `ActionSpec` as `actions list --json` prints it.
//! - `app.version` is left out when the export is committed (reference
//!   docs), so a release bump doesn't change it ([`ExportOptions`]).
//! - The output is deterministic: object keys sorted, pretty-printed,
//!   newline-terminated, with no paths or timestamps.
//! - Fields may be added within a format; a removed or changed field bumps
//!   [`FORMAT`]. Readers check `format` first.

use std::path::Path;

use anyhow::Context;
use serde::{Deserialize, Serialize};
use windlass_core::action::ActionSpec;

use crate::CliApp;

/// The export's format version ([`ActionsExport::format`]).
pub const FORMAT: u32 = 1;

/// The schema export document (see the module docs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionsExport {
    /// [`FORMAT`] when written.
    pub format: u32,
    pub app: ExportedApp,
    /// Sorted by id.
    pub actions: Vec<ActionSpec>,
}

/// Who exported: the app's identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportedApp {
    /// The identity's name (`notes`).
    pub name: String,
    /// The name people read (`Notes`).
    pub display_name: String,
    /// The binary, as users type it (`notes`).
    pub program: String,
    /// The app's version; absent in committed exports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// What [`actions_export`] includes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportOptions {
    /// Include `app.version`. Off for exports committed to a repository,
    /// so a release doesn't make them stale.
    pub version: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self { version: true }
    }
}

/// The export of `specs` for `app`, sorted by id.
pub fn actions_export(
    app: &CliApp,
    specs: impl IntoIterator<Item = ActionSpec>,
    options: ExportOptions,
) -> ActionsExport {
    let mut actions: Vec<ActionSpec> = specs.into_iter().collect();
    actions.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    ActionsExport {
        format: FORMAT,
        app: ExportedApp {
            name: app.identity.name.to_owned(),
            display_name: app.identity.display_name.to_owned(),
            program: app.program.to_owned(),
            version: options.version.then(|| app.identity.version.to_owned()),
        },
        actions,
    }
}

/// `value` as the export writes JSON: pretty, keys sorted (through
/// `serde_json::Value`), newline-terminated.
pub fn json_text<T: Serialize>(value: &T) -> anyhow::Result<String> {
    let value = serde_json::to_value(value)?;
    let mut text = serde_json::to_string_pretty(&value)?;
    text.push('\n');
    Ok(text)
}

/// Writes `value` to `path` ([`json_text`]), creating its directory.
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> anyhow::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    std::fs::write(path, json_text(value)?)
        .with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;
    use windlass_core::action::SideEffect;
    use windlass_protocol::AppIdentity;

    use super::*;

    fn spec(id: &str) -> ActionSpec {
        ActionSpec {
            id: id.parse().unwrap(),
            title: "T".into(),
            description: "D.".into(),
            side_effect: SideEffect::Read,
            long_running: false,
            input_schema: json!({ "type": "object" }),
            output_schema: json!({}),
        }
    }

    #[test]
    fn export_is_sorted_versioned_and_round_trips() {
        let app = CliApp::new(
            AppIdentity::new("demo", "Demo", "DEMO", "1.2.3"),
            "demo",
            "1.2.3",
        );
        let export = actions_export(
            &app,
            [spec("b.get"), spec("a.list")],
            ExportOptions::default(),
        );
        assert_eq!(export.format, 1);
        assert_eq!(export.app.version.as_deref(), Some("1.2.3"));
        let ids: Vec<&str> = export.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["a.list", "b.get"]);
        let text = json_text(&export).unwrap();
        assert!(text.ends_with("}\n"));
        assert_eq!(
            serde_json::from_str::<ActionsExport>(&text).unwrap(),
            export
        );

        let committed = actions_export(&app, [spec("a.list")], ExportOptions { version: false });
        assert!(!json_text(&committed).unwrap().contains("version"));
    }
}
