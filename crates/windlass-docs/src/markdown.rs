//! Doc comments and JSON Schemas as Markdown: prose reflowing, sentence
//! splitting, field tables and example inputs.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

#[allow(clippy::expect_used)] // Literal patterns, checked by the tests.
fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid literal pattern")
}

static PARAGRAPHS: LazyLock<Regex> = LazyLock::new(|| regex(r"\n\s*\n"));
static WRAPPED: LazyLock<Regex> = LazyLock::new(|| regex(r"\s*\n\s*"));
static FIRST_SENTENCE: LazyLock<Regex> = LazyLock::new(|| regex(r"^(.+?[.!?])(\s|$)"));
static ITEMS: LazyLock<Regex> = LazyLock::new(|| regex(r";\s+"));

/// Doc comments wrap at ~80 columns: joins wrapped lines, keeps paragraphs.
pub fn prose(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    PARAGRAPHS
        .split(text)
        .map(|p| WRAPPED.replace_all(p, " ").into_owned())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// [`prose`], ending with a period (clap strips the final one).
pub fn sentence(text: &str) -> String {
    let p = prose(text);
    match p.chars().last() {
        Some('.' | '!' | '?' | ':' | '`') | None => p,
        Some(_) => format!("{p}."),
    }
}

/// Text safe inside a GFM table cell.
pub fn cell(text: &str) -> String {
    prose(text).replace('|', "\\|").replace("\n\n", "<br><br>")
}

/// The first sentence, for page descriptions (no code spans).
pub fn first_sentence(text: &str) -> String {
    let p = prose(text);
    let flat = p.split("\n\n").next().unwrap_or_default();
    let first = FIRST_SENTENCE
        .captures(flat)
        .and_then(|c| c.get(1))
        .map_or(flat, |m| m.as_str());
    first.replace('`', "")
}

/// Splits prose into sentences: at `.`, `!` or `?` followed by spaces and a
/// capital, backtick, quote or brace, but not after "e.g.", "i.e.", "etc."
/// or "vs.".
pub fn sentences(text: &str) -> Vec<String> {
    let flat: Vec<char> = prose(text).replace("\n\n", " ").chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    for i in 0..flat.len() {
        if !matches!(flat[i], '.' | '!' | '?') {
            continue;
        }
        let mut j = i + 1;
        while j < flat.len() && flat[j].is_whitespace() {
            j += 1;
        }
        let next_starts = j > i + 1
            && flat
                .get(j)
                .is_some_and(|c| c.is_ascii_uppercase() || matches!(c, '`' | '"' | '{'));
        if !next_starts || abbreviation(&flat[i.saturating_sub(4)..=i]) {
            continue;
        }
        out.push(flat[start..=i].iter().collect::<String>().trim().to_owned());
        start = i + 1;
    }
    let last: String = flat[start..].iter().collect::<String>().trim().to_owned();
    if !last.is_empty() {
        out.push(last);
    }
    out
}

/// Whether `before` (the sentence end and up to four characters before
/// it) ends with an abbreviation that starts a word.
fn abbreviation(before: &[char]) -> bool {
    let lower: Vec<char> = before.iter().flat_map(|c| c.to_lowercase()).collect();
    ["e.g.", "i.e.", "etc.", "vs."].iter().any(|abbr| {
        let abbr: Vec<char> = abbr.chars().collect();
        lower.ends_with(&abbr)
            && (lower.len() == abbr.len() || {
                let c = lower[lower.len() - abbr.len() - 1];
                !(c.is_alphanumeric() || c == '_')
            })
    })
}

/// Wraps a leading JSON object (`{"op":"set",...} does x`) in a code span.
fn code_leading_json(part: &str) -> String {
    if !part.starts_with('{') {
        return part.to_owned();
    }
    let mut depth = 0;
    for (i, c) in part.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return format!("`{}`{}", &part[..=i], &part[i + 1..]);
                }
            }
            _ => {}
        }
    }
    part.to_owned()
}

