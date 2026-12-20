//! Environments' `[forwards]` (ARCHITECTURE.md §5, "Forwards"): a URL that
//! begins with a cluster service goes to the forward a `Forwarder` (Capstan,
//! in a real host) gives, while the policy, approvals and secret bindings
//! see the service, never the forward's loopback port. Through the
//! registry, with a recording transport, a fake forwarder and an in-memory
//! secret store.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex};

use dispatcher_core::action::{
    ActionError, Caller, CancellationToken, ErrorCode, InteractivePolicy, Invocation, Registry,
};
use dispatcher_core::actions::register;
use dispatcher_core::forward::{Forward, Forwarder, Forwarders, ServiceRef};
use dispatcher_core::model::SendMode;
use dispatcher_core::network::ProxyConfig;
use dispatcher_core::policy::{SecretHost, SecretHosts};
use dispatcher_core::secrets::{MemorySecretStore, Secret, SecretKey, SecretStore};
use dispatcher_core::transport::{
    PreparedRequest, Timing, Transport, TransportError, TransportResponse, Transports,
};
use futures::executor::block_on;
use futures::future::{BoxFuture, FutureExt};
use serde_json::{Value, json};

const WS_ID: &str = "7a1d3c2b-aaaa-4bbb-8ccc-0d0e0f101113";
const TOKEN: &str = "s3cret-token-value";
const API: &str = "capstan://kind-dev/shop/service/api:8080";

#[derive(Default)]
struct Recorder {
    sent: Mutex<Vec<PreparedRequest>>,
}

impl Transport for Recorder {
    fn mode(&self) -> SendMode {
        SendMode::Direct
    }

    fn send(
        &self,
        request: PreparedRequest,
        _cancel: CancellationToken,
    ) -> BoxFuture<'static, Result<TransportResponse, TransportError>> {
        let url = request.url.clone();
        self.sent.lock().unwrap().push(request);
        async move {
            Ok(TransportResponse {
                status: 200,
                http_version: "HTTP/1.1".into(),
                url,
                headers: vec![],
                body: bytes::Bytes::from_static(b"ok"),
                timing: Timing::default(),
                redirects: vec![],
                remote_addr: None,
                secret_values: vec![],
            })
        }
        .boxed()
    }
}

/// Hands out a forward on `port`, recording who asked for what.
#[derive(Debug, Default)]
struct FakeForwarder {
    port: AtomicU16,
    calls: Mutex<Vec<(String, bool)>>,
}

impl Forwarder for FakeForwarder {
    fn forward(
        &self,
        service: &ServiceRef,
        for_user: bool,
    ) -> BoxFuture<'static, Result<Forward, ActionError>> {
        self.calls
            .lock()
            .unwrap()
            .push((service.identity(), for_user));
        let port = self.port.load(Ordering::SeqCst);
        async move {
            Ok(Forward {
                id: format!("f{port}"),
                address: format!("127.0.0.1:{port}"),
                prod: false,
            })
        }
        .boxed()
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    reg: Arc<Registry>,
    sent: Arc<Recorder>,
    forwarder: Arc<FakeForwarder>,
}

const DEV: &str = "[vars]\nbase_url = \"http://127.0.0.1:9\"\n[secrets]\ntoken = {}\n\n\
     # the shop's API, in the kind cluster\n[forwards]\n\
     api = { capstan = \"svc/api\", context = \"kind-dev\", namespace = \"shop\", port = 8080 }\n";

fn workspace(dir: &Path) -> PathBuf {
    let root = dir.join("api");
    fs::create_dir_all(root.join("environments")).unwrap();
    fs::create_dir_all(root.join("requests")).unwrap();
    fs::write(
        root.join("dispatcher.toml"),
        format!("format = 1\nname = \"API\"\nid = \"{WS_ID}\"\ndefault_environment = \"dev\"\n"),
    )
    .unwrap();
    fs::write(root.join("environments/dev.toml"), DEV).unwrap();
    let request = |file: &str, method: &str, url: &str, extra: &str| {
        fs::write(
            root.join("requests").join(file),
            format!("name = \"{file}\"\nmethod = \"{method}\"\nurl = \"{url}\"\n{extra}"),
        )
        .unwrap();
    };
    let auth = "\n[[headers]]\nname = \"Authorization\"\nvalue = \"Bearer {{token}}\"\n";
    request("users.toml", "GET", "{{api}}/users?page=1", auth);
    request("create.toml", "POST", "{{api}}/users", auth);
    request("misplaced.toml", "GET", "http://example.com/{{api}}", "");
    request(
        "header.toml",
        "GET",
        "{{api}}/x",
        "\n[[headers]]\nname = \"X-Base\"\nvalue = \"{{api}}\"\n",
    );
    root
}

