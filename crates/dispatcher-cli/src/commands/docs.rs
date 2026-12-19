//! `dispatch docs export --out DIR` (hidden): writes the reference data the
//! website (dispatche.rs) builds its reference pages from, so they come from
//! the code and can't go stale.
//!
//! - `actions.json`: every action spec, as `dispatch actions list --json`
//!   prints them, from an embedded host with in-memory secrets.
//! - `cli.json`: the clap command tree (hidden commands and args skipped).
//! - `schemas/<name>.json`: JSON Schemas for the workspace files.
//!
//! The output is deterministic: sorted, pretty-printed, newline-terminated,
//! with nothing that depends on the machine or the clock.
//!
//! The CLI tree and the file schemas come from `windlass-docs` (the same
//! code other apps' `docs export` uses). `actions.json` keeps its own shape
//! (a bare list of specs, which the site reads), and the pages are built by
//! the site (`site/scripts/gen-reference.ts`); ARCHITECTURE.md §12 says why.

use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, CommandFactory, Subcommand};
use dispatcher_core::action::input_schema_for;
use dispatcher_core::model::{Environment, Folder, LocalConfig, Manifest, Request};
use dispatcher_host::Host;
use serde_json::Value;
use windlass_docs::FileSchema;
use windlass_docs::cli::cli_tree;

use crate::cli::Cli;
use crate::exit::Code;

/// Where the schemas are served, as `<BASE>/<name>.json`.
pub const SCHEMA_BASE_URL: &str = "https://dispatche.rs/schema";

/// The key naming a schema's file (`windlass_docs::files::FILE_KEY` for
/// other apps; Dispatcher's published schemas keep theirs).
const FILE_KEY: &str = "x-dispatcher-file";

#[derive(Debug, Args)]
pub struct DocsArgs {
    #[command(subcommand)]
    pub command: DocsCommand,
}

#[derive(Debug, Subcommand)]
pub enum DocsCommand {
    /// Write actions.json, cli.json and schemas/*.json for the website.
    Export(ExportArgs),
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    /// The output directory (created if missing).
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
}

pub fn run(args: &DocsArgs) -> anyhow::Result<Code> {
    match &args.command {
        DocsCommand::Export(export) => {
            let files = export_to(&export.out)?;
            println!("wrote {} files to {}", files.len(), export.out.display());
            Ok(Code::OK)
        }
    }
}

/// Writes every export file under `out` and returns their paths, relative
/// to `out`.
pub fn export_to(out: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    for (name, value) in export()? {
        let path = out.join(&name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let mut text = serde_json::to_string_pretty(&value)?;
        text.push('\n');
        std::fs::write(&path, text).with_context(|| format!("cannot write {}", path.display()))?;
        written.push(PathBuf::from(name));
    }
    Ok(written)
}

/// Every export file: its path (with `/`) and its JSON.
pub fn export() -> anyhow::Result<Vec<(String, Value)>> {
    let mut files = vec![
        ("actions.json".to_owned(), actions()?),
        ("cli.json".to_owned(), cli()?),
    ];
    for (name, schema) in schemas() {
        files.push((format!("schemas/{name}.json"), schema));
    }
    Ok(files)
}

/// Every action spec, sorted by id. Uses in-memory secrets so exporting
/// never touches the keychain. The parked features (ARCHITECTURE.md §14)
/// are left out whatever the user's config says: agent browsing isn't
/// registered and `agent.*` is skipped (the Advanced guide covers both).
fn actions() -> anyhow::Result<Value> {
    let host = Host::builder()
        .memory_secrets()
        .agent_browsing(false)
        .build()?;
    let mut specs = host.specs();
    specs.retain(|s| !s.id.as_str().starts_with("agent."));
    specs.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
    Ok(serde_json::to_value(specs)?)
}

/// The workspace file schemas, as `windlass-docs` publishes them (`$id`
/// under [`SCHEMA_BASE_URL`], the file pattern in `x-dispatcher-file`).
fn schemas() -> Vec<(&'static str, Value)> {
    let entries = [
        (
            "manifest",
            "dispatcher.toml",
            "The workspace manifest. Its presence marks the workspace root.",
            input_schema_for::<Manifest>(),
        ),
        (
            "request",
            "requests/**/*.toml",
            "One HTTP request. Its id is the path under requests/ without the extension.",
            input_schema_for::<Request>(),
        ),
        (
            "environment",
            "environments/*.toml",
            "An environment: variables and the names of the secrets it needs.",
            input_schema_for::<Environment>(),
        ),
        (
            "folder",
            "requests/**/folder.toml",
            "Folder metadata: the display name and the order of its children.",
            input_schema_for::<Folder>(),
        ),
        (
            "local",
            ".dispatcher/local.toml",
            "Per-developer variable overrides. Gitignored.",
            input_schema_for::<LocalConfig>(),
        ),
    ];
    entries
        .into_iter()
        .map(|(name, file, description, schema)| {
            // The type's doc comment says what it is in Rust terms; the file
            // description is what a user editing the file needs.
            let file = FileSchema::new(name, file, description, schema);
            (name, file.to_json(Some(SCHEMA_BASE_URL), FILE_KEY))
        })
        .collect()
}

/// The clap command tree (`windlass_docs::cli::cli_tree`): global flags
/// once, on the root; hidden commands and args, clap's own
/// `--help`/`--version` and the crate version left out (the site takes the
/// version from site/src/data/status.json).
fn cli() -> anyhow::Result<Value> {
    Ok(serde_json::to_value(cli_tree(&Cli::command()))?)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn export_is_deterministic_and_complete() {
        let first = export().unwrap();
        let second = export().unwrap();
        assert_eq!(first, second);
        let names: Vec<&str> = first.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"actions.json"));
        assert!(names.contains(&"cli.json"));
        assert!(names.contains(&"schemas/request.json"));
    }

    #[test]
    fn cli_skips_hidden_commands() {
        let cli = cli().unwrap();
        let names: Vec<&str> = cli["subcommands"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert!(names.contains(&"run"));
        assert!(!names.contains(&"docs"));
    }
}
