//! The app's own settings file: the workspaces shown in the tree.
//! `$QUARRY_APP_CONFIG`, else `<user config dir>/quarry/app.json`.
//! UI state only; nothing an action reads.

use std::path::PathBuf;

use quarry_daemon::QUARRY;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
struct AppConfig {
    #[serde(default)]
    workspaces: Vec<PathBuf>,
}

pub fn path() -> Option<PathBuf> {
    QUARRY.config_file("APP_CONFIG", "app.json")
}

fn read() -> AppConfig {
    path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The workspaces the tree showed last.
pub fn workspaces() -> Vec<PathBuf> {
    read().workspaces
}

/// Remembers the tree's workspaces.
pub fn remember_workspaces(roots: &[PathBuf]) {
    let Some(path) = path() else {
        return;
    };
    let config = AppConfig {
        workspaces: roots.to_vec(),
    };
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            let text = serde_json::to_string_pretty(&config).map_err(std::io::Error::other)?;
            std::fs::write(&path, text)
        });
    if let Err(e) = written {
        eprintln!("quarry: cannot write {}: {e}", path.display());
    }
}
