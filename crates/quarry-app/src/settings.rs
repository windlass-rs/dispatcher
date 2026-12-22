//! Quarry's settings: the kernel's frame (where actions run, the policy
//! file and audit log) plus what only Quarry has: the approved-workspaces
//! file, the workspaces the tree shows, and where passwords live.

use std::path::PathBuf;

use gpui::Context;
use quarry_core::Quarry;
use quarry_daemon::QUARRY;
use windlass_core::Product as _;
use windlass_keychain::SecretsChoice;
use windlass_ui::settings::{Settings, SettingsSection};

pub use windlass_ui::settings::SettingsEvent;

use crate::{api::Api, config};

/// The settings view.
pub type QuarrySettings = Settings<quarry_core::QuarryEvent>;

/// The settings for a window showing `workspaces` in its tree.
pub fn new(api: Api, workspaces: &[PathBuf], cx: &mut Context<QuarrySettings>) -> QuarrySettings {
    let mut shown = SettingsSection::new("Workspaces")
        .description("The folders the tree shows; the window remembers them.");
    for root in workspaces {
        let label = root.file_name().map_or_else(
            || "Workspace".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        shown = shown.path(label, Some(root.clone()));
    }
    let shown = shown
        .path("Remembered in", config::path())
        .note("Open another one with ⌘O, or from the workspace pill.");
    Settings::new(api, cx)
        .path(
            "Approved workspaces",
            quarry_daemon::known_workspaces_path(),
        )
        .section(shown)
        .section(
            SettingsSection::new("Secrets")
                .description("Database passwords and API keys: never in the workspace files.")
                .row(
                    "Stored in",
                    SecretsChoice::from_env(QUARRY.env_prefix)
                        .describe(QUARRY.env_prefix, Quarry::SECRET_ENV_PREFIX),
                )
                .note("Agents and MCP clients can't read or write them."),
        )
}
