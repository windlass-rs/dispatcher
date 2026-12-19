//! Quarry's settings: the kernel's frame (where actions run, the policy
//! file and audit log) plus what only Quarry has: the approved-workspaces
//! file and where passwords live.

use gpui::Context;
use quarry_core::Quarry;
use quarry_daemon::QUARRY;
use windlass_core::Product as _;
use windlass_keychain::SecretsChoice;
use windlass_ui::settings::{Settings, SettingsSection};

pub use windlass_ui::settings::SettingsEvent;

use crate::api::Api;

/// The settings view.
pub type QuarrySettings = Settings<quarry_core::QuarryEvent>;

pub fn new(api: Api, cx: &mut Context<QuarrySettings>) -> QuarrySettings {
    Settings::new(api, cx)
        .path(
            "Approved workspaces",
            quarry_daemon::known_workspaces_path(),
        )
        .section(
            SettingsSection::new("Passwords").row(
                "Stored in",
                SecretsChoice::from_env(QUARRY.env_prefix)
                    .describe(QUARRY.env_prefix, Quarry::SECRET_ENV_PREFIX),
            ),
        )
}
