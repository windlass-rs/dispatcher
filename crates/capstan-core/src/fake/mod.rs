//! A small in-memory Kubernetes API server for tests (feature `fake-api`):
//! enough of the API for Capstan's actions, over plain HTTP on a loopback
//! port, so tests need no cluster.
//!
//! It serves the built-in kinds ([`crate::kinds::BUILTIN`]): list (label
//! selectors `a=b` and `a!=b`), get, server-side apply and merge patches
//! (a recursive merge; `dryRun=All` stores nothing), replace, delete, the
//! `scale` subresource, pod logs (`tailLines`, `previous`) and `/version`,
//! and over WebSockets (the channel protocols kube speaks) `exec` and
//! `portforward` ([`stream`]). Every request is recorded
//! ([`FakeApi::requests`]). A pod port can be served by a real server
//! ([`FakeApi::route`]). It is not a conformance-grade server: apply
//! merges, and field ownership is a simple model: objects stored with
//! [`FakeApi::put_as`] and applied ones record each leaf field's manager,
//! an apply that changes a field another manager owns fails with the
//! API server's conflict (`Apply failed with 1 conflict: ...`) unless it
//! forces (`force=true`), and an apply's `metadata.resourceVersion` is a
//! precondition. Lists are single fields; merge patches record no owner.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::kinds::{BUILTIN, KindDef};

mod stream;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    plural: String,
    namespace: String,
    name: String,
}

#[derive(Debug, Default)]
struct Store {
    objects: BTreeMap<Key, Value>,
    logs: HashMap<(String, String), String>,
    previous_logs: HashMap<(String, String), String>,
    requests: Vec<String>,
    /// Field owners: an object's leaf fields (`.data.a`) → its manager.
    owners: BTreeMap<Key, BTreeMap<String, String>>,
    version: u64,
    /// Pod ports served by a real server: (pod, port) → its address.
    routes: HashMap<(String, u16), SocketAddr>,
}

type Shared = Arc<Mutex<Store>>;