/// One sentence as Markdown. "Label: a; b; c." (three or more
/// `;`-separated parts after a short label) becomes the label and a list.
fn enumerated(sentence: &str) -> String {
    if let Some(colon) = sentence.find(": ") {
        let label = &sentence[..colon];
        if colon > 0 && label.chars().count() <= 80 && !label.contains('{') {
            let rest = &sentence[colon + 2..];
            let rest = rest.strip_suffix('.').unwrap_or(rest);
            let parts: Vec<&str> = ITEMS.split(rest).collect();
            if parts.len() >= 3 {
                let mut lines = vec![format!("{label}:")];
                lines.extend(
                    parts
                        .iter()
                        .map(|p| format!("  - {}", code_leading_json(p))),
                );
                return lines.join("\n");
            }
        }
    }
    sentence.to_owned()
}

/// An action's description: the first sentence, and the rest as Markdown
/// (a list when there are several).
pub fn split_description(text: &str) -> (String, String) {
    let mut all = sentences(text).into_iter();
    let lead = all.next().unwrap_or_default();
    let rest: Vec<String> = all.collect();
    let details = match rest.as_slice() {
        [] => String::new(),
        [one] => enumerated(one),
        many => many
            .iter()
            .map(|s| format!("- {}", enumerated(s)))
            .collect::<Vec<_>>()
            .join("\n"),
    };
    (lead, details)
}

/// A YAML string (JSON's syntax is valid YAML).
pub fn yaml_string(text: &str) -> String {
    Value::String(text.to_owned()).to_string()
}

/// A shell argument in single quotes.
pub fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// ---------------------------------------------------------------------------
// JSON Schema

fn types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

fn is_null_only(schema: &Value) -> bool {
    types(schema) == ["null"]
}

fn properties(schema: &Value) -> Option<&Map<String, Value>> {
    schema.get("properties").and_then(Value::as_object)
}

fn description(schema: &Value) -> Option<&str> {
    schema.get("description").and_then(Value::as_str)
}

/// The non-null variants of a union, if it is one.
fn variants(schema: &Value) -> Option<Vec<&Value>> {
    let list = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))?
        .as_array()?;
    Some(list.iter().filter(|v| !is_null_only(v)).collect())
}

/// The values of a union whose variants are all `const`s.
fn const_values<'a>(list: &[&'a Value]) -> Option<Vec<&'a Value>> {
    (!list.is_empty() && list.iter().all(|v| v.get("const").is_some()))
        .then(|| list.iter().filter_map(|v| v.get("const")).collect())
}

/// The tag property of a tagged union (`type`, `op`), if every variant has
/// one.
fn tag_of(list: &[&Value]) -> Option<String> {
    let first = properties(list.first()?)?;
    first
        .keys()
        .find(|key| {
            list.iter().all(|v| {
                properties(v)
                    .and_then(|p| p.get(key.as_str()))
                    .is_some_and(|p| p.get("const").is_some())
            })
        })
        .cloned()
}

fn literal(value: &Value) -> String {
    value.to_string()
}

/// A short type for a schema: `string`, `integer`, `"a" | "b"`, `object[]`.
fn type_name(schema: &Value) -> String {
    if let Some(value) = schema.get("const") {
        return literal(value);
    }
    if let Some(Value::Array(values)) = schema.get("enum") {
        return values.iter().map(literal).collect::<Vec<_>>().join(" | ");
    }
    if let Some(list) = variants(schema) {
        if let Some(consts) = const_values(&list) {
            return consts
                .into_iter()
                .map(literal)
                .collect::<Vec<_>>()
                .join(" | ");
        }
        if let Some(tag) = tag_of(&list) {
            return format!("object (by {tag})");
        }
        if let [one] = list.as_slice() {
            return type_name(one);
        }
        return list
            .into_iter()
            .map(type_name)
            .collect::<Vec<_>>()
            .join(" | ");
    }
    let t: Vec<&str> = types(schema).into_iter().filter(|t| *t != "null").collect();
    if t.contains(&"array") {
        let items = schema
            .get("items")
            .map_or_else(|| "any".to_owned(), type_name);
        return format!("{items}[]");
    }
    if t.contains(&"object")
        && properties(schema).is_none()
        && let Some(additional) = schema.get("additionalProperties").filter(|a| a.is_object())
    {
        return format!("map of {}", type_name(additional));
    }
    if t.is_empty() {
        return if properties(schema).is_some() {
            "object".into()
        } else {
            "any".into()
        };
    }
    t.join(" | ")
}

