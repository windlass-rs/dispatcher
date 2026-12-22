//! The data grid widget: gpui-component's virtualized `DataTable` over a
//! [`GridData`]. Cells are selectable (a click selects a cell, the row
//! header a row); [`selection`] reads what is selected for a copy.
//! Numbers are right-aligned, nulls dim and italic.

use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, SharedString,
    Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::table::{Column, DataTable, TableDelegate, TableSelection, TableState};
use serde_json::Value;

use crate::{
    grid::{GridData, GridSelection, cell_text},
    theme,
    ui::v_flex,
};

/// Longest text a cell draws; the copy has it whole.
const CELL_CHARS: usize = 200;

/// The table's delegate: the data and nothing else.
#[derive(Debug, Default)]
pub struct GridDelegate {
    data: GridData,
}

impl GridDelegate {
    pub fn data(&self) -> &GridData {
        &self.data
    }
}

/// A grid's state; keep it in the view and draw it with [`grid`].
pub type GridState = TableState<GridDelegate>;

/// A new grid showing `data`.
pub fn grid_state<V: 'static>(
    data: GridData,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<GridState> {
    cx.new(|cx| {
        TableState::new(GridDelegate { data }, window, cx)
            .cell_selectable(true)
            .row_selectable(true)
            .col_movable(false)
            .sortable(false)
    })
}

/// Replaces the grid's data and clears its selection.
pub fn set_data(state: &Entity<GridState>, data: GridData, cx: &mut App) {
    state.update(cx, |table, cx| {
        table.delegate_mut().data = data;
        table.clear_selection(cx);
        table.refresh(cx);
        cx.notify();
    });
}

/// The grid's data.
pub fn data(state: &Entity<GridState>, cx: &App) -> GridData {
    state.read(cx).delegate().data.clone()
}

/// What is selected.
pub fn selection(state: &Entity<GridState>, cx: &App) -> GridSelection {
    match state.read(cx).selection() {
        TableSelection::Row(row) => GridSelection::Row(row),
        TableSelection::Cell(row, col) => GridSelection::Cell(row, col),
        TableSelection::None | TableSelection::Column(_) => GridSelection::None,
    }
}

/// Selects a cell (tests, keyboard shortcuts).
pub fn select_cell(state: &Entity<GridState>, row: usize, col: usize, cx: &mut App) {
    state.update(cx, |table, cx| table.set_selected_cell(row, col, cx));
}

/// Selects a row.
pub fn select_row(state: &Entity<GridState>, row: usize, cx: &mut App) {
    state.update(cx, |table, cx| table.set_selected_row(row, cx));
}

/// The grid element.
pub fn grid(state: &Entity<GridState>) -> impl IntoElement {
    DataTable::new(state).stripe(false).bordered(false)
}

/// The width a column starts with: its longest name or sampled cell, in
/// characters, within limits.
fn column_width(data: &GridData, col: usize) -> f32 {
    let header = data.columns.get(col).map_or(0, |c| {
        c.name
            .chars()
            .count()
            .max(c.detail.as_deref().map_or(0, |d| d.chars().count()))
    });
    let cells = data
        .rows
        .iter()
        .take(50)
        .map(|row| match row.get(col) {
            Some(Value::String(s)) => s.chars().count(),
            Some(Value::Null) | None => 4,
            Some(other) => other.to_string().chars().count(),
        })
        .max()
        .unwrap_or(0);
    let chars = header.max(cells).clamp(4, 48);
    // Monospace-ish text at the grid's size, plus padding.
    #[allow(clippy::cast_precision_loss)]
    let width = chars as f32 * 7.5 + 24.;
    width
}

/// Whether column `col` holds numbers (the sampled non-null cells are all
/// numbers): its header lines up with its right-aligned cells.
fn numeric_column(data: &GridData, col: usize) -> bool {
    let mut any = false;
    for row in data.rows.iter().take(50) {
        match row.get(col) {
            Some(Value::Number(_)) => any = true,
            Some(Value::Null) | None => {}
            Some(_) => return false,
        }
    }
    any
}

impl TableDelegate for GridDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.data.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.data.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        let name = self
            .data
            .columns
            .get(col_ix)
            .map(|c| c.name.clone())
            .unwrap_or_default();
        Column::new(SharedString::from(format!("c{col_ix}")), name)
            .width(px(column_width(&self.data, col_ix)))
            .min_width(px(48.))
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let column = self.data.columns.get(col_ix).cloned().unwrap_or_default();
        let numeric = numeric_column(&self.data, col_ix);
        // Column names keep their case (they are the data's own).
        v_flex()
            .w_full()
            .when(numeric, |el| el.items_end())
            .font_family(theme::MONO_FONT_FAMILY)
            .text_size(theme::TEXT_CAPTION)
            .child(
                div()
                    .truncate()
                    .text_color(theme::TEXT_2)
                    .child(column.name),
            )
            .children(
                column
                    .detail
                    .map(|detail| div().truncate().text_color(theme::TEXT_3).child(detail)),
            )
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let value = self.data.value(row_ix, col_ix);
        let null = value.is_null();
        // A NULL in a column of numbers lines up with them too.
        let number = value.is_number() || (null && numeric_column(&self.data, col_ix));
        let mut text = cell_text(value);
        if text.chars().count() > CELL_CHARS {
            text = text.chars().take(CELL_CHARS).collect::<String>() + "…";
        }
        // One line per cell: newlines would break the row height.
        let text = text.replace(['\n', '\r'], " ");
        let cell = div()
            .w_full()
            .truncate()
            .font_family(theme::MONO_FONT_FAMILY)
            .text_size(theme::TEXT_MONO)
            .child(text);
        // Numbers line up on their last digit; NULL reads as absent, not
        // as a value.
        let cell = if number { cell.text_right() } else { cell };
        if null {
            cell.italic().text_color(theme::TEXT_3)
        } else {
            cell
        }
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        Some(self.data.text(row_ix, col_ix).into())
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        self.data.text(row_ix, col_ix)
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let _ = cx;
        crate::empty::EmptyState::new("No rows")
    }
}