fn lock(state: &Shared) -> std::sync::MutexGuard<'_, Store> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The running fake. Stops when dropped.
#[derive(Debug)]
pub struct FakeApi {
    url: String,
    state: Shared,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeApi {
    /// Starts it on a free loopback port.
    ///
    /// # Panics
    ///
    /// When it can't bind a port or start its runtime (tests only).
    #[allow(clippy::expect_used)]
    pub fn start() -> Self {
        let std_listener =
            std::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).expect("bind");
        std_listener.set_nonblocking(true).expect("nonblocking");
        let addr = std_listener.local_addr().expect("addr");
        let state: Shared = Arc::default();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let served = Arc::clone(&state);
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(std_listener).expect("listener");
                let app = Router::new().fallback(handle).with_state(served);
                let _ = axum::serve(listener, app)
                    .with_graceful_shutdown(async {
                        let _ = rx.await;
                    })
                    .await;
            });
        });
        Self {
            url: format!("http://{addr}"),
            state,
            shutdown: Some(tx),
            thread: Some(thread),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// A kubeconfig whose contexts all point at this server, each as
    /// `(context, user)` with a bearer token `token-<user>`.
    pub fn kubeconfig(&self, contexts: &[(&str, &str)]) -> String {
        let mut out = String::from("apiVersion: v1\nkind: Config\n");
        if let Some((first, _)) = contexts.first() {
            out.push_str(&format!("current-context: {first}\n"));
        }
        out.push_str("clusters:\n");
        for (ctx, _) in contexts {
            out.push_str(&format!(
                "- name: {ctx}\n  cluster:\n    server: {}\n",
                self.url
            ));
        }
        out.push_str("users:\n");
        for (_, user) in contexts {
            out.push_str(&format!(
                "- name: {user}\n  user:\n    token: token-{user}\n"
            ));
        }
        out.push_str("contexts:\n");
        for (ctx, user) in contexts {
            out.push_str(&format!(
                "- name: {ctx}\n  context:\n    cluster: {ctx}\n    user: {user}\n"
            ));
        }
        out
    }

    /// Stores `object` (by its apiVersion, kind, namespace and name),
    /// filling in uid, resourceVersion and creationTimestamp when missing.
    pub fn put(&self, object: Value) {
        let mut store = lock(&self.state);
        let Some((def, key)) = key_of(&object) else {
            return;
        };
        let _ = def;
        let object = stamp(&mut store, object, None);
        store.owners.remove(&key);
        store.objects.insert(key, object);
    }

    /// Stores `object` as [`FakeApi::put`] does, every field owned by
    /// `manager` (as `kubectl create` or Helm would leave it).
    pub fn put_as(&self, manager: &str, object: Value) {
        let Some((_, key)) = key_of(&object) else {
            return;
        };
        let owners = leaves(&object)
            .into_iter()
            .map(|(path, _)| (path, manager.to_owned()))
            .collect();
        self.put(object);
        lock(&self.state).owners.insert(key, owners);
    }

    /// The manager of `field` (`.data.a`) of a stored object, if any.
    pub fn owner(&self, kind: &str, namespace: &str, name: &str, field: &str) -> Option<String> {
        let def = BUILTIN.iter().find(|d| d.kind == kind)?;
        let key = Key {
            plural: def.plural.into(),
            namespace: if def.namespaced {
                namespace.into()
            } else {
                String::new()
            },
            name: name.into(),
        };
        lock(&self.state).owners.get(&key)?.get(field).cloned()
    }

    /// The stored object of `kind` (a built-in kind name), if any.
    pub fn get(&self, kind: &str, namespace: &str, name: &str) -> Option<Value> {
        let def = BUILTIN.iter().find(|d| d.kind == kind)?;
        let key = Key {
            plural: def.plural.into(),
            namespace: if def.namespaced {
                namespace.into()
            } else {
                String::new()
            },
            name: name.into(),
        };
        lock(&self.state).objects.get(&key).cloned()
    }

    pub fn set_logs(&self, namespace: &str, pod: &str, text: &str, previous: Option<&str>) {
        let mut store = lock(&self.state);
        store
            .logs
            .insert((namespace.into(), pod.into()), text.into());
        if let Some(previous) = previous {
            store
                .previous_logs
                .insert((namespace.into(), pod.into()), previous.into());
        }
    }

    /// Serves pod `pod`'s port `port` from a real server at `to`: a port
    /// forward to it connects there and relays the bytes both ways, so a
    /// test can put a real server (an HTTP mock, a database) behind a
    /// forward. Other ports keep the built-in answer.
    pub fn route(&self, pod: &str, port: u16, to: SocketAddr) {
        lock(&self.state).routes.insert((pod.to_owned(), port), to);
    }

    /// Every request so far: `METHOD /path?query`.
    pub fn requests(&self) -> Vec<String> {
        lock(&self.state).requests.clone()
    }

    /// Drops every object and log, and the request log.
    pub fn clear(&self) {
        let mut store = lock(&self.state);
        store.objects.clear();
        store.owners.clear();
        store.logs.clear();
        store.previous_logs.clear();
        store.requests.clear();
        store.routes.clear();
    }
}

impl Drop for FakeApi {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn def_of(api_version: &str, kind: &str) -> Option<&'static KindDef> {
    let (group, version) = api_version.split_once('/').unwrap_or(("", api_version));
    BUILTIN
        .iter()
        .find(|d| d.kind == kind && d.group == group && d.version == version)
}

fn key_of(object: &Value) -> Option<(&'static KindDef, Key)> {
    let def = def_of(
        object.get("apiVersion")?.as_str()?,
        object.get("kind")?.as_str()?,
    )?;
    let name = object.pointer("/metadata/name")?.as_str()?.to_owned();
    let namespace = if def.namespaced {
        object
            .pointer("/metadata/namespace")
            .and_then(Value::as_str)
            .unwrap_or("default")
            .to_owned()
    } else {
        String::new()
    };
    Some((
        def,
        Key {
            plural: def.plural.into(),
            namespace,
            name,
        },
    ))
}