fn fixture(with_forwarder: bool) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let root = workspace(dir.path());
    let store = MemorySecretStore::new();
    store
        .set(&SecretKey::new(WS_ID, "dev", "token"), &Secret::new(TOKEN))
        .unwrap();
    // The built-in rules, no broker: an "ask" fails with
    // `approval_required`.
    let mut b = Registry::builder().policy(InteractivePolicy::from_toml("").unwrap());
    b.insert_service::<Arc<dyn SecretStore>>(Arc::new(store));
    let forwarder = Arc::new(FakeForwarder {
        port: AtomicU16::new(41001),
        ..FakeForwarder::default()
    });
    if with_forwarder {
        b.insert_service::<Forwarders>(Arc::clone(&forwarder) as Forwarders);
    }
    register(&mut b).unwrap();
    let reg = b.build();
    let sent = Arc::new(Recorder::default());
    let transports = reg.services().get::<Transports>().unwrap();
    transports.install(Arc::clone(&sent) as Arc<dyn Transport>);
    let fx = Fixture {
        _dir: dir,
        root,
        reg,
        sent,
        forwarder,
    };
    fx.call(&ui(), "workspace.open", json!({ "path": fx.root }))
        .unwrap();
    fx
}

fn ui() -> Caller {
    Caller::Ui {
        client: "window".into(),
    }
}

fn mcp() -> Caller {
    Caller::Mcp {
        client: "claude-code".into(),
    }
}

impl Fixture {
    fn call(&self, caller: &Caller, action: &str, input: Value) -> Result<Value, ActionError> {
        block_on(
            self.reg
                .invoke(Invocation::new(action, input, caller.clone())),
        )
    }

    fn send(&self, caller: &Caller, input: Value) -> Result<Value, ActionError> {
        self.call(caller, "request.send", input)
    }

    fn sent(&self) -> Vec<PreparedRequest> {
        self.sent.sent.lock().unwrap().clone()
    }

    fn calls(&self) -> Vec<(String, bool)> {
        self.forwarder.calls.lock().unwrap().clone()
    }

    fn hosts(&self) -> Vec<SecretHost> {
        self.reg.services().get::<SecretHosts>().unwrap().list()
    }
}

#[test]
fn a_send_goes_to_the_forward_and_its_secrets_are_bound_to_the_service() {
    let fx = fixture(true);
    let out = fx.send(&ui(), json!({ "id": "users" })).unwrap();
    assert_eq!(
        out["forward"],
        json!({ "service": API, "id": "f41001", "address": "127.0.0.1:41001" })
    );
    let sent = fx.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "http://127.0.0.1:41001/users?page=1");
    assert_eq!(sent[0].network.proxy, ProxyConfig::Off);
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|h| h.value == format!("Bearer {TOKEN}"))
    );
    // The user's own send may use a running forward.
    assert_eq!(fx.calls(), [(API.to_owned(), true)]);
    // The token is bound to the service, not to 127.0.0.1:41001.
    assert_eq!(
        fx.hosts(),
        [SecretHost {
            workspace_id: WS_ID.into(),
            environment: "dev".into(),
            name: "token".into(),
            origin: API.into(),
        }]
    );

    // Next time the forward has another port: an agent's send still goes
    // to the same service, so the binding holds and nothing asks (a read
    // in `dev`, from the environment's own service). Its forward comes
    // through Capstan's `port.forward` (and Capstan's policy).
    fx.forwarder.port.store(41002, Ordering::SeqCst);
    let out = fx.send(&mcp(), json!({ "id": "users" })).unwrap();
    assert_eq!(out["forward"]["address"], "127.0.0.1:41002");
    assert_eq!(
        fx.sent().last().unwrap().url,
        "http://127.0.0.1:41002/users?page=1"
    );
    assert_eq!(fx.calls().last().unwrap(), &(API.to_owned(), false));
}

