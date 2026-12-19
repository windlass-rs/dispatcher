//! A tiny app for the mesh's tests (feature `test-app`): an in-memory list
//! of items, its name from `$WINDLASS_TEST_APP`, so two of them run side by
//! side. The `windlass-mesh-test-app` binary is it on the standard
//! commands; the tests link these action types for typed cross-app calls.

use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, FutureExt};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use windlass_core::Product;
use windlass_core::action::{
    Action, ActionContext, ActionError, ActionSpec, ApprovalBroker, ApprovalPolicy, Caller,
    Decision, Registry, RegistryError, SideEffect, register_approval_actions,
};
use windlass_mcp::{GroupSet, HiddenActions, McpProduct, ToolCatalog, ToolGroupDef};
use windlass_protocol::AppIdentity;

/// The variable that names the test app (default `alpha`).
pub const NAME_ENV: &str = "WINDLASS_TEST_APP";

/// The test app's product marker.
#[derive(Debug)]
pub enum TestApp {}

impl Product for TestApp {
    type Event = windlass_core::events::Event;
    const NO_RESPONDER_MESSAGE: &'static str = "nobody can answer approvals here";
    const APPROVAL_HINT: &'static str = "answer in `windlass approvals watch`";
    const NO_RESPONDER_REASON: &'static str = "no approvals watcher is connected";
    const NO_RESPONDER_ADVICE: &'static str = "Ask the user to run `windlass approvals watch`.";
    const SECRET_ENV_PREFIX: &'static str = "TESTAPP_SECRET_";
}

/// The identity named by `$WINDLASS_TEST_APP`: `alpha` is `Alpha`, socket
/// `alpha.sock`, variables `ALPHA_*`.
pub fn identity() -> AppIdentity {
    let name = std::env::var(NAME_ENV)
        .ok()
        .filter(|n| windlass_protocol::mesh::valid_app_name(n))
        .unwrap_or_else(|| "alpha".to_owned());
    let mut display = name.clone();
    if let Some(first) = display.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    let prefix = name.to_ascii_uppercase().replace('-', "_");
    let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
    let socket = leak(format!("{name}.sock"));
    AppIdentity::new(leak(name), leak(display), leak(prefix), "0.0.1").with_socket_file(socket)
}

/// The items, in memory.
#[derive(Debug, Default)]
pub struct Items(Mutex<Vec<String>>);

#[derive(Debug, Default, Serialize, Deserialize, JsonSchema)]
pub struct ListInput {}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ListOutput {
    pub items: Vec<String>,
}

/// `item.list`: every item. Agents may read.
#[derive(Debug)]
pub struct ItemList;

impl Action for ItemList {
    const ID: &'static str = "item.list";
    const TITLE: &'static str = "List Items";
    const DESCRIPTION: &'static str = "Lists every item.";
    const SIDE_EFFECT: SideEffect = SideEffect::Read;
    type Input = ListInput;
    type Output = ListOutput;

    fn run(
        &self,
        cx: ActionContext,
        _: ListInput,
    ) -> BoxFuture<'static, Result<ListOutput, ActionError>> {
        async move {
            let items = cx.service::<Items>()?;
            let items = items
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            Ok(ListOutput { items })
        }
        .boxed()
    }
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct AddInput {
    /// The item.
    pub text: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AddOutput {
    /// How many items there are now.
    pub count: usize,
}

/// `item.add`: adds an item. Agents (and other apps) are asked.
#[derive(Debug)]
pub struct ItemAdd;

impl Action for ItemAdd {
    const ID: &'static str = "item.add";
    const TITLE: &'static str = "Add Item";
    const DESCRIPTION: &'static str = "Adds an item.";
    const SIDE_EFFECT: SideEffect = SideEffect::Write;
    type Input = AddInput;
    type Output = AddOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: AddInput,
    ) -> BoxFuture<'static, Result<AddOutput, ActionError>> {
        async move {
            let items = cx.service::<Items>()?;
            let mut items = items.0.lock().unwrap_or_else(PoisonError::into_inner);
            items.push(input.text);
            Ok(AddOutput { count: items.len() })
        }
        .boxed()
    }
}

/// The user's clients run anything; everyone else may read, and is asked
/// before a write.
#[derive(Debug, Default)]
pub struct ReadFreely;

impl ApprovalPolicy for ReadFreely {
    fn check(&self, caller: &Caller, spec: &ActionSpec, _input: &Value) -> Decision {
        if caller.acts_for_user() || spec.side_effect == SideEffect::Read {
            Decision::Allow
        } else {
            Decision::ask(format!(
                "{} wants to run {}",
                windlass_core::text::caller_label(caller),
                spec.id
            ))
        }
    }
}

/// The registry, with `broker`.
pub fn registry(broker: ApprovalBroker<TestApp>) -> Result<Arc<Registry<TestApp>>, RegistryError> {
    let mut builder = Registry::<TestApp>::builder()
        .policy(ReadFreely)
        .approvals(broker)
        .service(Items::default());
    builder.register(ItemList)?.register(ItemAdd)?;
    register_approval_actions(&mut builder)?;
    Ok(builder.build())
}

/// What its `mcp` serves: `item.*` in the default group.
pub fn mcp_product(identity: AppIdentity) -> Arc<McpProduct> {
    Arc::new(McpProduct {
        identity,
        instructions: "Items: item.list reads, item.add asks the user first.".into(),
        tools: ToolCatalog {
            groups: vec![
                ToolGroupDef::new("core").ids(["item.list", "item.add"]),
                ToolGroupDef::new("extra"),
            ],
            fallback: 1,
            default: GroupSet::of(0),
            example: "core,extra".into(),
            hidden: HiddenActions::default(),
            hidden_arguments: Vec::new(),
            shape_by_reference: Vec::new(),
        },
        approval_hint: TestApp::APPROVAL_HINT.into(),
    })
}
