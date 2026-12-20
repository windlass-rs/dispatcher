//! The app's own settings file: the context, namespace and kind shown
//! last, and the auto-refresh interval. `$CAPSTAN_APP_CONFIG`, else
//! `<user config dir>/capstan/app.json`. UI state only; nothing an action
//! reads (prod tags and protected namespaces are capstan.toml's).

use std::path::PathBuf;

use capstan_core::CAPSTAN;
use serde::{Deserialize, Serialize};

/// The default auto-refresh interval.
pub const REFRESH_SECS: u64 = 5;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Seconds between auto-refreshes of the table (default 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_secs: Option<u64>,
    /// Auto-refresh is on (default: yes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_refresh: Option<bool>,
}

impl AppConfig {
    pub fn refresh_secs(&self) -> u64 {
        self.refresh_secs.unwrap_or(REFRESH_SECS).max(1)
    }
}

pub fn path() -> Option<PathBuf> {
    CAPSTAN.config_file("APP_CONFIG", "app.json")
}

pub fn read() -> AppConfig {
    path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn write(config: &AppConfig) {
    let Some(path) = path() else {
        return;
    };
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            let text = serde_json::to_string_pretty(config).map_err(std::io::Error::other)?;
            std::fs::write(&path, text)
        });
    if let Err(e) = written {
        eprintln!("capstan: cannot write {}: {e}", path.display());
    }
}