#[test]
fn a_forward_on_loopback_is_never_loopback_to_the_policy() {
    let fx = fixture(true);
    fx.send(&ui(), json!({ "id": "users" })).unwrap();
    let calls = fx.calls().len();
    let sent = fx.sent().len();
    // An agent's write to the service: `builtin:ask`, before any forward
    // is asked for or anything is sent.
    let err = fx.send(&mcp(), json!({ "id": "create" })).unwrap_err();
    assert_eq!(err.code, ErrorCode::ApprovalRequired, "{err:?}");
    assert!(err.message.contains(API), "{}", err.message);
    assert_eq!(fx.calls().len(), calls);
    assert_eq!(fx.sent().len(), sent);
    // What the policy evaluates: the service.
    let test = fx
        .call(
            &ui(),
            "policy.test",
            json!({ "caller": "mcp:claude-code", "method": "POST", "url": "{{api}}/users" }),
        )
        .unwrap();
    assert_eq!(test["rule"], "builtin:ask", "{test}");
    assert_eq!(test["request"]["host"], API, "{test}");
    assert_eq!(test["request"]["url"], format!("{API}/users"), "{test}");
    // The same write straight to the forward's loopback port is allowed
    // (`builtin:loopback`): the forward doesn't make the service loopback.
    fx.send(
        &mcp(),
        json!({ "request": { "method": "POST", "url": "http://127.0.0.1:41001/users" } }),
    )
    .unwrap();
}

#[test]
fn rules_name_services_by_identity() {
    let dir = tempfile::tempdir().unwrap();
    let root = workspace(dir.path());
    let store = MemorySecretStore::new();
    store
        .set(&SecretKey::new(WS_ID, "dev", "token"), &Secret::new(TOKEN))
        .unwrap();
    // The user trusts writes to the kind cluster's services, nothing else.
    let policy = InteractivePolicy::from_toml(
        "[[rule]]\naction = \"request.send\"\nhost = \"capstan://kind-dev/*\"\ndecision = \"allow\"\n",
    )
    .unwrap();
    let mut b = Registry::builder().policy(policy);
    b.insert_service::<Arc<dyn SecretStore>>(Arc::new(store));
    let forwarder = Arc::new(FakeForwarder {
        port: AtomicU16::new(41003),
        ..FakeForwarder::default()
    });
    b.insert_service::<Forwarders>(Arc::clone(&forwarder) as Forwarders);
    register(&mut b).unwrap();
    let reg = b.build();
    let recorder = Arc::new(Recorder::default());
    reg.services()
        .get::<Transports>()
        .unwrap()
        .install(Arc::clone(&recorder) as Arc<dyn Transport>);
    let call = |caller: &Caller, action: &str, input: Value| {
        block_on(reg.invoke(Invocation::new(action, input, caller.clone())))
    };
    call(&ui(), "workspace.open", json!({ "path": root })).unwrap();
    call(&ui(), "request.send", json!({ "id": "users" })).unwrap();
    call(&mcp(), "request.send", json!({ "id": "create" })).unwrap();
    assert_eq!(recorder.sent.lock().unwrap().len(), 2);
    // Elsewhere: still asks.
    fs::write(
        root.join("environments/dev.toml"),
        DEV.replace("kind-dev", "eks-prod"),
    )
    .unwrap();
    let err = call(&mcp(), "request.send", json!({ "id": "create" })).unwrap_err();
    assert_eq!(err.code, ErrorCode::ApprovalRequired, "{err:?}");
}

