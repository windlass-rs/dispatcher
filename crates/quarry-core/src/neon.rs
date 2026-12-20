//! Neon branches, through the Neon API (`https://console.neon.tech/api/v2`)
//! over reqwest and rustls. No Neon SDK: the five calls Quarry makes are
//! here.
//!
//! A Neon database is Postgres, so its connections use the Postgres driver;
//! a `[neon]` block in the connection file names the project
//! ([`NeonConfig`]), and the API key is in the secret store
//! ([`Workspace::neon_api_key`]). It never appears in files, outputs, logs
//! or `Debug` output: [`NeonApi`] takes it as a [`Secret`] per call, and
//! error messages are built from the API's `message` field only.
//!
//! [`NeonState`] is what this process has seen of Neon: the branches each
//! caller created (so an agent may delete the branches it made in this
//! session), and each project's default branch (so the policy can refuse
//! to touch it before asking anyone).
//!
//! [`NeonConfig`]: crate::workspace::NeonConfig
//! [`Workspace::neon_api_key`]: crate::workspace::Workspace::neon_api_key

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use windlass_core::action::Caller;
use windlass_core::secrets::Secret;

/// The Neon API's base URL.
pub const DEFAULT_API_URL: &str = "https://console.neon.tech/api/v2";

/// Overrides [`DEFAULT_API_URL`] in debug builds only (tests' fake API).
/// A release build ignores it: whoever sets a process's environment (an
/// agent running `quarry branch list`, say) would otherwise send the stored
/// API key to a server of its choosing. Never read from a workspace file
/// either, which an agent could edit. A user who needs another URL (a
/// proxy) sets it in their settings file ([`settings_path`]).
pub const API_URL_VAR: &str = "QUARRY_NEON_API_URL";

/// The user's Quarry settings: `<user config dir>/quarry/config.toml`,
/// outside every workspace and never from an environment variable that
/// names the file. Quarry reads `[neon] api_url` from it.
pub fn settings_path() -> Option<std::path::PathBuf> {
    dirs::config_dir().map(|d| d.join("quarry").join("config.toml"))
}

/// The settings file's shape (other keys are ignored).
#[derive(Debug, Default, Deserialize)]
struct Settings {
    #[serde(default)]
    neon: NeonSettings,
}

#[derive(Debug, Default, Deserialize)]
struct NeonSettings {
    api_url: Option<String>,
}

/// The Neon API's base URL: in debug builds (`honour_env`), `env` (the
/// value of [`API_URL_VAR`]) first; then `[neon] api_url` from the user's
/// settings file `settings`; else [`DEFAULT_API_URL`]. A settings file that
/// doesn't parse is ignored.
pub fn api_url(
    honour_env: bool,
    env: Option<String>,
    settings: Option<&std::path::Path>,
) -> String {
    let set = |url: Option<String>| url.filter(|u| !u.trim().is_empty());
    if honour_env && let Some(url) = set(env) {
        return url;
    }
    let configured = settings
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| toml::from_str::<Settings>(&text).ok())
        .and_then(|s| set(s.neon.api_url));
    configured.unwrap_or_else(|| DEFAULT_API_URL.to_owned())
}

/// How long one API call may take.
const API_TIMEOUT: Duration = Duration::from_secs(30);

/// The prefix of Neon's branch ids. Quarry reads a branch named with it as
/// an id, so it refuses to create branches whose names start with it.
pub const BRANCH_ID_PREFIX: &str = "br-";

/// Whether `s` names a branch by id (`br-...`) rather than by name.
pub fn is_branch_id(s: &str) -> bool {
    s.starts_with(BRANCH_ID_PREFIX)
}

/// Errors from the Neon API.
#[derive(Debug, thiserror::Error)]
pub enum NeonError {
    /// The API answered with an error status.
    #[error("the Neon API refused the call ({status}): {message}")]
    Api { status: u16, message: String },
    /// The call never got an answer.
    #[error("cannot reach the Neon API: {0}")]
    Transport(String),
    /// The answer wasn't what Quarry expected.
    #[error("unexpected answer from the Neon API: {0}")]
    Decode(String),
    /// No branch has that id or name.
    #[error("no branch {0:?} in this Neon project")]
    NoBranch(String),
}

/// A Neon branch, as Quarry reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Branch {
    pub id: String,
    pub name: String,
    /// The branch it was created from; absent for the root branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// The project's default branch (Neon's "primary"). Agents can never
    /// delete or reset it.
    #[serde(default)]
    pub default: bool,
    /// Neon's protected branches. Agents can never delete or reset them.
    #[serde(default)]
    pub protected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    /// `init`, `ready`, ...
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_state: Option<String>,
}

