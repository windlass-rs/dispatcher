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

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
pub struct RelayInput {
    /// The app to add the item to.
    pub app: String,
    /// The item.
    pub text: String,
}

/// This app's identity, for its cross-app calls.
#[derive(Debug, Clone, Copy)]
pub struct Me(pub AppIdentity);

/// `item.relay`: adds an item in another app, through that app's daemon
/// (`mesh::connect`, so it runs there as `app:<this app>`). Must run in
/// this app's daemon: only the advertised daemon may connect as the app.
#[derive(Debug)]
pub struct ItemRelay;

impl Action for ItemRelay {
    const ID: &'static str = "item.relay";
    const TITLE: &'static str = "Relay Item";
    const DESCRIPTION: &'static str = "Adds an item in another app.";
    const SIDE_EFFECT: SideEffect = SideEffect::External;
    type Input = RelayInput;
    type Output = AddOutput;

    fn run(
        &self,
        cx: ActionContext,
        input: RelayInput,
    ) -> BoxFuture<'static, Result<AddOutput, ActionError>> {
        async move {
            let me = cx.service::<Me>()?.0;
            let client = windlass_protocol::mesh::connect(&input.app, &me)
                .await
                .map_err(|e| ActionError::failed(e.to_string()))?;
            client.call::<ItemAdd>(AddInput { text: input.text }).await
        }
        .boxed()
    }
}

/// The user's clients run anything; callers matching `trusted` (caller
/// patterns, the policy engine's `caller_matches`) too; everyone else may
/// read, and is asked before a write.
#[derive(Debug, Default)]
pub struct ReadFreely {
    pub trusted: Vec<String>,
}

impl ApprovalPolicy for ReadFreely {
    fn check(&self, caller: &Caller, spec: &ActionSpec, _input: &Value) -> Decision {
        let trusted = self
            .trusted
            .iter()
            .any(|p| windlass_core::policy::caller_matches(p, caller));
        if trusted || caller.acts_for_user() || spec.side_effect == SideEffect::Read {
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

/// `identity`'s registry, with `broker`. `<PREFIX>_TRUST` (comma-separated
/// caller patterns, `mcp:app:beta` say) names callers allowed everything.
pub fn registry(
    identity: AppIdentity,
    broker: ApprovalBroker<TestApp>,
) -> Result<Arc<Registry<TestApp>>, RegistryError> {
    let trusted = std::env::var(identity.env_var("TRUST"))
        .unwrap_or_default()
        .split(',')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    let mut builder = Registry::<TestApp>::builder()
        .policy(ReadFreely { trusted })
        .approvals(broker)
        .service(Items::default())
        .service(Me(identity));
    builder
        .register(ItemList)?
        .register(ItemAdd)?
        .register(ItemRelay)?;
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
