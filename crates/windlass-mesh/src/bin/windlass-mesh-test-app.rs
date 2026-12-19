//! The mesh tests' app (`windlass_mesh::test_app`) on the standard
//! commands: `daemon`, `approvals`, `mcp`, `call`, ...

use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, LazyLock};

use clap::{Parser, Subcommand};
use windlass_cli::commands::{self, AppRuntime, GlobalArgs, StandardCommand};
use windlass_cli::{CliApp, Code};
use windlass_core::action::{ApprovalBroker, Registry};
use windlass_mcp::McpProduct;
use windlass_mesh::test_app::{self, TestApp};

static APP: LazyLock<CliApp> = LazyLock::new(|| {
    CliApp::new(test_app::identity(), "windlass-mesh-test-app", "0.0.1").with_mesh(true)
});

struct Runtime;

impl AppRuntime for Runtime {
    type Product = TestApp;

    fn cli(&self) -> &CliApp {
        &APP
    }

    fn embedded_registry(&self, _root: Option<&Path>) -> anyhow::Result<Arc<Registry<TestApp>>> {
        Ok(test_app::registry(
            APP.identity,
            ApprovalBroker::no_responder(),
        )?)
    }

    fn daemon_registry(&self) -> anyhow::Result<Arc<Registry<TestApp>>> {
        Ok(test_app::registry(
            APP.identity,
            ApprovalBroker::interactive(),
        )?)
    }

    fn mcp_product(&self) -> Arc<McpProduct> {
        test_app::mcp_product(APP.identity)
    }

    fn mcp_http_addr(&self) -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 0))
    }
}

#[derive(Debug, Parser)]
#[command(name = "windlass-mesh-test-app")]
struct Cli {
    #[command(flatten)]
    global: GlobalArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(flatten)]
    Standard(StandardCommand),
}

fn main() -> ExitCode {
    let cli: Cli = commands::parse(&Runtime);
    windlass_cli::run_main(&APP, || -> anyhow::Result<Code> {
        let Command::Standard(command) = &cli.command;
        commands::run::<_, Cli>(&Runtime, &cli.global, None, command)
    })
}