/// Server-set fields: uid and creationTimestamp kept from `live`, a new
/// resourceVersion, a managedFields entry (to be stripped by Capstan).
fn stamp(store: &mut Store, mut object: Value, live: Option<&Value>) -> Value {
    store.version += 1;
    let version = store.version;
    let meta = object
        .as_object_mut()
        .map(|o| {
            o.entry("metadata")
                .or_insert_with(|| Value::Object(Map::new()))
        })
        .and_then(Value::as_object_mut);
    if let Some(meta) = meta {
        let keep = |key: &str| live.and_then(|l| l.pointer(&format!("/metadata/{key}")).cloned());
        let uid = keep("uid")
            .or_else(|| meta.get("uid").cloned())
            .unwrap_or_else(|| json!(format!("uid-{version}")));
        let created = keep("creationTimestamp")
            .or_else(|| meta.get("creationTimestamp").cloned())
            .unwrap_or_else(|| json!(crate::ops::now_rfc3339()));
        meta.insert("uid".into(), uid);
        meta.insert("creationTimestamp".into(), created);
        meta.insert("resourceVersion".into(), json!(version.to_string()));
        meta.insert(
            "managedFields".into(),
            json!([{ "manager": "fake", "operation": "Apply" }]),
        );
    }
    object
}

/// What a path names, after `/api/v1` or `/apis/<group>/<version>`.
#[derive(Debug)]
enum Target {
    /// The group version's resource list (discovery).
    Resources(String, String),
    List {
        def: &'static KindDef,
        namespace: Option<String>,
    },
    Object {
        def: &'static KindDef,
        namespace: String,
        name: String,
        sub: Option<String>,
    },
}

fn parse_path(path: &str) -> Option<Target> {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    let (group, version, rest) = match parts.as_slice() {
        ["api", v, rest @ ..] => ("", *v, rest),
        ["apis", g, v, rest @ ..] => (*g, *v, rest),
        _ => return None,
    };
    let find = |plural: &str| {
        BUILTIN
            .iter()
            .find(|d| d.plural == plural && d.group == group && d.version == version)
    };
    let owned = |s: &str| s.to_owned();
    Some(match rest {
        [] => Target::Resources(group.into(), version.into()),
        ["namespaces", ns, plural, rest @ ..] => {
            let def = find(plural)?;
            match rest {
                [] => Target::List {
                    def,
                    namespace: Some(owned(ns)),
                },
                [name] => Target::Object {
                    def,
                    namespace: owned(ns),
                    name: owned(name),
                    sub: None,
                },
                [name, sub] => Target::Object {
                    def,
                    namespace: owned(ns),
                    name: owned(name),
                    sub: Some(owned(sub)),
                },
                _ => return None,
            }
        }
        [plural] => Target::List {
            def: find(plural)?,
            namespace: None,
        },
        [plural, name] => Target::Object {
            def: find(plural)?,
            namespace: String::new(),
            name: owned(name),
            sub: None,
        },
        _ => return None,
    })
}

fn query(uri: &axum::http::Uri) -> HashMap<String, String> {
    uri.query()
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), decode(v)))
        .collect()
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap_or_default()
}

fn status(code: u16, reason: &str, message: &str) -> Response {
    json_response(
        StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &json!({
            "kind": "Status", "apiVersion": "v1", "metadata": {},
            "status": "Failure", "message": message, "reason": reason, "code": code,
        }),
    )
}

fn not_found(def: &KindDef, name: &str) -> Response {
    let resource = if def.group.is_empty() {
        def.plural.to_owned()
    } else {
        format!("{}.{}", def.plural, def.group)
    };
    status(404, "NotFound", &format!("{resource} \"{name}\" not found"))
}

fn api_version(def: &KindDef) -> String {
    if def.group.is_empty() {
        def.version.to_owned()
    } else {
        format!("{}/{}", def.group, def.version)
    }
}

