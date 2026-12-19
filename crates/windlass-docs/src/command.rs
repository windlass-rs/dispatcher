//! `<program> docs export --out DIR` (feature `command`), for an app on
//! `windlass-cli`'s standard commands. The app adds a (hidden) variant to
//! its subcommand enum and calls [`run`]:
//!
//! ```ignore
//! #[derive(Subcommand)]
//! enum Command {
//!     // ... the app's commands
//!     #[command(hide = true)]
//!     Docs(windlass_docs::command::DocsArgs),
//!     #[command(flatten)]
//!     Standard(StandardCommand),
//! }
//!
//! Command::Docs(args) => windlass_docs::command::run::<_, Cli>(&APP, &docs_config(), args),
//! ```

use std::path::PathBuf;

use clap::{Args, CommandFactory, Subcommand};
use windlass_cli::Code;
use windlass_cli::commands::{AppRuntime, export_specs};
use windlass_cli::export::ExportOptions;

use crate::cli::cli_tree;
use crate::{FileSchema, PageOptions, Reference};

/// `docs`.
#[derive(Debug, Clone, Args)]
pub struct DocsArgs {
    #[command(subcommand)]
    pub command: DocsCommand,
}

/// `docs export`.
#[derive(Debug, Clone, Subcommand)]
pub enum DocsCommand {
    /// Write the reference (actions.json, cli.json, schemas/*.json and
    /// Markdown pages under reference/) for a website.
    Export {
        /// The output directory (created if missing).
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },
}

/// What the app adds to its reference beyond actions and commands.
#[derive(Debug, Clone, Default)]
pub struct DocsConfig {
    /// Its file schemas, in sidebar order.
    pub files: Vec<FileSchema>,
    /// Where its pages are served (default `/reference`).
    pub link_base: Option<String>,
    /// Where its file schemas are served, if they are.
    pub schema_base_url: Option<String>,
}

/// The app's reference: its actions (from its embedded registry, version
/// left out), its CLI (`C`, with the app's words filled in) and `config`'s
/// files.
pub fn reference<A: AppRuntime, C: CommandFactory>(
    app: &A,
    config: &DocsConfig,
) -> anyhow::Result<Reference> {
    let actions = export_specs(app, ExportOptions { version: false })?;
    let cli = cli_tree(&windlass_cli::commands::command::<C>(app));
    Ok(Reference::new(actions)
        .with_cli(cli)
        .with_files(config.files.iter().cloned()))
}

/// The page options for `app` and `config`.
pub fn page_options<A: AppRuntime>(app: &A, config: &DocsConfig) -> PageOptions {
    let mut options = PageOptions::new(app.cli().program);
    if let Some(base) = &config.link_base {
        options = options.link_base(base.clone());
    }
    if let Some(url) = &config.schema_base_url {
        options = options.schema_base_url(url.clone());
    }
    options
}

/// Runs `docs export`.
pub fn run<A: AppRuntime, C: CommandFactory>(
    app: &A,
    config: &DocsConfig,
    args: &DocsArgs,
) -> anyhow::Result<Code> {
    match &args.command {
        DocsCommand::Export { out } => {
            let written =
                reference::<A, C>(app, config)?.write_to(out, &page_options(app, config))?;
            println!("wrote {} files to {}", written.len(), out.display());
            Ok(Code::OK)
        }
    }
}