impl Branch {
    fn from_api(v: &Value) -> Result<Self, NeonError> {
        let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
        let flag = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
        Ok(Self {
            id: text("id").ok_or_else(|| NeonError::Decode("a branch without an id".into()))?,
            name: text("name").unwrap_or_default(),
            parent_id: text("parent_id"),
            // `primary` is the older name of `default`.
            default: flag("default") || flag("primary"),
            protected: flag("protected"),
            created_at: text("created_at"),
            current_state: text("current_state"),
        })
    }

    /// Whether `given` (an id or a name, [`is_branch_id`]) names this
    /// branch.
    pub fn is(&self, given: &str) -> bool {
        if is_branch_id(given) {
            self.id == given
        } else {
            self.name == given
        }
    }
}

/// Where `branch.create` branches from in the parent's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointInTime {
    /// A timestamp (RFC 3339, `2026-12-01T10:00:00Z`).
    Timestamp(String),
    /// A Postgres LSN (`0/1F2A3B8`).
    Lsn(String),
}

impl PointInTime {
    /// Reads `at`: an LSN (`hex/hex`) or an RFC 3339 timestamp.
    pub fn parse(at: &str) -> Result<Self, String> {
        let at = at.trim();
        let hex =
            |s: &str| !s.is_empty() && s.len() <= 8 && s.chars().all(|c| c.is_ascii_hexdigit());
        if let Some((hi, lo)) = at.split_once('/')
            && hex(hi)
            && hex(lo)
        {
            return Ok(Self::Lsn(at.to_owned()));
        }
        let b = at.as_bytes();
        let date = b.len() >= 20
            && b[..4].iter().all(u8::is_ascii_digit)
            && b[4] == b'-'
            && b[7] == b'-'
            && (b[10] == b'T' || b[10] == b't');
        let zone = at.ends_with(['Z', 'z']) || at.get(19..).is_some_and(|t| t.contains(['+', '-']));
        if date && zone {
            return Ok(Self::Timestamp(at.to_owned()));
        }
        Err(format!(
            "`at` must be an RFC 3339 timestamp with a time zone (2026-12-01T10:00:00Z) or an \
             LSN (0/1F2A3B8), not {at:?}"
        ))
    }
}

/// The Neon API client: the base URL and one HTTP client, shared by every
/// call. The key is passed per call.
#[derive(Clone)]
pub struct NeonApi {
    base_url: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for NeonApi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NeonApi")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl Default for NeonApi {
    fn default() -> Self {
        Self::new(DEFAULT_API_URL)
    }
}

impl NeonApi {
    /// A client of the API at `base_url` (`https://console.neon.tech/api/v2`).
    pub fn new(base_url: impl Into<String>) -> Self {
        let base_url = base_url.into().trim_end_matches('/').to_owned();
        let http = reqwest::Client::builder()
            .timeout(API_TIMEOUT)
            .user_agent(concat!("quarry/", env!("CARGO_PKG_VERSION")))
            // The key must never follow a redirect to another host.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default();
        Self { base_url, http }
    }

