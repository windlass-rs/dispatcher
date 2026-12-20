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

fn mask_env_var(var: &mut Value) {
    let Some(map) = var.as_object_mut() else {
        return;
    };
    let sensitive = map.get("name").and_then(Value::as_str).is_some_and(|n| {
        let lower = n.to_ascii_lowercase();
        is_sensitive_key(n)
            || ["private_key", "access_key", "passwd", "credential"]
                .iter()
                .any(|s| lower.contains(s))
    });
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

/// The actions whose `manifest` input is masked in approvals and audit.
const MANIFEST_ACTIONS: &[&str] = &["resource.apply", "resource.diff"];

/// `input` of `action` as approvals show it and the audit log keeps it: the
/// kernel's masking ([`redact_action_input`]), plus a manifest's Secret
/// values (a manifest that doesn't parse is masked whole when it mentions
/// a Secret).
pub fn redact_input(action: &str, input: &Value) -> Value {
    let mut out = redact_action_input(action, input);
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
