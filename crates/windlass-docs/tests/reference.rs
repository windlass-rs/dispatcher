//! `docs export` on a bare test app: what the reference holds (actions
//! without the version, the CLI tree without hidden commands, file
//! schemas), the pages it writes, and that two runs write the same bytes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, LazyLock};

use clap::{Parser, Subcommand};
use futures::FutureExt;
use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use windlass_cli::CliApp;
use windlass_cli::commands::{AppRuntime, GlobalArgs, StandardCommand};
use windlass_core::Product;
use windlass_core::action::{
    Action, ActionContext, ActionError, ActionSpec, ApprovalPolicy, Caller, Decision, Registry,
    SideEffect, input_schema_for,
};
use windlass_docs::FileSchema;
use windlass_docs::command::{DocsArgs, DocsConfig, page_options, reference};
use windlass_mcp::{GroupSet, HiddenActions, McpProduct, ToolCatalog, ToolGroupDef};
use windlass_protocol::AppIdentity;

enum Demo {}

impl Product for Demo {
    type Event = windlass_core::events::Event;
    windlass_core::cli_product_texts!(program: "demo", env_prefix: "DEMO");
}

const IDENTITY: AppIdentity = AppIdentity::new("demo", "Demo", "DEMO", "9.9.9");

static APP: LazyLock<CliApp> = LazyLock::new(|| CliApp::new(IDENTITY, "demo", "9.9.9"));

/// Input of `item.get`.
#[derive(Debug, Deserialize, JsonSchema)]
struct GetInput {
    /// The item's id.
    id: String,
}

/// Output of `item.get`.
#[derive(Debug, Serialize, JsonSchema)]
struct GetOutput {
    /// Its title.
    title: String,
}

struct GetItem;

impl Action for GetItem {
    const ID: &'static str = "item.get";
    const TITLE: &'static str = "Get Item";
    const DESCRIPTION: &'static str = "Reads one item. Its title only.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = GetInput;
    type Output = GetOutput;

    fn run(
        &self,
        _cx: ActionContext,
        input: GetInput,
    ) -> BoxFuture<'static, Result<GetOutput, ActionError>> {
        async move { Ok(GetOutput { title: input.id }) }.boxed()
    }
}

struct AllowAll;

impl ApprovalPolicy for AllowAll {
    fn check(&self, _: &Caller, _: &ActionSpec, _: &serde_json::Value) -> Decision {
        Decision::Allow
    }
}

struct Runtime;

impl AppRuntime for Runtime {
    type Product = Demo;

    fn cli(&self) -> &CliApp {
        &APP
    }

    fn embedded_registry(&self, _root: Option<&Path>) -> anyhow::Result<Arc<Registry<Demo>>> {
        let mut builder = Registry::<Demo>::builder().policy(AllowAll);
        builder.register(GetItem)?;
        Ok(builder.build())
    }

    fn daemon_registry(&self) -> anyhow::Result<Arc<Registry<Demo>>> {
        self.embedded_registry(None)
    }

    fn mcp_product(&self) -> Arc<McpProduct> {
        Arc::new(McpProduct {
            identity: IDENTITY,
            instructions: "Test.".into(),
            tools: ToolCatalog {
                groups: vec![ToolGroupDef::new("core").ids(["item.get"])],
                fallback: 0,
                default: GroupSet::of(0),
                example: "core".into(),
                hidden: HiddenActions::default(),
                hidden_arguments: Vec::new(),
                shape_by_reference: Vec::new(),
            },
            approval_hint: Demo::APPROVAL_HINT.into(),
        })
    }

    fn mcp_http_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 7998))
    }
}

/// Demo: items your agent can read.
#[derive(Debug, Parser)]
#[command(name = "demo")]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print an item.
    Get {
        /// The item's id.
        id: String,
    },
    #[command(hide = true)]
    Docs(DocsArgs),
    #[command(flatten)]
    Standard(StandardCommand),
}

/// `demo.toml`.
#[derive(Debug, Deserialize, JsonSchema)]
#[allow(dead_code)]
struct Manifest {
    /// The workspace's name.
    name: String,
}