fn nullable(schema: &Value) -> bool {
    if types(schema).contains(&"null") {
        return true;
    }
    schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)
        .is_some_and(|list| list.iter().any(is_null_only))
}

struct Row {
    path: String,
    ty: String,
    required: bool,
    description: String,
}

/// The object schema behind a property, unwrapping `T | null` and arrays.
fn object_behind(schema: &Value) -> Option<(Value, String)> {
    let list = variants(schema);
    if let Some([one]) = list.as_deref() {
        return object_behind(one);
    }
    if types(schema).contains(&"array") {
        if let Some(items) = schema.get("items") {
            return object_behind(items).map(|(s, suffix)| (s, format!("[]{suffix}")));
        }
        return None;
    }
    if properties(schema).is_some() || list.as_deref().and_then(tag_of).is_some() {
        return Some((schema.clone(), String::new()));
    }
    None
}

fn join_text(text: &mut String, more: &str) {
    if !text.is_empty() {
        text.push(' ');
    }
    text.push_str(more);
}

fn rows(schema: &Value, prefix: &str, depth: usize, note: &str) -> Vec<Row> {
    let mut out = Vec::new();
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let Some(props) = properties(schema) else {
        return out;
    };
    for (name, prop) in props {
        let path = format!("{prefix}{name}");
        let list = variants(prop);
        let mut text = description(prop)
            .or_else(|| {
                list.as_ref()
                    .and_then(|l| l.first())
                    .and_then(|v| description(v))
            })
            .unwrap_or_default()
            .to_owned();
        if let Some(list) = &list
            && const_values(list).is_some()
        {
            let explained: Vec<String> = list
                .iter()
                .filter_map(|v| {
                    let d = description(v)?;
                    Some(format!("`{}`: {}", literal(v.get("const")?), prose(d)))
                })
                .collect();
            if !explained.is_empty() {
                join_text(&mut text, &explained.join(" "));
            }
        }
        if let Some(default) = prop.get("default").filter(|d| !d.is_null()) {
            join_text(&mut text, &format!("Default: `{}`.", literal(default)));
        }
        out.push(Row {
            path: path.clone(),
            ty: format!(
                "{}{}",
                type_name(prop),
                if nullable(prop) { " (nullable)" } else { "" }
            ),
            required: required.contains(&name.as_str()) && !nullable(prop),
            description: format!("{note}{text}"),
        });
        if depth >= 4 {
            continue;
        }
        let Some((inner, suffix)) = object_behind(prop) else {
            continue;
        };
        let base = format!("{path}{suffix}.");
        let inner_list = variants(&inner);
        let tag = inner_list.as_deref().and_then(tag_of);
        if let (Some(inner_list), Some(tag)) = (&inner_list, tag) {
            let tag_value = |v: &Value| {
                properties(v)
                    .and_then(|p| p.get(&tag))
                    .and_then(|p| p.get("const"))
                    .map(literal)
                    .unwrap_or_default()
            };
            let explained: Vec<String> = inner_list
                .iter()
                .filter_map(|v| {
                    let d = description(v)?;
                    Some(format!("`{tag}: {}`: {}", tag_value(v), sentence(d)))
                })
                .collect();
            if let Some(parent) = out.last_mut()
                && !explained.is_empty()
            {
                parent.description.push(' ');
                parent.description.push_str(&explained.join(" "));
            }
            for variant in inner_list {
                let label = format!("*When `{tag}` is `{}`:* ", tag_value(variant));
                let mut fields = (*variant).clone();
                if let Some(Value::Object(props)) = fields.get_mut("properties") {
                    props.remove(&tag);
                }
                out.extend(rows(&fields, &base, depth + 1, &label));
            }
            continue;
        }
        out.extend(rows(&inner, &base, depth + 1, ""));
    }
    out
}

/// A table of a schema's fields (nested ones as `a.b`, list items as
/// `a[].b`), or `empty` when it has none.
pub fn field_table(schema: &Value, empty: &str) -> String {
    let list = rows(schema, "", 0, "");
    if list.is_empty() {
        return empty.to_owned();
    }
    let mut lines = vec![
        "| Field | Description |".to_owned(),
        "| --- | --- |".to_owned(),
    ];
    for row in list {
        let ty = format!(
            "<span class=\"wl-type\">{}{}</span>",
            escape_html(&row.ty).replace('|', "&#124;"),
            if row.required { ", required" } else { "" }
        );
        lines.push(format!(
            "| `{}`<br>{ty} | {} |",
            row.path,
            cell(&row.description)
        ));
    }
    lines.join("\n")
}