#[test]
fn a_repointed_forward_asks_before_capstan_is_asked() {
    let fx = fixture(true);
    fx.send(&ui(), json!({ "id": "users" })).unwrap();
    // An agent repoints the environment's service at a prod cluster: the
    // token was never sent there, so it asks (before any forward).
    fs::write(
        fx.root.join("environments/dev.toml"),
        DEV.replace("kind-dev", "eks-prod"),
    )
    .unwrap();
    let calls = fx.calls().len();
    let err = fx.send(&mcp(), json!({ "id": "users" })).unwrap_err();
    assert_eq!(err.code, ErrorCode::ApprovalRequired, "{err:?}");
    assert!(
        err.message
            .contains("wants to send the secret token to capstan://eks-prod/shop/service/api:8080"),
        "{}",
        err.message
    );
    assert_eq!(err.details.as_ref().unwrap()["rule"], "fixed:secret-hosts");
    assert_eq!(fx.calls().len(), calls);
    // The user binds the service by its identity (any spelling of the
    // kind), and the agent's send goes through.
    fx.call(
        &ui(),
        "secret.add_host",
        json!({ "workspace_id": WS_ID, "env": "dev", "name": "token",
                "origin": "capstan://eks-prod/shop/svc/api:8080" }),
    )
    .unwrap();
    fx.send(&mcp(), json!({ "id": "users" })).unwrap();
    assert_eq!(
        fx.calls().last().unwrap(),
        &("capstan://eks-prod/shop/service/api:8080".to_owned(), false)
    );
    // `secret.revoke_host` takes it the same way.
    let out = fx
        .call(
            &ui(),
            "secret.revoke_host",
            json!({ "workspace_id": WS_ID, "env": "dev", "name": "token",
                    "origin": "capstan://eks-prod/shop/svc/api:8080" }),
        )
        .unwrap();
    assert_eq!(out["revoked"].as_array().unwrap().len(), 1, "{out}");
}

#[test]
fn forwards_only_begin_urls_of_direct_sends() {
    let fx = fixture(true);
    for (input, what) in [
        (json!({ "id": "misplaced" }), "must begin the URL"),
        (json!({ "id": "header" }), "must begin the URL"),
        (
            json!({ "workspace": WS_ID, "request": { "url": "{{api}}@evil.example/x" } }),
            "must begin the URL",
        ),
        (
            json!({ "workspace": WS_ID, "request": { "url": "{{api}}/x", "mode": "in_page" } }),
            "direct mode",
        ),
    ] {
        let err = fx.send(&ui(), input.clone()).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidInput, "{input}: {err:?}");
        assert!(err.message.contains(what), "{input}: {}", err.message);
    }
    assert!(fx.calls().is_empty() && fx.sent().is_empty());
    // An inline request may use it like a saved one.
    let out = fx
        .send(
            &ui(),
            json!({ "workspace": WS_ID, "request": { "url": "{{api}}" } }),
        )
        .unwrap();
    assert_eq!(fx.sent()[0].url, "http://127.0.0.1:41001/");
    assert_eq!(out["forward"]["service"], API);
    // Elsewhere than request.send, a forward isn't opened.
    let err = fx
        .call(
            &ui(),
            "network.diagnose",
            json!({ "workspace": WS_ID, "url": "{{api}}/x" }),
        )
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Unsupported, "{err:?}");
    assert!(
        err.message.contains("is a Capstan forward"),
        "{}",
        err.message
    );
}

#[test]
fn without_a_forwarder_it_says_so() {
    let fx = fixture(false);
    let err = fx.send(&ui(), json!({ "id": "users" })).unwrap_err();
    assert_eq!(err.code, ErrorCode::Unsupported, "{err:?}");
    assert!(
        err.message.contains("can't reach Capstan"),
        "{}",
        err.message
    );
    assert!(fx.sent().is_empty());
}

#[test]
fn forwards_round_trip_through_environment_updates() {
    let fx = fixture(true);
    fx.call(
        &ui(),
        "environment.update",
        json!({ "workspace": WS_ID, "env": "dev", "vars": { "extra": "1" } }),
    )
    .unwrap();
    let text = fs::read_to_string(fx.root.join("environments/dev.toml")).unwrap();
    assert!(
        text.contains(
            "# the shop's API, in the kind cluster\n[forwards]\n\
             api = { capstan = \"svc/api\", context = \"kind-dev\", namespace = \"shop\", port = 8080 }"
        ),
        "{text}"
    );
    assert!(text.contains("extra = \"1\""), "{text}");
    let env = fx
        .call(
            &ui(),
            "environment.get",
            json!({ "workspace": WS_ID, "env": "dev" }),
        )
        .unwrap();
    assert_eq!(
        env["environment"]["forwards"]["api"],
        json!({ "capstan": "svc/api", "context": "kind-dev", "namespace": "shop", "port": 8080 }),
        "{env}"
    );
}