fn config() -> DocsConfig {
    DocsConfig {
        files: vec![FileSchema::new(
            "manifest",
            "demo.toml",
            "The workspace manifest.",
            input_schema_for::<Manifest>(),
        )],
        schema_base_url: Some("https://demo.example/schema".into()),
        ..DocsConfig::default()
    }
}

#[test]
fn the_reference_holds_actions_commands_and_files() {
    let reference = reference::<_, Cli>(&Runtime, &config()).unwrap();
    assert_eq!(reference.actions.format, 1);
    assert_eq!(reference.actions.app.name, "demo");
    assert_eq!(
        reference.actions.app.version, None,
        "committed exports have no version"
    );
    assert_eq!(reference.actions.actions[0].id.as_str(), "item.get");

    let cli = reference.cli.as_ref().unwrap();
    let names: Vec<&str> = cli.subcommands.iter().map(|c| c.name.as_str()).collect();
    assert!(names.contains(&"get"), "{names:?}");
    assert!(names.contains(&"actions"), "{names:?}");
    assert!(!names.contains(&"docs"), "hidden: {names:?}");
    let actions = cli
        .subcommands
        .iter()
        .find(|c| c.name == "actions")
        .unwrap();
    assert!(
        actions
            .subcommands
            .iter()
            .any(|c| c.path == "demo actions export")
    );
    // The app's words are filled in.
    let mcp = cli.subcommands.iter().find(|c| c.name == "mcp").unwrap();
    assert!(
        mcp.about.as_deref().unwrap().contains("Serve Demo"),
        "{mcp:?}"
    );

    let options = page_options(&Runtime, &config());
    let json = reference.json_files(&options).unwrap();
    let names: Vec<&str> = json.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["actions.json", "cli.json", "schemas/manifest.json"]);
    let schema = &json[2].1;
    assert_eq!(schema["$id"], "https://demo.example/schema/manifest.json");
    assert_eq!(schema["x-windlass-file"], "demo.toml");
    assert_eq!(schema["description"], "The workspace manifest.");
}

#[test]
fn pages_are_starlight_markdown() {
    let reference = reference::<_, Cli>(&Runtime, &config()).unwrap();
    let pages = reference.pages(&page_options(&Runtime, &config()));
    let paths: Vec<&str> = pages.iter().map(|p| p.path.as_str()).collect();
    for path in [
        "reference/actions/index.md",
        "reference/actions/item/get.md",
        "reference/cli/demo.md",
        "reference/cli/get.md",
        "reference/files/manifest.md",
    ] {
        assert!(paths.contains(&path), "{path} in {paths:?}");
    }
    let page = |path: &str| &pages.iter().find(|p| p.path == path).unwrap().content;
    let action = page("reference/actions/item/get.md");
    assert!(action.starts_with("---\ntitle: \"item.get\"\n"), "{action}");
    assert!(
        action.contains("demo call item.get --input '{\"id\":\"<id>\"}'"),
        "{action}"
    );
    assert!(
        action.contains(
            "| `id`<br><span class=\"wl-type\">string, required</span> | The item's id. |"
        )
    );
    assert!(action.contains("**Get Item.** Reads one item."), "{action}");
    let root = page("reference/cli/demo.md");
    assert!(root.contains("[`demo get`](/reference/cli/get/)"), "{root}");
    assert!(root.contains("## Global options"), "{root}");
    let file = page("reference/files/manifest.md");
    assert!(
        file.contains("#:schema https://demo.example/schema/manifest.json"),
        "{file}"
    );
}

#[test]
fn writing_twice_gives_the_same_bytes() {
    let options = page_options(&Runtime, &config());
    let write = || {
        let dir = tempfile::tempdir().unwrap();
        let reference = reference::<_, Cli>(&Runtime, &config()).unwrap();
        let mut written = reference.write_to(dir.path(), &options).unwrap();
        written.sort();
        let files: Vec<(String, String)> = written
            .iter()
            .map(|p| {
                let text = std::fs::read_to_string(dir.path().join(p)).unwrap();
                (p.display().to_string(), text)
            })
            .collect();
        files
    };
    let first = write();
    assert_eq!(first, write());
    assert!(first.iter().all(|(_, text)| text.ends_with('\n')));
}
