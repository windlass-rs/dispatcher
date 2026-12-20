//! Port forwards: a local port on 127.0.0.1 forwarded to a pod's port
//! through kube's port-forward stream, one stream per connection.
//!
//! [`Forwards`] holds the running ones (a registry service). Each runs as a
//! task in the process that started it: in the daemon, where it keeps the
//! daemon busy ([`Forwards::busy`], the kernel's
//! [`BackgroundWork`](windlass_core::action::BackgroundWork)) until it is
//! stopped (`port.stop`), its pod goes away, or it has had no connection
//! for its idle timeout. Only loopback is ever bound.

use std::collections::{BTreeMap, VecDeque};
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use windlass_core::action::{ActionError, Caller, CancellationToken, ErrorCode};

use crate::ops::Conn;

/// The most forwards running at once.
pub const MAX_FORWARDS: usize = 20;
/// How long a forward with no connection lasts, by default.
pub const DEFAULT_IDLE: Duration = Duration::from_secs(30 * 60);
/// The longest idle timeout.
pub const MAX_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
/// How many stopped forwards `port.list` still shows.
const KEEP_STOPPED: usize = 20;
/// How often a forward checks that its pod still runs.
const CHECK_EVERY: Duration = Duration::from_secs(3);
/// How often a forward checks its idle time.
const TICK: Duration = Duration::from_millis(500);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

pub use capstan_api::ForwardInfo;

/// What to forward, worked out by `port.forward`.
#[derive(Debug, Clone)]
pub struct Plan {
    pub context: String,
    pub namespace: String,
    pub target: String,
    pub port: u16,
    pub pod: String,
    pub pod_port: u16,
    /// `http` or `https` when the port looks like one ([`scheme`]); `None`:
    /// some other protocol (Postgres, Redis...).
    pub scheme: Option<&'static str>,
    /// 0: any free port.
    pub local_port: u16,
    pub prod: bool,
    pub started_by: String,
    /// The agent (or other app) that started it; `None` for the user's own
    /// clients. Agents may stop only their own forwards without asking.
    pub owner: Option<Caller>,
    pub idle: Duration,
}

struct Running {
    info: Arc<Mutex<ForwardInfo>>,
    owner: Option<Caller>,
    stop: CancellationToken,
}

#[derive(Default)]
struct State {
    running: BTreeMap<String, Running>,
    stopped: VecDeque<ForwardInfo>,
}

/// The forwards of this process. A registry service.
#[derive(Default)]
pub struct Forwards {
    state: Mutex<State>,
}

impl std::fmt::Debug for Forwards {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forwards")
            .field("running", &self.lock().running.len())
            .finish_non_exhaustive()
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Forwards {
    fn lock(&self) -> MutexGuard<'_, State> {
        locked(&self.state)
    }

    /// The running forwards, oldest first, and the recently stopped ones,
    /// newest first.
    pub fn list(&self) -> (Vec<ForwardInfo>, Vec<ForwardInfo>) {
        let state = self.lock();
        let mut running: Vec<ForwardInfo> = state
            .running
            .values()
            .map(|r| locked(&r.info).clone())
            .collect();
        running.sort_by_key(|f| (f.started_ms, f.id.clone()));
        (running, state.stopped.iter().cloned().collect())
    }

    /// A running forward of the same target and port (and local port, if
    /// one is asked for).
    pub fn find(&self, plan: &Plan) -> Option<ForwardInfo> {
        self.list().0.into_iter().find(|f| {
            f.context == plan.context
                && f.namespace == plan.namespace
                && f.target == plan.target
                && f.port == plan.port
                && (plan.local_port == 0 || plan.local_port == f.local_port)
        })
    }

    /// The running forwards `port.stop` would stop (forward `id`, or every
    /// one with `all`), each with who started it (`None`: the user).
    pub fn owned(&self, id: Option<&str>, all: bool) -> Vec<(ForwardInfo, Option<Caller>)> {
        let state = self.lock();
        let mut out: Vec<(ForwardInfo, Option<Caller>)> = state
            .running
            .iter()
            .filter(|(key, _)| all || id == Some(key.as_str()))
            .map(|(_, r)| (locked(&r.info).clone(), r.owner.clone()))
            .collect();
        out.sort_by_key(|(f, _)| (f.started_ms, f.id.clone()));
        out
    }

    /// What keeps the daemon busy: one phrase per running forward.
    pub fn busy(&self) -> Vec<String> {
        self.list()
            .0
            .iter()
            .map(|f| format!("port forward {}", f.phrase()))
            .collect()
    }

    /// Stops forward `id`; `None` if no such forward runs.
    pub fn stop(&self, id: &str, why: &str) -> Option<ForwardInfo> {
        let mut state = self.lock();
        let running = state.running.remove(id)?;
        running.stop.cancel();
        let mut info = locked(&running.info).clone();
        info.stopped = Some(why.to_owned());
        info.stopped_ms = Some(now_ms());
        info.active = 0;
        remember(&mut state, info.clone());
        Some(info)
    }