fn labels_match(object: &Value, selector: &str) -> bool {
    let labels = object
        .pointer("/metadata/labels")
        .and_then(Value::as_object);
    let label = |k: &str| labels.and_then(|l| l.get(k)).and_then(Value::as_str);
    selector
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .all(|term| {
            if let Some((k, v)) = term.split_once("!=") {
                label(k.trim()) != Some(v.trim())
            } else if let Some((k, v)) = term.split_once('=') {
                label(k.trim().trim_end_matches('=')) == Some(v.trim().trim_start_matches('='))
            } else {
                label(term.trim()).is_some()
            }
        })
}

/// `patch` merged into `base`: objects recursively, everything else
/// replaced; with `nulls_delete`, a `null` removes the key (merge patch).
fn merge(base: &mut Value, patch: &Value, nulls_delete: bool) {
    match (base, patch) {
        (Value::Object(b), Value::Object(p)) => {
            for (k, v) in p {
                if v.is_null() && nulls_delete {
                    b.remove(k);
                } else {
                    merge(b.entry(k.clone()).or_insert(Value::Null), v, nulls_delete);
                }
            }
        }
        (b, p) => *b = p.clone(),
    }
}

/// An object's leaf fields as `(.a.b, value)`, without the identity and
/// server-set ones (apiVersion, kind, name, namespace, resourceVersion,
/// ...) and status. Lists are leaves.
fn leaves(object: &Value) -> Vec<(String, Value)> {
    fn walk(prefix: &str, v: &Value, out: &mut Vec<(String, Value)>) {
        match v {
            Value::Object(map) if !map.is_empty() => {
                for (k, v) in map {
                    walk(&format!("{prefix}.{k}"), v, out);
                }
            }
            _ => out.push((prefix.to_owned(), v.clone())),
        }
    }
    const SKIP: &[&str] = &[
        ".apiVersion",
        ".kind",
        ".status",
        ".metadata.name",
        ".metadata.namespace",
        ".metadata.resourceVersion",
        ".metadata.uid",
        ".metadata.creationTimestamp",
        ".metadata.managedFields",
        ".metadata.generation",
    ];
    let mut out = Vec::new();
    walk("", object, &mut out);
    out.retain(|(path, _)| {
        !SKIP
            .iter()
            .any(|s| path == s || path.starts_with(&format!("{s}.")))
    });
    out
}

/// The value at a `.a.b` path.
fn at<'a>(object: &'a Value, path: &str) -> Option<&'a Value> {
    path.trim_start_matches('.')
        .split('.')
        .try_fold(object, |v, k| v.get(k))
}

/// The API server's message for `conflicts` (manager, field): `Apply
/// failed with 1 conflict: conflict with "kubectl-create" using v1:
/// .data.a`, or one `conflicts with "m" using v1:` block per manager with
/// `- .field` lines.
fn conflict_message(conflicts: &[(String, String)]) -> String {
    let n = conflicts.len();
    if let [(manager, field)] = conflicts {
        return format!(
            "Apply failed with 1 conflict: conflict with \"{manager}\" using v1: {field}"
        );
    }
    let mut by: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (manager, field) in conflicts {
        by.entry(manager).or_default().push(field);
    }
    let blocks: Vec<String> = by
        .iter()
        .map(|(manager, fields)| {
            let lines: Vec<String> = fields.iter().map(|f| format!("- {f}")).collect();
            format!(
                "conflicts with \"{manager}\" using v1:\n{}",
                lines.join("\n")
            )
        })
        .collect();
    format!("Apply failed with {n} conflicts: {}", blocks.join("\n"))
}

