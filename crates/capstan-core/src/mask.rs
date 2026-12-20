//! What never leaves Capstan: Secret values. Masking happens at the action
//! boundary, for every caller (the user's own `get` included; seeing a
//! value is `resource.reveal`, user-only).
//!
//! - A Secret's `data` and `stringData` values become [`MASK`] (the keys
//!   stay, so you can see what a Secret holds).
//! - kubectl's `last-applied-configuration` annotation (a full copy of the
//!   object, a Secret's values included) becomes [`MASK`] on every object.
//! - In pod templates, an `env` entry sourced from a Secret
//!   (`valueFrom.secretKeyRef`) shows only its reference, as Kubernetes
//!   stores it; a literal `value` whose name says it is a credential
//!   (`*TOKEN*`, `*PASSWORD*`, `*SECRET*`, ...) is masked too.
//! - `envFrom` secret references are names, never values: kept.
//! - Inputs shown in approvals and written to the audit log
//!   ([`redact_input`]): a manifest's Secret values are masked the same way.
//!
//! `metadata.managedFields` is dropped from every object shown (noise, not
//! a secret).

use serde_json::{Map, Value};
use windlass_core::action::{REDACTED, is_sensitive_key, redact_action_input};

/// What a masked value becomes.
pub const MASK: &str = REDACTED;

/// What a Secret value that a change would replace becomes in a diff.
pub const MASK_CHANGED: &str = "•••• (changed)";

const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// Drops `metadata.managedFields` (and, in lists, every item's).
pub fn strip_noise(object: &mut Value) {
    if let Some(meta) = object.get_mut("metadata").and_then(Value::as_object_mut) {
        meta.remove("managedFields");
    }
    if let Some(items) = object.get_mut("items").and_then(Value::as_array_mut) {
        items.iter_mut().for_each(strip_noise);
    }
}

/// Masks `object` (and, in a list, every item) for any caller.
pub fn mask(object: &mut Value) {
    if let Some(items) = object.get_mut("items").and_then(Value::as_array_mut) {
        items.iter_mut().for_each(mask);
    }
    if is_secret(object) {
        for field in ["data", "stringData"] {
            if let Some(map) = object.get_mut(field).and_then(Value::as_object_mut) {
                for value in map.values_mut() {
                    // A diff's marker (`mask_pair`) stays.
                    if value.as_str() != Some(MASK_CHANGED) {
                        *value = Value::String(MASK.to_owned());
                    }
                }
            }
        }
    }
    if let Some(annotations) = object
        .pointer_mut("/metadata/annotations")
        .and_then(Value::as_object_mut)
        && let Some(v) = annotations.get_mut(LAST_APPLIED)
    {
        *v = Value::String(MASK.to_owned());
    }
    mask_env(object);
}

/// Whether `object` is a Secret.
pub fn is_secret(object: &Value) -> bool {
    object.get("kind").and_then(Value::as_str) == Some("Secret")
        && object
            .get("apiVersion")
            .and_then(Value::as_str)
            .is_none_or(|v| v == "v1")
}

/// Every `env` list below `value`: credentials-looking literal values
/// masked.
fn mask_env(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for (key, child) in map.iter_mut() {
                if key == "env"
                    && let Value::Array(items) = child
                {
                    items.iter_mut().for_each(mask_env_var);
                } else {
                    mask_env(child);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask_env),
        _ => {}
    }
}

/// Whether a variable or flag name says it holds a credential
/// (`DB_PASSWORD`, `--api-token`, `AWS_SECRET_ACCESS_KEY`, ...).
pub fn is_credential_name(name: &str) -> bool {
    let name = name.trim_start_matches('-');
    if name.is_empty() {
        return false;
    }
    let lower = name.to_ascii_lowercase().replace('-', "_");
    is_sensitive_key(&lower)
        || ["private_key", "access_key", "passwd", "credential"]
            .iter()
            .any(|s| lower.contains(s))
}

fn mask_env_var(var: &mut Value) {
    let Some(map) = var.as_object_mut() else {
        return;
    };
    let sensitive = map
        .get("name")
        .and_then(Value::as_str)
        .is_some_and(is_credential_name);
    if sensitive && let Some(v @ Value::String(_)) = map.get_mut("value") {
        *v = Value::String(MASK.to_owned());
    }
}

