//! Manifests: YAML (one or more documents) or JSON, and back to YAML.

use serde_json::Value;

/// The objects of a manifest: every non-empty YAML document (or the JSON
/// value), with `kind: List` flattened into its items.
pub fn parse(text: &str) -> Result<Vec<Value>, String> {
    let trimmed = text.trim_start();
    let docs: Vec<Value> = if trimmed.starts_with('{') || trimmed.starts_with('[') {
        match serde_json::from_str::<Value>(text).map_err(|e| e.to_string())? {
            Value::Array(items) => items,
            one => vec![one],
        }
    } else {
        serde_saphyr::from_multiple::<Value>(text).map_err(|e| e.to_string())?
    };
    let mut out = Vec::new();
    for doc in docs {
        match doc {
            Value::Null => {}
            Value::Object(ref map)
                if map.get("kind").and_then(Value::as_str) == Some("List")
                    && map.get("items").is_some_and(Value::is_array) =>
            {
                if let Some(Value::Array(items)) = map.get("items") {
                    out.extend(items.iter().cloned());
                }
            }
            Value::Object(_) => out.push(doc),
            other => {
                return Err(format!(
                    "a manifest document must be an object, not {other}"
                ));
            }
        }
    }
    Ok(out)
}

/// Objects as YAML documents, separated by `---`.
pub fn to_yaml(docs: &[Value]) -> Result<String, String> {
    let mut out = String::new();
    for (i, doc) in docs.iter().enumerate() {
        if i > 0 {
            out.push_str("---\n");
        }
        out.push_str(&yaml(doc)?);
    }
    Ok(out)
}

/// One object as YAML.
pub fn yaml(value: &Value) -> Result<String, String> {
    let mut text = serde_saphyr::to_string(value).map_err(|e| e.to_string())?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn yaml_json_and_lists() {
        let docs = parse("---\nkind: A\n---\n\n---\nkind: B\nn: 3\n").unwrap();
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[1]["n"], 3);
        let docs = parse(r#"{"kind":"List","items":[{"kind":"A"},{"kind":"B"}]}"#).unwrap();
        assert_eq!(docs.len(), 2);
        assert!(parse("- 1\n- 2\n").is_err());
        let text = to_yaml(&docs).unwrap();
        assert!(text.contains("---\n"), "{text}");
        assert_eq!(parse(&text).unwrap(), docs);
    }
}
