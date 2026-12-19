//! The reference of the kernel's own actions (`approval.*`, `policy.*`),
//! which every app on the standard commands registers, for the kernel's
//! docs: `cargo run -p windlass-docs --example kernel-reference -- DIR`.
//!
//! The registry here holds only those actions, on a placeholder product
//! with a rule type of no conditions: their schemas don't depend on either.

use std::path::PathBuf;
use std::sync::Arc;

use windlass_cli::CliApp;
use windlass_cli::export::{ExportOptions, actions_export};
use windlass_core::Product;
use windlass_core::action::{Registry, register_approval_actions};
use windlass_core::policy::{Condition, Rule, RuleError, register_policy_actions};
use windlass_docs::{PageOptions, Reference};
use windlass_protocol::AppIdentity;

/// The placeholder product: "your app".
enum Kernel {}

impl Product for Kernel {
    type Event = windlass_core::events::Event;
    windlass_core::cli_product_texts!(program: "app", env_prefix: "APP");
}

windlass_core::policy_rule! {
    /// A rule with the kernel's fields only.
    pub struct KernelRule {}
}

impl Rule for KernelRule {
    type Target = ();
    const USER_CLIENTS_REASON: &'static str = "the user's own clients act for them";
    const LIST_HINT: &'static str = "";

    fn conditions(&self) -> Result<Vec<Arc<dyn Condition<()>>>, RuleError> {
        Ok(Vec::new())
    }
}

const IDENTITY: AppIdentity = AppIdentity::new("windlass", "Windlass", "APP", "0.0.0");

fn main() -> anyhow::Result<()> {
    let Some(out) = std::env::args_os().nth(1).map(PathBuf::from) else {
        anyhow::bail!("usage: kernel-reference DIR");
    };
    let mut builder = Registry::<Kernel>::builder();
    register_approval_actions(&mut builder)?;
    register_policy_actions::<_, KernelRule>(&mut builder)?;
    let registry = builder.build();
    let app = CliApp::new(IDENTITY, "app", "0.0.0");
    let export = actions_export(&app, registry.specs(), ExportOptions { version: false });
    let written = Reference::new(export).write_to(&out, &PageOptions::new("<app>"))?;
    println!("wrote {} files to {}", written.len(), out.display());
    Ok(())
}