    /// Stops every forward.
    pub fn stop_all(&self, why: &str) -> Vec<ForwardInfo> {
        let ids: Vec<String> = self.lock().running.keys().cloned().collect();
        ids.iter().filter_map(|id| self.stop(id, why)).collect()
    }

    /// A forward's task ended by itself.
    fn ended(&self, id: &str, why: String) {
        let mut state = self.lock();
        if let Some(running) = state.running.remove(id) {
            let mut info = locked(&running.info).clone();
            info.stopped = Some(why);
            info.stopped_ms = Some(now_ms());
            info.active = 0;
            remember(&mut state, info);
        }
    }

    /// Binds 127.0.0.1 and starts forwarding `plan` over `conn`, on the
    /// current tokio runtime.
    pub async fn start(
        self: &Arc<Self>,
        conn: Conn,
        plan: Plan,
    ) -> Result<ForwardInfo, ActionError> {
        if self.lock().running.len() >= MAX_FORWARDS {
            return Err(ActionError::conflict(format!(
                "{MAX_FORWARDS} forwards already run: stop one first (`port.stop`)"
            )));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, plan.local_port))
            .await
            .map_err(|e| {
                ActionError::conflict(format!(
                    "can't listen on 127.0.0.1:{}: {e}; pick another local_port (0: any free one)",
                    plan.local_port
                ))
            })?;
        let local = listener
            .local_addr()
            .map_err(|e| ActionError::internal(e.to_string()))?;
        let id = new_id();
        let started = now_ms();
        let info = ForwardInfo {
            id: id.clone(),
            context: plan.context.clone(),
            namespace: plan.namespace.clone(),
            target: plan.target.clone(),
            port: plan.port,
            pod: plan.pod.clone(),
            pod_port: plan.pod_port,
            local_port: local.port(),
            address: local.to_string(),
            url: format!("{}://{local}", plan.scheme.unwrap_or("tcp")),
            prod: plan.prod,
            started_by: plan.started_by.clone(),
            started_ms: started,
            idle_timeout_secs: plan.idle.as_secs(),
            connections: 0,
            active: 0,
            last_used_ms: started,
            last_error: None,
            stopped: None,
            stopped_ms: None,
        };
        let shared = Arc::new(Mutex::new(info.clone()));
        let stop = CancellationToken::new();
        self.lock().running.insert(
            id.clone(),
            Running {
                info: Arc::clone(&shared),
                owner: plan.owner.clone(),
                stop: stop.clone(),
            },
        );
        let forwards = Arc::clone(self);
        tokio::spawn(async move {
            let why = serve(listener, conn, &plan, &shared, &stop).await;
            if let Some(why) = why {
                tracing::info!(forward = %id, %why, "port forward stopped");
                forwards.ended(&id, why);
            }
        });
        Ok(info)
    }
}

/// The URL scheme of a forwarded port: `https` or `http` when its hints
/// (the Service port's name and appProtocol, the container port's name)
/// say so (`http`, `http-metrics`, `kubernetes.io/h2c`, `web`...), none
/// when they name another protocol (`postgres`, `tcp`, `grpc`...), else by
/// the well-known numbers in `ports` (443 and 8443 https; 80, 3000, 8080...
/// http). `None`: not plausibly HTTP.
pub fn scheme(hints: &[&str], ports: &[u16]) -> Option<&'static str> {
    const HTTPS: &[&str] = &["https", "wss"];
    const HTTP: &[&str] = &["http", "http2", "h2c", "ws", "web", "ui", "metrics"];
    const OTHER: &[&str] = &[
        "tcp",
        "udp",
        "sctp",
        "grpc",
        "postgres",
        "postgresql",
        "pg",
        "mysql",
        "mariadb",
        "redis",
        "mongo",
        "mongodb",
        "amqp",
        "kafka",
        "nats",
        "memcached",
        "ldap",
        "smtp",
        "dns",
        "ssh",
        "zookeeper",
        "cql",
        "tls",
    ];
    let mut other = false;
    for hint in hints {
        let hint = hint.to_ascii_lowercase();
        let hint = hint.strip_prefix("kubernetes.io/").unwrap_or(&hint);
        let words: Vec<&str> = hint.split(['-', '_', '.', '/']).collect();
        if words.iter().any(|w| HTTPS.contains(w)) {
            return Some("https");
        }
        if words.iter().any(|w| HTTP.contains(w)) {
            return Some("http");
        }
        other |= words.iter().any(|w| OTHER.contains(w));
    }
    if other {
        return None;
    }
    ports.iter().find_map(|p| match p {
        443 | 8443 => Some("https"),
        80 | 81 | 3000 | 3001 | 4000 | 4200 | 5000 | 5173 | 8000 | 8008 | 8080 | 8081 | 8088
        | 8888 | 9090 => Some("http"),
        _ => None,
    })
}

fn remember(state: &mut State, info: ForwardInfo) {
    state.stopped.push_front(info);
    state.stopped.truncate(KEEP_STOPPED);
}