async fn handle(State(state): State<Shared>, mut req: Request) -> Response {
    if req.headers().contains_key(header::SEC_WEBSOCKET_KEY) {
        return stream::upgrade(&state, &mut req);
    }
    let method = req.method().clone();
    let uri = req.uri().clone();
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = axum::body::to_bytes(req.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap_or_default();
    let mut store = lock(&state);
    store.requests.push(format!(
        "{method} {}{}",
        uri.path(),
        uri.query()
            .map(|q| format!("?{}", decode(q)))
            .unwrap_or_default()
    ));
    let q = query(&uri);
    match uri.path() {
        "/version" => {
            return json_response(
                StatusCode::OK,
                &json!({ "major": "1", "minor": "33", "gitVersion": "v1.33.0-fake", "platform": "fake" }),
            );
        }
        "/api" => {
            return json_response(
                StatusCode::OK,
                &json!({ "kind": "APIVersions", "versions": ["v1"], "serverAddressByClientCIDRs": [] }),
            );
        }
        "/apis" => {
            let mut groups: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
            for d in BUILTIN.iter().filter(|d| !d.group.is_empty()) {
                let versions = groups.entry(d.group).or_default();
                if !versions.contains(&d.version) {
                    versions.push(d.version);
                }
            }
            let groups: Vec<Value> = groups
                .iter()
                .map(|(g, vs)| {
                    let versions: Vec<Value> = vs
                        .iter()
                        .map(|v| json!({ "groupVersion": format!("{g}/{v}"), "version": v }))
                        .collect();
                    json!({ "name": g, "versions": versions, "preferredVersion": versions[0] })
                })
                .collect();
            return json_response(
                StatusCode::OK,
                &json!({ "kind": "APIGroupList", "apiVersion": "v1", "groups": groups }),
            );
        }
        _ => {}
    }
    let Some(target) = parse_path(uri.path()) else {
        return status(
            404,
            "NotFound",
            &format!("the server could not find {}", uri.path()),
        );
    };
    match (target, method) {
        (Target::Resources(group, version), Method::GET) => {
            let resources: Vec<Value> = BUILTIN
                .iter()
                .filter(|d| d.group == group && d.version == version)
                .map(|d| {
                    json!({
                        "name": d.plural, "singularName": d.kind.to_ascii_lowercase(),
                        "namespaced": d.namespaced, "kind": d.kind,
                        "verbs": ["get", "list", "patch", "delete", "update", "create"],
                    })
                })
                .collect();
            let gv = if group.is_empty() {
                version
            } else {
                format!("{group}/{version}")
            };
            json_response(
                StatusCode::OK,
                &json!({ "kind": "APIResourceList", "groupVersion": gv, "resources": resources }),
            )
        }
        (Target::List { def, namespace }, Method::GET) => {
            let selector = q.get("labelSelector").cloned().unwrap_or_default();
            let items: Vec<Value> = store
                .objects
                .iter()
                .filter(|(k, _)| {
                    k.plural == def.plural && namespace.as_ref().is_none_or(|ns| &k.namespace == ns)
                })
                .map(|(_, v)| v.clone())
                .filter(|v| labels_match(v, &selector))
                .collect();
            json_response(
                StatusCode::OK,
                &json!({
                    "apiVersion": api_version(def), "kind": format!("{}List", def.kind),
                    "metadata": { "resourceVersion": store.version.to_string() },
                    "items": items,
                }),
            )
        }
        (
            Target::Object {
                def,
                namespace,
                name,
                sub,
            },
            method,
        ) => {
            let key = Key {
                plural: def.plural.into(),
                namespace: namespace.clone(),
                name: name.clone(),
            };
            let live = store.objects.get(&key).cloned();
            let patch: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let dry_run = q.get("dryRun").is_some_and(|v| v == "All");
            match (sub.as_deref(), method) {
                (None, Method::GET) => match live {
                    Some(v) => json_response(StatusCode::OK, &v),
                    None => not_found(def, &name),
                },
                (None, Method::DELETE) => match store.objects.remove(&key) {
                    Some(v) => {
                        store.owners.remove(&key);
                        json_response(StatusCode::OK, &v)
                    }
                    None => not_found(def, &name),
                },
                (None, Method::PUT) => {
                    let Some(live) = live else {
                        return not_found(def, &name);
                    };
                    let want = patch.pointer("/metadata/resourceVersion").cloned();
                    if want.is_some() && want != live.pointer("/metadata/resourceVersion").cloned()
                    {
                        return status(409, "Conflict", "the object has been modified");
                    }
                    let object = stamp(&mut store, patch, Some(&live));
                    store.objects.insert(key, object.clone());
                    json_response(StatusCode::OK, &object)
                }
                (None, Method::PATCH) => {
                    let apply = content_type.contains("apply-patch");
                    if live.is_none() && !apply {
                        return not_found(def, &name);
                    }
                    let mut object = live.clone().unwrap_or_else(|| {
                        let mut meta = json!({ "name": name });
                        if def.namespaced {
                            meta["namespace"] = json!(namespace);
                        }
                        json!({ "apiVersion": api_version(def), "kind": def.kind, "metadata": meta })
                    });
                    let manager = q.get("fieldManager").cloned().unwrap_or_default();
                    if apply && let Some(live) = &live {
                        let want = patch.pointer("/metadata/resourceVersion");
                        if want.is_some() && want != live.pointer("/metadata/resourceVersion") {
                            return status(
                                409,
                                "Conflict",
                                &format!(
                                    "Operation cannot be fulfilled on {} \"{name}\": the object \
                                     has been modified; please apply your changes to the latest \
                                     version and try again",
                                    def.plural
                                ),
                            );
                        }
                        let owners = store.owners.get(&key);
                        let conflicts: Vec<(String, String)> = leaves(&patch)
                            .into_iter()
                            .filter_map(|(path, value)| {
                                let owner = owners?.get(&path)?;
                                (owner != &manager && at(live, &path) != Some(&value))
                                    .then(|| (owner.clone(), path))
                            })
                            .collect();
                        let force = q.get("force").is_some_and(|v| v == "true");
                        if !conflicts.is_empty() && !force {
                            return status(409, "Conflict", &conflict_message(&conflicts));
                        }
                    }
                    merge(&mut object, &patch, !apply);
                    let object = stamp(&mut store, object, live.as_ref());
                    if !dry_run {
                        if apply {
                            let owners = store.owners.entry(key.clone()).or_default();
                            for (path, _) in leaves(&patch) {
                                owners.insert(path, manager.clone());
                            }
                        }
                        store.objects.insert(key, object.clone());
                    }
                    let code = if live.is_none() {
                        StatusCode::CREATED
                    } else {
                        StatusCode::OK
                    };
                    json_response(code, &object)
                }
                (Some("scale"), method) => {
                    let Some(mut live) = live else {
                        return not_found(def, &name);
                    };
                    if method == Method::PATCH {
                        if let Some(n) = patch.pointer("/spec/replicas") {
                            live["spec"]["replicas"] = n.clone();
                        }
                        let object = stamp(&mut store, live.clone(), Some(&live));
                        live = object.clone();
                        store.objects.insert(key, object);
                    }
                    let replicas = live.pointer("/spec/replicas").cloned().unwrap_or(json!(1));
                    json_response(
                        StatusCode::OK,
                        &json!({
                            "apiVersion": "autoscaling/v1", "kind": "Scale",
                            "metadata": { "name": name, "namespace": namespace },
                            "spec": { "replicas": replicas },
                            "status": { "replicas": replicas },
                        }),
                    )
                }
                (Some("log"), Method::GET) => {
                    if live.is_none() {
                        return not_found(def, &name);
                    }
                    let logs = if q.get("previous").is_some_and(|v| v == "true") {
                        &store.previous_logs
                    } else {
                        &store.logs
                    };
                    let text = logs
                        .get(&(namespace.clone(), name.clone()))
                        .cloned()
                        .unwrap_or_default();
                    let text = match q.get("tailLines").and_then(|t| t.parse::<usize>().ok()) {
                        Some(n) => {
                            let lines: Vec<&str> = text.lines().collect();
                            let start = lines.len().saturating_sub(n);
                            let mut tail = lines[start..].join("\n");
                            if !tail.is_empty() {
                                tail.push('\n');
                            }
                            tail
                        }
                        None => text,
                    };
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/plain")
                        .body(Body::from(text))
                        .unwrap_or_default()
                }
                _ => status(405, "MethodNotAllowed", "not supported by the fake API"),
            }
        }
        _ => status(405, "MethodNotAllowed", "not supported by the fake API"),
    }
}