/// Masks a Secret's values in a before/after pair for a diff: a value the
/// change keeps is [`MASK`] on both sides, one it adds or replaces is
/// [`MASK_CHANGED`] after. Everything else as [`mask`].
pub fn mask_pair(before: Option<&mut Value>, after: &mut Value) {
    if is_secret(after) {
        let old: Map<String, Value> = before
            .as_ref()
            .and_then(|b| b.get("data"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        for field in ["data", "stringData"] {
            if let Some(map) = after.get_mut(field).and_then(Value::as_object_mut) {
                for (key, value) in map.iter_mut() {
                    let same = field == "data" && old.get(key) == Some(value);
                    *value = Value::String(if same { MASK } else { MASK_CHANGED }.to_owned());
                }
            }
        }
    }
    if let Some(before) = before {
        mask(before);
    }
    mask(after);
}

/// `text` (a command's output) with every one of `values` masked, and
/// the value of each credential-looking `NAME=value` (or `NAME: value`)
/// line; with how many values were masked. `values` come longest first
/// ([`crate::exec::secret_values`]).
pub fn mask_text(text: &str, values: &[String]) -> (String, usize) {
    let mut count = 0;
    let mut out = text.to_owned();
    for value in values {
        let n = out.matches(value.as_str()).count();
        if n > 0 {
            count += n;
            out = out.replace(value.as_str(), MASK);
        }
    }
    let mut lines = Vec::new();
    for line in out.split_inclusive('\n') {
        let (body, end) = match line.strip_suffix('\n') {
            Some(b) => (b, "\n"),
            None => (line, ""),
        };
        let split = body
            .find('=')
            .map(|at| (at, 1))
            .or_else(|| body.find(": ").map(|at| (at, 2)));
        if let Some((at, len)) = split {
            let key = body[..at].split_whitespace().last().unwrap_or_default();
            let value = body[at + len..].trim();
            if is_credential_name(key) && !value.is_empty() && value != MASK {
                count += 1;
                lines.push(format!("{}{MASK}{end}", &body[..at + len]));
                continue;
            }
        }
        lines.push(line.to_owned());
    }
    (lines.concat(), count)
}

/// A command's arguments as approvals and the audit log show them: the
/// value of a credential-looking `NAME=value` or `--password=value`, the
/// argument after a credential-looking flag (`--token VALUE`) or header
/// name (`Authorization: Bearer VALUE`, the scheme kept), and the same
/// inside a shell script argument (`sh -c "..."`), masked.
pub fn redact_command(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut mask_next = false;
    for arg in args {
        // A word of a script may carry its quotes.
        let bare = arg.trim_matches(|c| c == '"' || c == '\'');
        if mask_next && !arg.starts_with('-') {
            if is_auth_scheme(bare) {
                out.push(arg.clone());
            } else {
                out.push(arg.replacen(bare, MASK, 1));
                mask_next = false;
            }
            continue;
        }
        mask_next = false;
        if arg.contains(char::is_whitespace) {
            // A script: its words, masked the same way.
            let words: Vec<String> = arg.split_whitespace().map(str::to_owned).collect();
            let masked = redact_command(&words);
            out.push(if masked == words {
                arg.clone()
            } else {
                masked.join(" ")
            });
            continue;
        }
        if let Some((key, value)) = bare.split_once('=') {
            if is_credential_name(key) && !value.is_empty() {
                out.push(arg.replacen(bare, &format!("{key}={MASK}"), 1));
                continue;
            }
        } else {
            // `--token VALUE`, `Authorization: ...`, `Bearer VALUE`.
            let names_one = (arg.starts_with('-') || bare.ends_with(':'))
                && is_credential_name(bare.trim_end_matches(':'));
            let scheme = ["bearer", "basic"]
                .iter()
                .any(|s| bare.eq_ignore_ascii_case(s));
            mask_next = names_one || scheme;
        }
        out.push(arg.clone());
    }
    out
}

/// An HTTP authorization scheme, kept in front of the value it carries.
fn is_auth_scheme(word: &str) -> bool {
    ["bearer", "basic", "digest", "token"]
        .iter()
        .any(|s| word.eq_ignore_ascii_case(s))
}

/// Arguments as one line, quoted where a shell would need it.
pub fn command_line(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            let plain = !a.is_empty()
                && a.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:,@%+•".contains(c));
            if plain {
                a.clone()
            } else {
                format!("'{}'", a.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The actions whose `manifest` input is masked in approvals and audit.
const MANIFEST_ACTIONS: &[&str] = &["resource.apply", "resource.diff"];

/// `input` of `action` as approvals show it and the audit log keeps it: the
/// kernel's masking ([`redact_action_input`]), plus a manifest's Secret
/// values (a manifest that doesn't parse is masked whole when it mentions
/// a Secret).
pub fn redact_input(action: &str, input: &Value) -> Value {
    let mut out = redact_action_input(action, input);
    if action == "pod.exec" {
        // stdin is never kept: only how long it was.
        if let Some(stdin) = out.get_mut("stdin")
            && let Some(text) = stdin.as_str()
        {
            *stdin = Value::String(format!("{MASK} ({} bytes)", text.len()));
        }
        if let Some(command) = out.get_mut("command")
            && let Some(args) = command.as_array()
        {
            let args: Vec<String> = args
                .iter()
                .map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_owned))
                .collect();
            *command = Value::Array(
                redact_command(&args)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            );
        }
    }
    if MANIFEST_ACTIONS.contains(&action)
        && let Some(manifest) = out.get_mut("manifest")
        && let Some(text) = manifest.as_str()
    {
        *manifest = Value::String(redact_manifest(text));
    }
    out
}

/// A manifest's text with its Secrets' values masked.
pub fn redact_manifest(text: &str) -> String {
    match crate::manifest::parse(text) {
        Ok(docs) if !docs.iter().any(is_secret) => text.to_owned(),
        Ok(mut docs) => {
            docs.iter_mut().for_each(mask);
            crate::manifest::to_yaml(&docs).unwrap_or_else(|_| MASK.to_owned())
        }
        Err(_) if text.contains("Secret") => MASK.to_owned(),
        Err(_) => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn secrets_and_env_are_masked() {
        let mut secret = json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": { "name": "db", "annotations": { LAST_APPLIED: "{\"data\":{\"pw\":\"aHVudGVyMg==\"}}" } },
            "data": { "pw": "aHVudGVyMg==" },
            "stringData": { "user": "admin" },
        });
        mask(&mut secret);
        let text = secret.to_string();
        assert!(
            !text.contains("aHVudGVyMg") && !text.contains("admin"),
            "{text}"
        );
        assert_eq!(secret["data"]["pw"], MASK);

        let mut deploy = json!({
            "kind": "Deployment",
            "spec": { "template": { "spec": { "containers": [{
                "name": "api",
                "env": [
                    { "name": "DB_PASSWORD", "value": "hunter2" },
                    { "name": "LOG_LEVEL", "value": "debug" },
                    { "name": "API_TOKEN", "valueFrom": { "secretKeyRef": { "name": "db", "key": "token" } } },
                ],
                "envFrom": [{ "secretRef": { "name": "db" } }],
            }]}}}
        });
        mask(&mut deploy);
        let env = &deploy["spec"]["template"]["spec"]["containers"][0]["env"];
        assert_eq!(env[0]["value"], MASK);
        assert_eq!(env[1]["value"], "debug");
        assert_eq!(env[2]["valueFrom"]["secretKeyRef"]["name"], "db");
    }

    #[test]
    fn pairs_show_what_changed_without_values() {
        let mut before = json!({ "kind": "Secret", "data": { "a": "MQ==", "b": "Mg==" } });
        let mut after =
            json!({ "kind": "Secret", "data": { "a": "MQ==", "b": "Mw==", "c": "NA==" } });
        mask_pair(Some(&mut before), &mut after);
        assert_eq!(
            after["data"],
            json!({ "a": MASK, "b": MASK_CHANGED, "c": MASK_CHANGED })
        );
        assert_eq!(before["data"], json!({ "a": MASK, "b": MASK }));
    }

    #[test]
    fn command_output_and_arguments() {
        let values = vec!["secret-token".to_owned(), "hunter2".to_owned()];
        let (text, n) = mask_text(
            "HOSTNAME=api\nAPI_TOKEN=secret-token\nLOG_LEVEL=info\nexport DB_PASSWORD=x9\n\
             saw hunter2 twice: hunter2\npassword: open sesame\n",
            &values,
        );
        assert_eq!(
            text,
            "HOSTNAME=api\nAPI_TOKEN=••••\nLOG_LEVEL=info\nexport DB_PASSWORD=••••\n\
             saw •••• twice: ••••\npassword: ••••\n"
        );
        assert_eq!(n, 5);

        let args: Vec<String> = [
            "psql",
            "--password=hunter2",
            "--token",
            "abc",
            "-c",
            "select 1",
            "DB_PASSWORD=x",
            "sh -c 'curl -H x --api-key k'",
            "plain",
            "sh -c 'wget --header \"Authorization: Bearer s3cr3t\" x'",
            "-H",
            "X-Api-Token: abc",
            "Bearer",
            "xyz",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(
            redact_command(&args),
            [
                "psql",
                "--password=••••",
                "--token",
                "••••",
                "-c",
                "select 1",
                "DB_PASSWORD=••••",
                "sh -c 'curl -H x --api-key ••••'",
                "plain",
                "sh -c 'wget --header \"Authorization: Bearer ••••\" x'",
                "-H",
                "X-Api-Token: ••••",
                "Bearer",
                "••••",
            ]
        );
        let input =
            json!({ "context": "dev", "name": "api", "command": ["cat"], "stdin": "the secret" });
        let out = redact_input("pod.exec", &input);
        assert_eq!(out["stdin"], "•••• (10 bytes)");
        assert_eq!(
            command_line(&args[..4]),
            "psql --password=hunter2 --token abc"
        );
        assert_eq!(
            command_line(&["echo".into(), "it's here".into()]),
            r"echo 'it'\''s here'"
        );
    }

    #[test]
    fn manifests_in_inputs() {
        let input = json!({
            "context": "dev",
            "manifest": "apiVersion: v1\nkind: Secret\nmetadata:\n  name: x\nstringData:\n  pw: hunter2\n",
        });
        let out = redact_input("resource.apply", &input);
        let text = out["manifest"].as_str().unwrap();
        assert!(!text.contains("hunter2") && text.contains("pw"), "{text}");
        let cm = json!({ "manifest": "kind: ConfigMap\ndata:\n  a: b\n" });
        assert_eq!(redact_input("resource.apply", &cm), cm);
        assert_eq!(
            redact_input(
                "resource.apply",
                &json!({ "manifest": "kind: Secret\n  bad: [" })
            )["manifest"],
            MASK
        );
    }
}