    /// The API the user set up ([`api_url`]): [`API_URL_VAR`] in debug
    /// builds only, else `[neon] api_url` in the settings file
    /// ([`settings_path`]), else [`DEFAULT_API_URL`].
    pub fn configured() -> Self {
        Self::new(api_url(
            cfg!(debug_assertions),
            std::env::var(API_URL_VAR).ok(),
            settings_path().as_deref(),
        ))
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    async fn call(
        &self,
        key: &Secret,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, NeonError> {
        let url = format!("{}{path}", self.base_url);
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(key.expose())
            .header(reqwest::header::ACCEPT, "application/json");
        if let Some(body) = body {
            request = request
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        // reqwest's errors name the URL, never the headers.
        let response = request
            .send()
            .await
            .map_err(|e| NeonError::Transport(e.without_url().to_string()))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| NeonError::Transport(e.without_url().to_string()))?;
        let value: Value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        if !status.is_success() {
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .map(|m| windlass_core::text::sanitize(m, 300))
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("error").to_owned());
            return Err(NeonError::Api {
                status: status.as_u16(),
                message,
            });
        }
        Ok(value)
    }

    /// Every branch of `project`.
    pub async fn branches(&self, key: &Secret, project: &str) -> Result<Vec<Branch>, NeonError> {
        let v = self
            .call(
                key,
                reqwest::Method::GET,
                &format!("/projects/{}/branches", segment(project)),
                None,
            )
            .await?;
        v.get("branches")
            .and_then(Value::as_array)
            .ok_or_else(|| NeonError::Decode("no `branches` list".into()))?
            .iter()
            .map(Branch::from_api)
            .collect()
    }

    /// Creates `name` from `parent` (at `at`, else its latest state), with
    /// a read-write compute endpoint; returns it and the endpoint's host.
    /// The answer's connection URIs (which hold passwords) are dropped
    /// unread.
    pub async fn create_branch(
        &self,
        key: &Secret,
        project: &str,
        name: &str,
        parent: &str,
        at: Option<&PointInTime>,
    ) -> Result<(Branch, Option<String>), NeonError> {
        let mut branch = json!({ "name": name, "parent_id": parent });
        match at {
            Some(PointInTime::Timestamp(t)) => branch["parent_timestamp"] = json!(t),
            Some(PointInTime::Lsn(l)) => branch["parent_lsn"] = json!(l),
            None => {}
        }
        let body = json!({ "branch": branch, "endpoints": [{ "type": "read_write" }] });
        let v = self
            .call(
                key,
                reqwest::Method::POST,
                &format!("/projects/{}/branches", segment(project)),
                Some(body),
            )
            .await?;
        let branch = Branch::from_api(
            v.get("branch")
                .ok_or_else(|| NeonError::Decode("no `branch` in the answer".into()))?,
        )?;
        Ok((branch, first_host(&v)))
    }

    /// Deletes the branch `id`.
    pub async fn delete_branch(
        &self,
        key: &Secret,
        project: &str,
        id: &str,
    ) -> Result<(), NeonError> {
        self.call(
            key,
            reqwest::Method::DELETE,
            &format!("/projects/{}/branches/{}", segment(project), segment(id)),
            None,
        )
        .await
        .map(|_| ())
    }

    /// Resets the branch `id` to the latest state of `parent` (Neon's
    /// restore from the parent): its changes are lost.
    pub async fn reset_branch(
        &self,
        key: &Secret,
        project: &str,
        id: &str,
        parent: &str,
    ) -> Result<(), NeonError> {
        self.call(
            key,
            reqwest::Method::POST,
            &format!(
                "/projects/{}/branches/{}/restore",
                segment(project),
                segment(id)
            ),
            Some(json!({ "source_branch_id": parent })),
        )
        .await
        .map(|_| ())
    }

    /// The host of the branch's read-write endpoint (else its first one).
    pub async fn branch_host(
        &self,
        key: &Secret,
        project: &str,
        id: &str,
    ) -> Result<Option<String>, NeonError> {
        let v = self
            .call(
                key,
                reqwest::Method::GET,
                &format!(
                    "/projects/{}/branches/{}/endpoints",
                    segment(project),
                    segment(id)
                ),
                None,
            )
            .await?;
        Ok(first_host(&v))
    }
}

/// The host of the read-write endpoint in `v["endpoints"]`, else the first.
fn first_host(v: &Value) -> Option<String> {
    let endpoints = v.get("endpoints")?.as_array()?;
    let host = |e: &Value| e.get("host").and_then(Value::as_str).map(str::to_owned);
    endpoints
        .iter()
        .find(|e| e.get("type").and_then(Value::as_str) == Some("read_write"))
        .and_then(host)
        .or_else(|| endpoints.iter().find_map(host))
}

/// `s` as one URL path segment.
fn segment(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '~') {
                c.to_string()
            } else {
                let mut buf = [0u8; 4];
                c.encode_utf8(&mut buf)
                    .bytes()
                    .map(|b| format!("%{b:02X}"))
                    .collect()
            }
        })
        .collect()
}

/// A branch a caller created in this process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Created {
    caller: Caller,
    project: String,
    id: String,
    name: String,
}

/// What this process has seen of Neon, for the policy: who created which
/// branch, and each project's default branch. A session is the life of the
/// process: the daemon's, or one `quarry` command run in-process (where
/// only `agent/*` names let an agent delete without asking).
#[derive(Debug, Default)]
pub struct NeonState {
    created: Mutex<Vec<Created>>,
    defaults: Mutex<HashMap<String, (String, String)>>,
}