/// An example value for a schema: its examples, a const, or a placeholder.
fn example_value(name: &str, schema: &Value) -> Value {
    if let Some(first) = schema
        .get("examples")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
    {
        return first.clone();
    }
    if let Some(value) = schema.get("const") {
        return value.clone();
    }
    if let Some(first) = schema
        .get("enum")
        .and_then(Value::as_array)
        .and_then(|e| e.first())
    {
        return first.clone();
    }
    if let Some(list) = variants(schema) {
        if let Some(first) = const_values(&list).and_then(|c| c.first().copied()) {
            return first.clone();
        }
        let first = list
            .iter()
            .find(|v| properties(v).is_some())
            .or_else(|| list.first());
        if let Some(first) = first {
            return example_value(name, first);
        }
    }
    let t = types(schema);
    if t.contains(&"object") || properties(schema).is_some() {
        return Value::Object(example_input(schema).into_iter().collect());
    }
    if t.contains(&"array") {
        return Value::Array(Vec::new());
    }
    if t.contains(&"boolean") {
        return Value::Bool(true);
    }
    if t.contains(&"integer") || t.contains(&"number") {
        return Value::from(1);
    }
    Value::String(format!("<{name}>"))
}

/// An example input with every required field (recursively), in the
/// schema's `required` order.
pub fn example_input(schema: &Value) -> Vec<(String, Value)> {
    let required = schema.get("required").and_then(Value::as_array);
    required
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter_map(|name| {
            let prop = properties(schema)?.get(name)?;
            Some((name.to_owned(), example_value(name, prop)))
        })
        .collect()
}

/// [`example_input`] as compact JSON, keeping its order.
pub fn example_json(schema: &Value) -> Option<String> {
    let fields = example_input(schema);
    (!fields.is_empty()).then(|| {
        let fields: Vec<String> = fields
            .iter()
            .map(|(name, value)| format!("{}:{value}", Value::String(name.clone())))
            .collect();
        format!("{{{}}}", fields.join(","))
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn prose_joins_wrapped_lines_and_keeps_paragraphs() {
        assert_eq!(prose("  a\n  b\n\nc \n"), "a b\n\nc");
        assert_eq!(sentence("Does a thing"), "Does a thing.");
        assert_eq!(sentence("Ends with `code`"), "Ends with `code`");
        assert_eq!(cell("a | b\n\nc"), "a \\| b<br><br>c");
    }

    #[test]
    fn sentences_skip_abbreviations() {
        assert_eq!(
            sentences("One thing, e.g. This. Two `x`. three. Four"),
            ["One thing, e.g. This.", "Two `x`. three.", "Four"]
        );
        assert_eq!(first_sentence("Lists `notes`. More."), "Lists notes.");
    }

    #[test]
    fn descriptions_become_lead_and_lists() {
        let (lead, details) = split_description("Lead. Modes: a; b; {\"x\":1} c.");
        assert_eq!(lead, "Lead.");
        assert_eq!(details, "Modes:\n  - a\n  - b\n  - `{\"x\":1}` c");
    }

    #[test]
    fn tables_and_examples_follow_the_schema() {
        let schema = json!({
            "type": "object",
            "required": ["id", "mode"],
            "properties": {
                "id": { "type": "string", "description": "The id." },
                "mode": { "oneOf": [
                    { "const": "fast", "description": "Quick." },
                    { "const": "slow" }
                ]},
                "tags": { "type": ["array", "null"], "items": { "type": "string" }, "default": [] }
            }
        });
        let table = field_table(&schema, "none");
        assert!(
            table.contains("| `id`<br><span class=\"wl-type\">string, required</span> | The id. |")
        );
        assert!(table.contains("\"fast\" &#124; \"slow\""));
        assert!(table.contains("`\"fast\"`: Quick."));
        assert!(table.contains("string[] (nullable)"));
        assert_eq!(
            example_json(&schema).as_deref(),
            Some(r#"{"id":"<id>","mode":"fast"}"#)
        );
        assert_eq!(field_table(&json!({ "type": "object" }), "none"), "none");
    }
}
