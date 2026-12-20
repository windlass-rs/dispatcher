//! The fake API's streaming subresources, over WebSockets as kube speaks
//! them: `pods/<name>/exec` (the `v5.channel.k8s.io` protocol, `v4` when
//! that's all the client offers) and `pods/<name>/portforward` (`v4`).
//!
//! Exec runs a few commands, enough for tests: `echo ARGS`, `cat` (stdin
//! back), `env` (the container's env, Secret references resolved from the
//! fake's Secrets), `hostname`, `seq N`, `sleep SECONDS`, `exit N` and
//! `fail MESSAGE` (to stderr, exit 1); anything else fails like a missing
//! executable. A port forward answers one HTTP request per connection
//! (`hello from <pod>:<port>`) and echoes anything else; a pod that
//! declares container ports refuses the others.

use std::time::Duration;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::response::Response;
use base64::Engine as _;
use futures::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::Role;

use super::{Key, Shared, Target, decode, lock, not_found, parse_path, status};

const V4: &str = "v4.channel.k8s.io";
const V5: &str = "v5.channel.k8s.io";

/// What an upgraded connection does.
enum Session {
    Exec {
        command: Vec<String>,
        stdin: bool,
        env: Vec<(String, String)>,
        pod: String,
    },
    Forward {
        pod: String,
        ports: Vec<u16>,
        /// The container ports the pod declares (empty: any port answers).
        declared: Vec<u16>,
        /// A real server for each port, if one serves it
        /// ([`FakeApi::route`](super::FakeApi::route)).
        routes: Vec<Option<std::net::SocketAddr>>,
    },
}

/// Every `key=value` of the query, repeated keys included, decoded.
fn pairs(uri: &axum::http::Uri) -> Vec<(String, String)> {
    uri.query()
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.to_owned(), decode(v)))
        .collect()
}