impl NeonState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that `caller` created `branch` in `project`.
    pub fn record_created(&self, caller: &Caller, project: &str, branch: &Branch) {
        let mut created = self.created.lock().unwrap_or_else(|e| e.into_inner());
        created.push(Created {
            caller: caller.clone(),
            project: project.to_owned(),
            id: branch.id.clone(),
            name: branch.name.clone(),
        });
    }

    /// Forgets a deleted branch.
    pub fn forget(&self, project: &str, id: &str) {
        let mut created = self.created.lock().unwrap_or_else(|e| e.into_inner());
        created.retain(|c| !(c.project == project && c.id == id));
    }

    /// The id and name of the branch `given` (an id or a name) names, if
    /// `caller` created it in this session.
    pub fn created_by(
        &self,
        caller: &Caller,
        project: &str,
        given: &str,
    ) -> Option<(String, String)> {
        let created = self.created.lock().unwrap_or_else(|e| e.into_inner());
        created
            .iter()
            .rev()
            .find(|c| {
                &c.caller == caller
                    && c.project == project
                    && if is_branch_id(given) {
                        c.id == given
                    } else {
                        c.name == given
                    }
            })
            .map(|c| (c.id.clone(), c.name.clone()))
    }

    /// Remembers `project`'s default branch from a list of its branches.
    pub fn saw_branches(&self, project: &str, branches: &[Branch]) {
        if let Some(b) = branches.iter().find(|b| b.default) {
            let mut defaults = self.defaults.lock().unwrap_or_else(|e| e.into_inner());
            defaults.insert(project.to_owned(), (b.id.clone(), b.name.clone()));
        }
    }

    /// Whether `given` names `project`'s default branch, as far as this
    /// process has seen. `false` when unknown: the actions check again
    /// with the API before deleting or resetting anything.
    pub fn is_default(&self, project: &str, given: &str) -> bool {
        let defaults = self.defaults.lock().unwrap_or_else(|e| e.into_inner());
        defaults.get(project).is_some_and(|(id, name)| {
            if is_branch_id(given) {
                id == given
            } else {
                name == given
            }
        })
    }

    /// The name of the branch `given` names, if this process knows it.
    pub fn name_of(&self, project: &str, given: &str) -> Option<String> {
        if !is_branch_id(given) {
            return Some(given.to_owned());
        }
        let defaults = self.defaults.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((id, name)) = defaults.get(project)
            && id == given
        {
            return Some(name.clone());
        }
        drop(defaults);
        let created = self.created.lock().unwrap_or_else(|e| e.into_inner());
        created
            .iter()
            .find(|c| c.project == project && c.id == given)
            .map(|c| c.name.clone())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// The review's finding: `QUARRY_NEON_API_URL` came from the caller's
    /// environment, so an agent could send the stored API key to its own
    /// server. A release build ignores it; the user's settings file counts.
    #[test]
    fn the_api_url_comes_from_the_user_not_the_environment() {
        let evil = Some("http://127.0.0.1:9".to_owned());
        assert_eq!(api_url(false, evil.clone(), None), DEFAULT_API_URL);
        assert_eq!(api_url(true, evil.clone(), None), "http://127.0.0.1:9");
        let tmp = tempfile::tempdir().unwrap();
        let settings = tmp.path().join("config.toml");
        std::fs::write(
            &settings,
            "[neon]\napi_url = \"https://neon-proxy.internal/api/v2\"\n",
        )
        .unwrap();
        assert_eq!(
            api_url(false, evil.clone(), Some(&settings)),
            "https://neon-proxy.internal/api/v2"
        );
        std::fs::write(&settings, "[neon\n").unwrap();
        assert_eq!(api_url(false, evil, Some(&settings)), DEFAULT_API_URL);
        assert_eq!(
            api_url(false, None, Some(&tmp.path().join("missing.toml"))),
            DEFAULT_API_URL
        );
    }

    #[test]
    fn points_in_time() {
        assert_eq!(
            PointInTime::parse("0/1F2A3B8").unwrap(),
            PointInTime::Lsn("0/1F2A3B8".into())
        );
        assert_eq!(
            PointInTime::parse("2026-12-01T10:00:00Z").unwrap(),
            PointInTime::Timestamp("2026-12-01T10:00:00Z".into())
        );
        assert!(PointInTime::parse("2026-12-01T10:00:00+02:00").is_ok());
        for bad in [
            "yesterday",
            "2026-12-01",
            "0/",
            "x/1",
            "2026-12-01T10:00:00",
        ] {
            assert!(PointInTime::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn branches_are_named_by_id_or_name() {
        let b = Branch {
            id: "br-a-1".into(),
            name: "agent/x".into(),
            parent_id: None,
            default: false,
            protected: false,
            created_at: None,
            current_state: None,
        };
        assert!(b.is("br-a-1") && b.is("agent/x") && !b.is("x"));
        let state = NeonState::new();
        let agent = Caller::Mcp { client: "c".into() };
        let other = Caller::Mcp { client: "d".into() };
        state.record_created(&agent, "p", &b);
        assert!(state.created_by(&agent, "p", "agent/x").is_some());
        assert!(state.created_by(&agent, "p", "br-a-1").is_some());
        assert!(state.created_by(&other, "p", "agent/x").is_none());
        assert!(state.created_by(&agent, "q", "agent/x").is_none());
        state.forget("p", "br-a-1");
        assert!(state.created_by(&agent, "p", "agent/x").is_none());
        assert_eq!(segment("agent/x y"), "agent%2Fx%20y");
    }
}
