//! MCP over streamable HTTP: `?root=` on the endpoint URL names the client
//! root of every call of the session, as a daemon connection's
//! `ClientInfo::root` does over the socket.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use futures::FutureExt;
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use windlass_core::Product;
use windlass_core::action::{
    ActionContext, ActionError, ActionSpec, ApprovalPolicy, Caller, Decision, Registry, SideEffect,
};
use windlass_core::events::Event;
use windlass_mcp::{GroupSet, HiddenActions, McpProduct, ToolCatalog, ToolGroupDef};
use windlass_protocol::{AppIdentity, Backend, RegistryBackend};

enum TestApp {}

impl Product for TestApp {
    type Event = Event;
    windlass_core::cli_product_texts!(program: "test-app", env_prefix: "TESTAPP");
}

const IDENTITY: AppIdentity = AppIdentity::new("test-app", "Test App", "TESTAPP", "0.0.0");

fn product() -> Arc<McpProduct> {
    Arc::new(McpProduct {
        identity: IDENTITY,
        instructions: "Test.".into(),
        tools: ToolCatalog {
            groups: vec![ToolGroupDef::new("core")],
            fallback: 0,
            default: GroupSet::of(0),
            example: "core".into(),
            hidden: HiddenActions::default(),
            hidden_arguments: Vec::new(),
            shape_by_reference: Vec::new(),
        },
        approval_hint: TestApp::APPROVAL_HINT.into(),
    })
}

/// Every call may run, except `test.who`: only for a verified app
/// connection from `beta` (a rule `mcp:app:beta`).
struct AllowAll;

impl ApprovalPolicy for AllowAll {
    fn check(&self, caller: &Caller, spec: &ActionSpec, _: &Value) -> Decision {
        if spec.id.as_str() != "test.who"
            || windlass_core::policy::caller_matches("mcp:app:beta", caller)
        {
            Decision::Allow
        } else {
            Decision::Deny(format!(
                "only app beta, not {}",
                windlass_core::policy::caller_text(caller)
            ))
        }
    }
}

/// One read action, `test.root`, that returns the call's client root.
fn backend() -> Arc<dyn Backend<Event = Event>> {
    let spec = ActionSpec {
        id: "test.root".parse().unwrap(),
        title: "Root".into(),
        description: "The client's root.".into(),
        side_effect: SideEffect::Read,
        long_running: false,
        input_schema: json!({ "type": "object" }),
        output_schema: json!({}),
    };
    let handler = |cx: ActionContext, _: Value| {
        let root = cx.client_root().map(|p| p.display().to_string());
        async move { Ok::<_, ActionError>(json!({ "root": root })) }.boxed()
    };
    let mut builder = Registry::<TestApp>::builder().policy(AllowAll);
    builder.register_dynamic(spec, Arc::new(handler)).unwrap();
    let who = ActionSpec {
        id: "test.who".parse().unwrap(),
        title: "Who".into(),
        description: "Only for app beta.".into(),
        side_effect: SideEffect::Read,
        long_running: false,
        input_schema: json!({ "type": "object" }),
        output_schema: json!({}),
    };
    let handler = |_: ActionContext, _: Value| async { Ok::<_, ActionError>(json!({})) }.boxed();
    builder.register_dynamic(who, Arc::new(handler)).unwrap();
    Arc::new(RegistryBackend::try_tokio(builder.build()).unwrap())
}

async fn root_seen(url: &str, token: &str) -> Result<Value, String> {
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(url).auth_header(token.to_owned()),
    );
    let client = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("http-test", "1.0"),
    )
    .serve(transport)
    .await
    .unwrap();
    let out = client
        .peer()
        .call_tool(CallToolRequestParams::new("test.root"))
        .await;
    client.cancel().await.unwrap();
    let out = out.map_err(|e| e.to_string())?;
    assert_ne!(out.is_error, Some(true), "{out:?}");
    let text = serde_json::to_value(&out.content[0]).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_owned();
    Ok(serde_json::from_str(&text).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_url_names_the_client_root() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = tokio_util_stop();
    let server = tokio::spawn(windlass_mcp::http::serve(
        product(),
        listener,
        backend(),
        "secret",
        stop.1,
    ));
    let base = windlass_mcp::http::url(addr);

    let out = root_seen(&format!("{base}?root=%2Fw%2Fmy%20notes"), "secret").await;
    assert_eq!(out, Ok(json!({ "root": "/w/my notes" })));
    let out = root_seen(&base, "secret").await;
    assert_eq!(out, Ok(json!({ "root": null })));
    let error = root_seen(&format!("{base}?tools=core&root=relative"), "secret")
        .await
        .unwrap_err();
    assert!(error.contains("not an absolute path"), "{error}");

    let _ = stop.0.send(());
    let _ = server.await;
}

/// An MCP client can't claim the app mesh's `app:` names: one that calls
/// itself `app:beta` runs as `mcp:app_beta`, which an `mcp:app:beta` rule
/// doesn't match.
#[tokio::test(flavor = "multi_thread")]
async fn a_client_named_like_an_app_is_not_that_app() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = tokio_util_stop();
    let server = tokio::spawn(windlass_mcp::http::serve(
        product(),
        listener,
        backend(),
        "secret",
        stop.1,
    ));
    let transport = StreamableHttpClientTransport::from_config(
        StreamableHttpClientTransportConfig::with_uri(windlass_mcp::http::url(addr))
            .auth_header("secret".to_owned()),
    );
    let client = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("app:beta", "1.0"),
    )
    .serve(transport)
    .await
    .unwrap();
    let out = client
        .peer()
        .call_tool(CallToolRequestParams::new("test.who"))
        .await
        .unwrap();
    client.cancel().await.unwrap();
    assert_eq!(out.is_error, Some(true), "{out:?}");
    let text = serde_json::to_string(&out.content).unwrap();
    assert!(text.contains("not mcp:app_beta"), "{text}");
    assert_eq!(windlass_mcp::caller_name(Some("app:beta")), "app_beta");
    assert_eq!(
        windlass_mcp::caller_name(Some("")),
        windlass_mcp::UNKNOWN_CLIENT
    );

    let _ = stop.0.send(());
    let _ = server.await;
}

/// A shutdown signal for `serve`.
fn tokio_util_stop() -> (
    tokio::sync::oneshot::Sender<()>,
    impl std::future::Future<Output = ()> + Send + 'static,
) {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    (tx, async move {
        let _ = rx.await;
    })
}
