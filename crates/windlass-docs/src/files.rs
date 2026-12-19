//! File schemas: the JSON Schemas of an app's own files (its manifest, its
//! records), published next to the reference so editors can validate them.

use serde_json::{Map, Value, json};

/// The key that names the file a schema describes, by default.
pub const FILE_KEY: &str = "x-windlass-file";

/// One file kind an app documents.
#[derive(Debug, Clone, PartialEq)]
pub struct FileSchema {
    /// Its short name: `schemas/<name>.json`, and the page's name.
    pub name: String,
    /// The file or glob it describes (`notes.toml`, `connections/*.toml`).
    pub file: String,
    /// What the file is, for someone editing it (replaces the type's doc
    /// comment, which is written for Rust readers).
    pub description: String,
    /// Its JSON Schema (`windlass_core::action::input_schema_for::<T>()`).
    pub schema: Value,
}

impl FileSchema {
    pub fn new(
        name: impl Into<String>,
        file: impl Into<String>,
        description: impl Into<String>,
        schema: Value,
    ) -> Self {
        Self {
            name: name.into(),
            file: file.into(),
            description: description.into(),
            schema,
        }
    }

    /// The published schema: `$id` `<base_url>/<name>.json` (when the
    /// schemas are served somewhere), the file pattern under `file_key`
    /// ([`FILE_KEY`] unless the app keeps its own), the schema, and the
    /// file's description.
    pub fn to_json(&self, base_url: Option<&str>, file_key: &str) -> Value {
        let mut object = Map::new();
        if let Some(base) = base_url {
            object.insert("$id".into(), json!(format!("{base}/{}.json", self.name)));
        }
        object.insert(file_key.into(), json!(self.file));
        if let Value::Object(fields) = &self.schema {
            for (key, value) in fields {
                if key != "$id" {
                    object.insert(key.clone(), value.clone());
                }
            }
        }
        object.insert("description".into(), json!(self.description));
        Value::Object(object)
    }
}
