//! A data grid's model: named columns and rows of JSON values, as action
//! outputs carry them (query results, listings). The widget is
//! [`ui::grid`](crate::ui::grid), a virtualized table over this model;
//! the copy formats (TSV, JSON) are pure functions here.

use serde_json::{Map, Value};

/// One column: its name and, when known, a type or detail shown under it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GridColumn {
    pub name: String,
    pub detail: Option<String>,
}

impl GridColumn {
    pub fn new(name: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            name: name.into(),
            detail: detail.filter(|d| !d.is_empty()),
        }
    }
}

/// Columns and rows; each row has one value per column (missing ones read
/// as null).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GridData {
    pub columns: Vec<GridColumn>,
    pub rows: Vec<Vec<Value>>,
}

/// What is selected in a grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GridSelection {
    #[default]
    None,
    Row(usize),
    Cell(usize, usize),
}

impl GridData {
    pub fn new(columns: Vec<GridColumn>, rows: Vec<Vec<Value>>) -> Self {
        Self { columns, rows }
    }

    /// The value at `row`, `col`; null when out of range.
    pub fn value(&self, row: usize, col: usize) -> &Value {
        self.rows
            .get(row)
            .and_then(|r| r.get(col))
            .unwrap_or(&Value::Null)
    }

    /// The cell as the grid draws it ([`cell_text`]).
    pub fn text(&self, row: usize, col: usize) -> String {
        cell_text(self.value(row, col))
    }

    /// The cell as TSV: its text with tabs and newlines escaped.
    pub fn cell_tsv(&self, row: usize, col: usize) -> String {
        tsv_field(&self.text(row, col))
    }

    /// The row as one TSV line (no header).
    pub fn row_tsv(&self, row: usize) -> String {
        (0..self.columns.len())
            .map(|col| self.cell_tsv(row, col))
            .collect::<Vec<_>>()
            .join("\t")
    }

    /// The column names, then every row, as TSV.
    pub fn all_tsv(&self) -> String {
        let mut lines = vec![
            self.columns
                .iter()
                .map(|c| tsv_field(&c.name))
                .collect::<Vec<_>>()
                .join("\t"),
        ];
        lines.extend((0..self.rows.len()).map(|row| self.row_tsv(row)));
        lines.join("\n")
    }

    /// The cell's JSON value.
    pub fn cell_json(&self, row: usize, col: usize) -> String {
        self.value(row, col).to_string()
    }

    /// The row as a JSON object keyed by column name (a repeated name keeps
    /// its first value).
    pub fn row_json(&self, row: usize) -> String {
        let mut object = Map::new();
        for (col, column) in self.columns.iter().enumerate() {
            object
                .entry(column.name.clone())
                .or_insert_with(|| self.value(row, col).clone());
        }
        Value::Object(object).to_string()
    }

    /// What a copy of `selection` puts on the clipboard: TSV or JSON.
    pub fn copy(&self, selection: GridSelection, json: bool) -> Option<String> {
        match selection {
            GridSelection::None => None,
            GridSelection::Row(row) if row < self.rows.len() => Some(if json {
                self.row_json(row)
            } else {
                self.row_tsv(row)
            }),
            GridSelection::Cell(row, col) if row < self.rows.len() && col < self.columns.len() => {
                Some(if json {
                    self.cell_json(row, col)
                } else {
                    self.cell_tsv(row, col)
                })
            }
            _ => None,
        }
    }
}

/// A value as a grid cell: strings as they are, null as `NULL`, anything
/// else as JSON.
pub fn cell_text(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// `text` with the characters TSV can't hold escaped (`\t`, `\n`, `\r`,
/// `\\`).
pub fn tsv_field(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn data() -> GridData {
        GridData::new(
            vec![
                GridColumn::new("id", Some("INTEGER".into())),
                GridColumn::new("name", Some(String::new())),
                GridColumn::new("meta", None),
            ],
            vec![
                vec![json!(1), json!("ada\tl"), json!({ "a": 1 })],
                vec![json!(2), Value::Null],
            ],
        )
    }

    #[test]
    fn cells_read_as_text() {
        let d = data();
        assert_eq!(d.columns[1].detail, None, "an empty type is no detail");
        assert_eq!(d.text(0, 0), "1");
        assert_eq!(d.text(0, 2), r#"{"a":1}"#);
        assert_eq!(d.text(1, 1), "NULL");
        assert_eq!(d.text(1, 2), "NULL", "a short row reads as null");
        assert_eq!(d.text(9, 9), "NULL");
    }

    #[test]
    fn copies_as_tsv_or_json() {
        let d = data();
        assert_eq!(d.row_tsv(0), "1\tada\\tl\t{\"a\":1}");
        assert_eq!(
            d.all_tsv(),
            "id\tname\tmeta\n1\tada\\tl\t{\"a\":1}\n2\tNULL\tNULL"
        );
        let row: Value =
            serde_json::from_str(&d.copy(GridSelection::Row(1), true).unwrap_or_default())
                .unwrap_or_default();
        assert_eq!(row, json!({ "id": 2, "name": null, "meta": null }));
        assert_eq!(
            d.copy(GridSelection::Cell(0, 1), false).as_deref(),
            Some("ada\\tl")
        );
        assert_eq!(
            d.copy(GridSelection::Cell(0, 1), true).as_deref(),
            Some(r#""ada\tl""#)
        );
        assert_eq!(d.copy(GridSelection::Row(5), false), None);
        assert_eq!(d.copy(GridSelection::None, false), None);
    }
}