/// Answers a WebSocket upgrade of `exec` or `portforward`: the 101, then
/// the session on the upgraded connection.
pub(super) fn upgrade(state: &Shared, req: &mut Request) -> Response {
    let uri = req.uri().clone();
    let mut store = lock(state);
    store.requests.push(format!(
        "{} {}{}",
        req.method(),
        uri.path(),
        uri.query()
            .map(|q| format!("?{}", decode(q)))
            .unwrap_or_default()
    ));
    let Some(Target::Object {
        def,
        namespace,
        name,
        sub: Some(sub),
    }) = parse_path(uri.path())
    else {
        return status(404, "NotFound", "not a streaming subresource");
    };
    if def.kind != "Pod" {
        return status(404, "NotFound", "only pods stream");
    }
    let key = Key {
        plural: def.plural.into(),
        namespace: namespace.clone(),
        name: name.clone(),
    };
    let Some(pod) = store.objects.get(&key).cloned() else {
        return not_found(def, &name);
    };
    let query = pairs(&uri);
    let offered: Vec<String> = req
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .split(',')
        .map(|p| p.trim().to_owned())
        .collect();
    let containers: Vec<Value> = pod
        .pointer("/spec/containers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let (session, protocol) = match sub.as_str() {
        "exec" => {
            let command: Vec<String> = query
                .iter()
                .filter(|(k, _)| k == "command")
                .map(|(_, v)| v.clone())
                .collect();
            let wanted = query
                .iter()
                .find(|(k, _)| k == "container")
                .map(|(_, v)| v.clone());
            let container = match &wanted {
                Some(c) => containers
                    .iter()
                    .find(|x| x.get("name").and_then(Value::as_str) == Some(c)),
                None => containers.first(),
            };
            let Some(container) = container else {
                return status(
                    400,
                    "BadRequest",
                    &format!(
                        "container {} is not valid for pod {name}",
                        wanted.unwrap_or_default()
                    ),
                );
            };
            let env = container_env(&store, &namespace, container);
            let stdin = query.iter().any(|(k, v)| k == "stdin" && v == "true");
            let protocol = if offered.iter().any(|p| p == V5) {
                V5
            } else {
                V4
            };
            (
                Session::Exec {
                    command,
                    stdin,
                    env,
                    pod: name,
                },
                protocol,
            )
        }
        "portforward" => {
            let ports: Vec<u16> = query
                .iter()
                .filter(|(k, _)| k == "ports")
                .flat_map(|(_, v)| v.split(',').map(str::to_owned).collect::<Vec<_>>())
                .filter_map(|p| p.trim().parse::<u16>().ok())
                .collect();
            let declared = containers
                .iter()
                .filter_map(|c| c.get("ports").and_then(Value::as_array))
                .flatten()
                .filter_map(|p| p.get("containerPort").and_then(Value::as_u64))
                .filter_map(|p| u16::try_from(p).ok())
                .collect();
            let routes = ports
                .iter()
                .map(|p| store.routes.get(&(name.clone(), *p)).copied())
                .collect();
            (
                Session::Forward {
                    pod: name,
                    ports,
                    declared,
                    routes,
                },
                V4,
            )
        }
        _ => return status(405, "MethodNotAllowed", "not supported by the fake API"),
    };
    drop(store);
    let Some(key) = req
        .headers()
        .get(header::SEC_WEBSOCKET_KEY)
        .map(|k| k.as_bytes().to_vec())
    else {
        return status(400, "BadRequest", "no Sec-WebSocket-Key");
    };
    let on_upgrade = hyper::upgrade::on(req);
    tokio::spawn(async move {
        let Ok(upgraded) = on_upgrade.await else {
            return;
        };
        let ws = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
        match session {
            Session::Exec {
                command,
                stdin,
                env,
                pod,
            } => exec(ws, &command, stdin, &env, &pod).await,
            Session::Forward {
                pod,
                ports,
                declared,
                routes,
            } => match routes.as_slice() {
                [Some(to)] => relay(ws, ports[0], *to).await,
                _ => forward(ws, &pod, &ports, &declared).await,
            },
        }
    });
    Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::UPGRADE, "websocket")
        .header(header::CONNECTION, "Upgrade")
        .header(header::SEC_WEBSOCKET_ACCEPT, derive_accept_key(&key))
        .header(header::SEC_WEBSOCKET_PROTOCOL, protocol)
        .body(Body::empty())
        .unwrap_or_default()
}

