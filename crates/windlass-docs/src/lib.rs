//! Reference docs for a Windlass app, generated from its code, as an opt-in
//! extension: no app has to depend on this crate.
//!
//! Inputs (each optional but the first):
//!
//! - the action schema export (`windlass_cli::export`, what `<program>
//!   actions export` writes): every action's id, side effect and JSON
//!   Schemas;
//! - the CLI tree ([`cli::cli_tree`], feature `cli-tree`): the app's clap
//!   command, hidden commands skipped;
//! - file schemas ([`FileSchema`]): the JSON Schemas of the app's own files.
//!
//! [`Reference::write_to`] writes them as JSON (`actions.json`, `cli.json`,
//! `schemas/<name>.json`) and as Starlight-ready Markdown under
//! `reference/` ([`pages`]): one page per action plus an overview, one per
//! top-level command plus the program's, one per file. A site copies (or
//! points its content collection at) `reference/`; nothing else is needed
//! to build the pages, no Node step included.
//!
//! The output is deterministic (sorted, no paths, timestamps or version),
//! so it can be committed and checked for drift in CI:
//! `scripts/generated-docs.sh --check` in this repository is the recipe.
//!
//! Feature `command`: [`command::DocsArgs`], a `docs export --out DIR`
//! subcommand for an app on `windlass-cli`'s standard commands.

pub mod cli;
#[cfg(feature = "command")]
pub mod command;
pub mod files;
pub mod markdown;
pub mod pages;

use std::path::{Path, PathBuf};

use anyhow::Context;
use serde_json::Value;
use windlass_cli::export::{ActionsExport, json_text};

pub use crate::cli::CliCommand;
pub use crate::files::FileSchema;
pub use crate::pages::{Page, PageOptions};

/// Everything the reference is generated from.
#[derive(Debug, Clone, PartialEq)]
pub struct Reference {
    pub actions: ActionsExport,
    pub cli: Option<CliCommand>,
    pub files: Vec<FileSchema>,
}

impl Reference {
    /// A reference of `actions` only.
    pub fn new(actions: ActionsExport) -> Self {
        Self {
            actions,
            cli: None,
            files: Vec::new(),
        }
    }

    pub fn with_cli(mut self, cli: CliCommand) -> Self {
        self.cli = Some(cli);
        self
    }

    pub fn with_files(mut self, files: impl IntoIterator<Item = FileSchema>) -> Self {
        self.files.extend(files);
        self
    }

    /// The JSON files: `actions.json`, `cli.json`, `schemas/<name>.json`.
    pub fn json_files(&self, options: &PageOptions) -> anyhow::Result<Vec<(String, Value)>> {
        let mut files = vec![(
            "actions.json".to_owned(),
            serde_json::to_value(&self.actions)?,
        )];
        if let Some(cli) = &self.cli {
            files.push(("cli.json".to_owned(), serde_json::to_value(cli)?));
        }
        for file in &self.files {
            files.push((
                format!("schemas/{}.json", file.name),
                file.to_json(options.schema_base_url.as_deref(), &options.file_key),
            ));
        }
        Ok(files)
    }

    /// The Markdown pages, with paths under `reference/`.
    pub fn pages(&self, options: &PageOptions) -> Vec<Page> {
        let mut out = Vec::new();
        let page = |path: String, content: String| Page {
            path: format!("reference/{path}"),
            content,
        };
        out.push(page(
            "actions/index.md".into(),
            pages::actions_index(&self.actions.actions, options),
        ));
        for (i, spec) in self.actions.actions.iter().enumerate() {
            out.push(page(
                pages::action_path(spec.id.as_str()),
                pages::action_page(spec, i + 1, options),
            ));
        }
        if let Some(root) = &self.cli {
            out.push(page(
                format!("cli/{}.md", root.name),
                pages::cli_root_page(root, options),
            ));
            for (i, cmd) in root.subcommands.iter().enumerate() {
                out.push(page(
                    format!("cli/{}.md", cmd.name),
                    pages::cli_command_page(cmd, root, i + 1, options),
                ));
            }
        }
        for (i, file) in self.files.iter().enumerate() {
            out.push(page(
                format!("files/{}.md", file.name),
                pages::file_page(file, i, options),
            ));
        }
        out
    }

    /// Writes the JSON files and the pages under `out` and returns their
    /// paths, relative to `out`. Files from an earlier run that this one
    /// doesn't write stay: clear the directory first (the drift-check
    /// script does).
    pub fn write_to(&self, out: &Path, options: &PageOptions) -> anyhow::Result<Vec<PathBuf>> {
        let mut written = Vec::new();
        let mut write = |name: &str, text: &str| -> anyhow::Result<()> {
            let path = out.join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("cannot create {}", parent.display()))?;
            }
            std::fs::write(&path, text)
                .with_context(|| format!("cannot write {}", path.display()))?;
            written.push(PathBuf::from(name));
            Ok(())
        };
        for (name, value) in self.json_files(options)? {
            write(&name, &json_text(&value)?)?;
        }
        for page in self.pages(options) {
            write(&page.path, &page.content)?;
        }
        Ok(written)
    }
}