/// 8 hex digits, random.
fn new_id() -> String {
    let id = windlass_core::action::time_ordered_id();
    id[id.len() - 8..].to_owned()
}

/// Accepts connections until stopped (`None`: `stop` was cancelled) or
/// until it ends by itself (`Some(why)`).
async fn serve(
    listener: TcpListener,
    conn: Conn,
    plan: &Plan,
    info: &Arc<Mutex<ForwardInfo>>,
    stop: &CancellationToken,
) -> Option<String> {
    let mut connections = JoinSet::new();
    let mut last_check = tokio::time::Instant::now();
    let why = loop {
        tokio::select! {
            () = stop.cancelled() => break None,
            accepted = listener.accept() => match accepted {
                Ok((socket, _)) => {
                    {
                        let mut i = locked(info);
                        i.connections += 1;
                        i.active += 1;
                    }
                    connections.spawn(connect(conn.clone(), plan.clone(), socket, Arc::clone(info)));
                }
                Err(e) => break Some(format!("the listener failed: {e}")),
            },
            () = tokio::time::sleep(TICK) => {
                while connections.try_join_next().is_some() {}
                let (active, last_used) = {
                    let i = locked(info);
                    (i.active, i.last_used_ms)
                };
                let idle_ms = u64::try_from(plan.idle.as_millis()).unwrap_or(u64::MAX);
                if active == 0 && now_ms().saturating_sub(last_used) >= idle_ms {
                    break Some(format!("no connection for {}", words(plan.idle)));
                }
                if last_check.elapsed() >= CHECK_EVERY {
                    last_check = tokio::time::Instant::now();
                    match crate::pods::get_pod(&conn, &plan.namespace, &plan.pod).await {
                        Ok(pod) if !crate::pods::is_running(&pod) => {
                            break Some(format!("pod {} stopped running", plan.pod));
                        }
                        Err(e) if e.code == ErrorCode::NotFound => {
                            break Some(format!("pod {} is gone", plan.pod));
                        }
                        // A cluster that doesn't answer for a moment
                        // doesn't stop the forward.
                        _ => {}
                    }
                }
            }
        }
    };
    connections.abort_all();
    why
}

/// `30 min`, `2 h`, `45 s`.
pub fn words(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 && s.is_multiple_of(3600) {
        format!("{} h", s / 3600)
    } else if s >= 60 && s.is_multiple_of(60) {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

/// One local connection, through its own port-forward stream.
async fn connect(conn: Conn, plan: Plan, mut socket: TcpStream, info: Arc<Mutex<ForwardInfo>>) {
    let result: Result<(), String> = async {
        let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
            kube::Api::namespaced(conn.client.clone(), &plan.namespace);
        let mut forwarder = pods
            .portforward(&plan.pod, &[plan.pod_port])
            .await
            .map_err(|e| crate::ops::kube_error(e).message)?;
        let mut upstream = forwarder
            .take_stream(plan.pod_port)
            .ok_or("the port-forward stream has no such port")?;
        let errors = forwarder.take_error(plan.pod_port);
        let copied = tokio::io::copy_bidirectional(&mut socket, &mut upstream).await;
        drop(upstream);
        let pod_error = match errors {
            Some(e) => futures::FutureExt::now_or_never(e).flatten(),
            None => None,
        };
        forwarder.abort();
        if let Some(e) = pod_error {
            return Err(e);
        }
        copied.map(|_| ()).map_err(|e| e.to_string())
    }
    .await;
    let mut i = locked(&info);
    i.active = i.active.saturating_sub(1);
    i.last_used_ms = now_ms();
    if let Err(e) = result {
        tracing::debug!(error = %e, "a forwarded connection failed");
        i.last_error = Some(crate::text::one_line(&e, 300));
    }
}

#[cfg(test)]
mod tests {
    use super::scheme;

    #[test]
    fn only_ports_that_look_like_http_get_a_url_scheme() {
        assert_eq!(scheme(&["http"], &[8080]), Some("http"));
        assert_eq!(scheme(&["http-metrics"], &[9102]), Some("http"));
        assert_eq!(scheme(&["kubernetes.io/h2c"], &[50051]), Some("http"));
        assert_eq!(scheme(&["https"], &[8443]), Some("https"));
        assert_eq!(scheme(&[], &[443]), Some("https"));
        assert_eq!(scheme(&[], &[80, 8080]), Some("http"));
        assert_eq!(scheme(&[], &[3000]), Some("http"));
        // Postgres, Redis, unnamed unknown ports: not a URL.
        assert_eq!(scheme(&["postgres"], &[5432]), None);
        assert_eq!(scheme(&[], &[5432]), None);
        assert_eq!(scheme(&[], &[6379]), None);
        // The name wins over a well-known number.
        assert_eq!(scheme(&["tcp-postgres"], &[8080]), None);
        assert_eq!(scheme(&["grpc"], &[80]), None);
    }
}