/// A container's environment: literal values, and Secret references
/// resolved from the fake's Secrets.
fn container_env(
    store: &super::Store,
    namespace: &str,
    container: &Value,
) -> Vec<(String, String)> {
    let secret = |name: &str| -> Vec<(String, String)> {
        let key = Key {
            plural: "secrets".into(),
            namespace: namespace.into(),
            name: name.into(),
        };
        store
            .objects
            .get(&key)
            .and_then(|s| s.get("data"))
            .and_then(Value::as_object)
            .map(|data| {
                data.iter()
                    .map(|(k, v)| {
                        let bytes = base64::engine::general_purpose::STANDARD
                            .decode(v.as_str().unwrap_or_default())
                            .unwrap_or_default();
                        (k.clone(), String::from_utf8_lossy(&bytes).into_owned())
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut env = Vec::new();
    for from in container
        .get("envFrom")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(name) = from.pointer("/secretRef/name").and_then(Value::as_str) {
            env.extend(secret(name));
        }
    }
    for var in container
        .get("env")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(name) = var.get("name").and_then(Value::as_str) else {
            continue;
        };
        if let Some(value) = var.get("value").and_then(Value::as_str) {
            env.push((name.to_owned(), value.to_owned()));
        } else if let Some(r) = var.pointer("/valueFrom/secretKeyRef") {
            let (Some(s), Some(k)) = (
                r.get("name").and_then(Value::as_str),
                r.get("key").and_then(Value::as_str),
            ) else {
                continue;
            };
            if let Some((_, v)) = secret(s).into_iter().find(|(key, _)| key == k) {
                env.push((name.to_owned(), v));
            }
        }
    }
    env.sort();
    env
}

type Ws = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

fn frame(channel: u8, data: &[u8]) -> Message {
    let mut bytes = Vec::with_capacity(data.len() + 1);
    bytes.push(channel);
    bytes.extend_from_slice(data);
    Message::binary(bytes)
}

/// What a command printed, and how it ended: `Ok(code)`, or `Err` with
/// the runtime's message (it never started).
struct Ran {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    end: Result<i32, String>,
}

async fn run(command: &[String], stdin: &[u8], env: &[(String, String)], pod: &str) -> Ran {
    let mut ran = Ran {
        stdout: Vec::new(),
        stderr: Vec::new(),
        end: Ok(0),
    };
    let args = command.get(1..).unwrap_or_default();
    match command.first().map(String::as_str) {
        Some("echo") => ran.stdout = format!("{}\n", args.join(" ")).into_bytes(),
        Some("cat") => ran.stdout = stdin.to_vec(),
        Some("hostname") => ran.stdout = format!("{pod}\n").into_bytes(),
        Some("env") => {
            let mut text = format!("HOSTNAME={pod}\n");
            for (k, v) in env {
                text.push_str(&format!("{k}={v}\n"));
            }
            ran.stdout = text.into_bytes();
        }
        Some("seq") => {
            let n: u64 = args.first().and_then(|a| a.parse().ok()).unwrap_or(0);
            let mut text = String::new();
            for i in 1..=n {
                text.push_str(&format!("{i}\n"));
            }
            ran.stdout = text.into_bytes();
        }
        Some("sleep") => {
            let secs: f64 = args.first().and_then(|a| a.parse().ok()).unwrap_or(0.0);
            tokio::time::sleep(Duration::from_secs_f64(secs.clamp(0.0, 600.0))).await;
        }
        Some("exit") => ran.end = Ok(args.first().and_then(|a| a.parse().ok()).unwrap_or(0)),
        Some("fail") => {
            ran.stderr = format!("{}\n", args.join(" ")).into_bytes();
            ran.end = Ok(1);
        }
        other => {
            ran.end = Err(format!(
                "OCI runtime exec failed: exec failed: unable to start container process: \
                 exec: \"{}\": executable file not found in $PATH: unknown",
                other.unwrap_or_default()
            ));
        }
    }
    ran
}

/// One exec: stdin (if asked for) until the client closes it, the
/// command's output, its status, then close.
async fn exec(ws: Ws, command: &[String], stdin: bool, env: &[(String, String)], pod: &str) {
    let (mut tx, mut rx) = ws.split();
    let mut input = Vec::new();
    if stdin && command.first().map(String::as_str) == Some("cat") {
        while let Some(Ok(message)) = rx.next().await {
            match message {
                Message::Binary(bytes) if bytes.first() == Some(&0) => {
                    input.extend_from_slice(&bytes[1..]);
                }
                // v5: the client closed stdin.
                Message::Binary(bytes) if bytes.as_ref() == [255, 0] => break,
                Message::Close(_) => break,
                _ => {}
            }
        }
    }
    let ran = run(command, &input, env, pod).await;
    for (channel, data) in [(1, &ran.stdout), (2, &ran.stderr)] {
        for chunk in data.chunks(16 * 1024) {
            if tx.send(frame(channel, chunk)).await.is_err() {
                return;
            }
        }
    }
    let status = match ran.end {
        Ok(0) => json!({ "metadata": {}, "status": "Success" }),
        Ok(code) => json!({
            "metadata": {}, "status": "Failure",
            "message": format!("command terminated with non-zero exit code: error executing command {command:?}, exit code {code}"),
            "reason": "NonZeroExitCode",
            "details": { "causes": [{ "reason": "ExitCode", "message": code.to_string() }] },
        }),
        Err(message) => json!({
            "metadata": {}, "status": "Failure", "message": message,
            "reason": "InternalError", "code": 500,
            "details": { "causes": [{ "message": message }] },
        }),
    };
    let _ = tx.send(frame(3, status.to_string().as_bytes())).await;
    let _ = tx.send(Message::Close(None)).await;
}

/// One port-forward connection to a real server at `to`: the port's two
/// channels announced, then the data channel relayed both ways until
/// either side closes.
async fn relay(ws: Ws, port: u16, to: std::net::SocketAddr) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut tx, mut rx) = ws.split();
    for channel in [0u8, 1] {
        if tx.send(frame(channel, &port.to_le_bytes())).await.is_err() {
            return;
        }
    }
    let Ok(stream) = tokio::net::TcpStream::connect(to).await else {
        let message = format!("error forwarding port {port}: failed to connect to {to}");
        let _ = tx.send(frame(1, message.as_bytes())).await;
        let _ = tx.send(Message::Close(None)).await;
        return;
    };
    let (mut read, mut write) = stream.into_split();
    let upstream = async {
        while let Some(Ok(message)) = rx.next().await {
            match message {
                Message::Binary(bytes) if bytes.len() > 1 && bytes[0] == 0 => {
                    if write.write_all(&bytes[1..]).await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = write.shutdown().await;
    };
    let downstream = async {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            match read.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(frame(0, &buf[..n])).await.is_err() {
                        break;
                    }
                }
            }
        }
        let _ = tx.send(Message::Close(None)).await;
    };
    // The server's answer ends the connection (or the client closes it).
    tokio::select! {
        () = downstream => {}
        () = async { upstream.await; std::future::pending::<()>().await } => {}
    }
}

/// One port-forward connection: each port's two channels announced, then
/// an HTTP answer or an echo.
async fn forward(ws: Ws, pod: &str, ports: &[u16], declared: &[u16]) {
    let (mut tx, mut rx) = ws.split();
    for (i, port) in ports.iter().enumerate() {
        let Ok(data) = u8::try_from(2 * i) else {
            return;
        };
        for channel in [data, data + 1] {
            if tx.send(frame(channel, &port.to_le_bytes())).await.is_err() {
                return;
            }
        }
    }
    let mut buffers: Vec<Vec<u8>> = vec![Vec::new(); ports.len()];
    while let Some(Ok(message)) = rx.next().await {
        let bytes = match message {
            Message::Binary(bytes) if bytes.len() > 1 => bytes,
            Message::Close(_) => break,
            _ => continue,
        };
        let channel = bytes[0];
        let i = usize::from(channel / 2);
        let (Some(port), Some(buffer)) = (ports.get(i), buffers.get_mut(i)) else {
            break;
        };
        if channel % 2 == 1 {
            continue;
        }
        if !declared.is_empty() && !declared.contains(port) {
            let message = format!(
                "error forwarding port {port} to pod {pod}: failed to connect to localhost:{port}: \
                 connection refused"
            );
            let _ = tx.send(frame(channel + 1, message.as_bytes())).await;
            break;
        }
        buffer.extend_from_slice(&bytes[1..]);
        let http = ["GET ", "POST ", "PUT ", "HEAD ", "DELETE "]
            .iter()
            .any(|m| buffer.starts_with(m.as_bytes()) || m.as_bytes().starts_with(buffer));
        if !http {
            // An echo server.
            if tx.send(frame(channel, buffer)).await.is_err() {
                return;
            }
            buffer.clear();
            continue;
        }
        let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&buffer[..end]).into_owned();
        let line = head.lines().next().unwrap_or_default().to_owned();
        let body = format!("hello from {pod}:{port}\n{line}\n");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = tx.send(frame(channel, response.as_bytes())).await;
        break;
    }
    let _ = tx.send(Message::Close(None)).await;
}
