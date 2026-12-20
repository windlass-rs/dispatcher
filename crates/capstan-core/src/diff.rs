//! Diffs between a live object and what a change would make of it, as
//! unified diffs of their (masked) YAML.

use serde_json::Value;
use similar::{ChangeTag, TextDiff};

/// Fields the server sets on every write, which would only be noise in a
/// diff.
const NOISE: &[&str] = &[
    "managedFields",
    "resourceVersion",
    "generation",
    "uid",
    "creationTimestamp",
    "selfLink",
];

/// `object` without what the server changes on every write (and without
/// `status`, which a change doesn't set).
pub fn prune(object: &Value) -> Value {
    let mut out = object.clone();
    if let Some(meta) = out.get_mut("metadata").and_then(Value::as_object_mut) {
        for key in NOISE {
            meta.remove(*key);
        }
        let empty = meta
            .get("annotations")
            .and_then(Value::as_object)
            .is_some_and(serde_json::Map::is_empty);
        if empty {
            meta.remove("annotations");
        }
    }
    if let Some(map) = out.as_object_mut() {
        map.remove("status");
    }
    out
}

/// A unified diff and its size.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diff {
    pub text: String,
    pub added: usize,
    pub removed: usize,
}

impl Diff {
    /// `+12 −4 lines`, or `no change`.
    pub fn summary(&self) -> String {
        if self.added == 0 && self.removed == 0 {
            "no change".to_owned()
        } else {
            format!("+{} −{} lines", self.added, self.removed)
        }
    }
}

/// The diff from `before` (absent: the object doesn't exist yet) to
/// `after` (absent: it will be deleted), labelled with `label`
/// (`deployment/api`).
pub fn unified(before: Option<&Value>, after: Option<&Value>, label: &str) -> Diff {
    let text = |v: Option<&Value>| {
        v.map(|v| crate::manifest::yaml(v).unwrap_or_else(|e| format!("# unprintable: {e}\n")))
            .unwrap_or_default()
    };
    let (old, new) = (text(before), text(after));
    let diff = TextDiff::from_lines(&old, &new);
    let (mut added, mut removed) = (0, 0);
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }
    let text = if added == 0 && removed == 0 {
        String::new()
    } else {
        diff.unified_diff()
            .context_radius(3)
            .header(&format!("live/{label}"), &format!("applied/{label}"))
            .to_string()
    };
    Diff {
        text,
        added,
        removed,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn diffs_and_noise() {
        let live = json!({ "metadata": { "name": "a", "resourceVersion": "1", "uid": "u" }, "spec": { "replicas": 1 }, "status": { "x": 1 } });
        let new = json!({ "metadata": { "name": "a", "resourceVersion": "2", "uid": "u" }, "spec": { "replicas": 3 } });
        let d = unified(Some(&prune(&live)), Some(&prune(&new)), "deployment/a");
        assert_eq!((d.added, d.removed), (1, 1));
        assert!(
            d.text.contains("-  replicas: 1") && d.text.contains("+  replicas: 3"),
            "{}",
            d.text
        );
        assert_eq!(
            unified(Some(&prune(&live)), Some(&prune(&live)), "x").summary(),
            "no change"
        );
        assert!(unified(None, Some(&new), "x").added > 0);
    }
}
