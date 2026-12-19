//! A fake Neon API on wiremock: one project (`p-1`) whose branches live
//! in memory, so tests need no Neon account. Only the API key
//! [`API_KEY`] is accepted.

#![allow(dead_code, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use wiremock::matchers::{header, path_regex};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub const PROJECT: &str = "p-1";
pub const API_KEY: &str = "neon-key-1";
/// The password in the connection URIs Neon returns on create: it must
/// never reach an output.
pub const URI_PASSWORD: &str = "npg_NEVERSHOWN";

#[derive(Clone)]
pub struct FakeNeon {
    pub branches: Arc<Mutex<Vec<Value>>>,
    pub requests: Arc<Mutex<Vec<(String, String, Value)>>>,
}

fn branch(id: &str, name: &str, parent: Option<&str>, default: bool, protected: bool) -> Value {
    json!({
        "id": id, "project_id": PROJECT, "name": name, "parent_id": parent,
        "default": default, "primary": default, "protected": protected,
        "current_state": "ready", "created_at": "2026-12-01T10:00:00Z",
    })
}

impl FakeNeon {
    /// `main` (default), `dev`, `agent/old` and `staging` (protected).
    pub async fn start() -> (MockServer, Self) {
        let fake = Self {
            branches: Arc::new(Mutex::new(vec![
                branch("br-main-1", "main", None, true, false),
                branch("br-dev-2", "dev", Some("br-main-1"), false, false),
                branch("br-old-3", "agent/old", Some("br-main-1"), false, false),
                branch("br-staging-4", "staging", Some("br-main-1"), false, true),
            ])),
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let server = MockServer::start().await;
        Mock::given(header(
            "authorization",
            format!("Bearer {API_KEY}").as_str(),
        ))
        .and(path_regex(format!("^/projects/{PROJECT}/branches")))
        .respond_with(fake.clone())
        .with_priority(1)
        .mount(&server)
        .await;
        Mock::given(path_regex(".*"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_json(json!({ "message": "authentication failed" })),
            )
            .with_priority(10)
            .mount(&server)
            .await;
        (server, fake)
    }

    pub fn names(&self) -> Vec<String> {
        self.branches
            .lock()
            .unwrap()
            .iter()
            .map(|b| b["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

impl Respond for FakeNeon {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let path = request.url.path().to_owned();
        let method = request.method.to_string();
        let body: Value = serde_json::from_slice(&request.body).unwrap_or(Value::Null);
        self.requests
            .lock()
            .unwrap()
            .push((method.clone(), path.clone(), body.clone()));
        let rest = path
            .strip_prefix(&format!("/projects/{PROJECT}/branches"))
            .unwrap_or("")
            .trim_start_matches('/');
        let parts: Vec<&str> = if rest.is_empty() {
            Vec::new()
        } else {
            rest.split('/').collect()
        };
        let mut branches = self.branches.lock().unwrap();
        let find = |id: &str, branches: &[Value]| branches.iter().position(|b| b["id"] == id);
        match (method.as_str(), parts.as_slice()) {
            ("GET", []) => {
                ResponseTemplate::new(200).set_body_json(json!({ "branches": *branches }))
            }
            ("POST", []) => {
                let name = body["branch"]["name"].as_str().unwrap_or("").to_owned();
                if branches.iter().any(|b| b["name"] == name.as_str()) {
                    return ResponseTemplate::new(409)
                        .set_body_json(json!({ "message": "branch name already exists" }));
                }
                let id = format!("br-{}", name.replace('/', "-"));
                let parent = body["branch"]["parent_id"].as_str();
                let b = branch(&id, &name, parent, false, false);
                branches.push(b.clone());
                ResponseTemplate::new(201).set_body_json(json!({
                    "branch": b,
                    "endpoints": [{ "id": format!("ep-{id}"), "type": "read_write",
                                    "host": format!("ep-{id}.neon.tech") }],
                    "connection_uris": [{ "connection_uri":
                        format!("postgresql://app:{URI_PASSWORD}@ep-{id}.neon.tech/app") }],
                    "operations": [],
                }))
            }
            ("DELETE", [id]) => match find(id, &branches) {
                Some(i) if branches[i]["default"] == true => ResponseTemplate::new(400)
                    .set_body_json(json!({ "message": "cannot delete the default branch" })),
                Some(i) => {
                    let b = branches.remove(i);
                    ResponseTemplate::new(200)
                        .set_body_json(json!({ "branch": b, "operations": [] }))
                }
                None => ResponseTemplate::new(404).set_body_json(json!({ "message": "not found" })),
            },
            ("POST", [id, "restore"]) => match find(id, &branches) {
                Some(i) => ResponseTemplate::new(200)
                    .set_body_json(json!({ "branch": branches[i], "operations": [] })),
                None => ResponseTemplate::new(404).set_body_json(json!({ "message": "not found" })),
            },
            ("GET", [id, "endpoints"]) => match find(id, &branches) {
                Some(_) => ResponseTemplate::new(200).set_body_json(json!({
                    "endpoints": [{ "id": format!("ep-{id}"), "type": "read_write",
                                    "host": format!("ep-{id}.neon.tech") }]
                })),
                None => ResponseTemplate::new(404).set_body_json(json!({ "message": "not found" })),
            },
            _ => ResponseTemplate::new(404).set_body_json(json!({ "message": "no such route" })),
        }
    }
}
