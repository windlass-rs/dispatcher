//! A list table: the shell's way to show objects of one kind (resources,
//! saved requests, connections, jobs). Columns size to their content
//! within limits and one column can take the rest; a 34 px header of mono
//! uppercase captions (never truncated), 40 px rows split by soft
//! hairlines, hover and selection, numeric columns aligned right, sorting
//! by a header click, a row click reported as a [`TableEvent`]. It fills
//! its parent's height and scrolls (only the visible rows are drawn), and
//! shows a real [`EmptyState`], [`LoadingState`] or [`ErrorState`] in
//! place of blank rows.
//!
//! For query results (any columns, cell selection, TSV/JSON copies) use
//! the data grid instead ([`crate::grid`], [`crate::ui::grid`]).
//!
//! ```ignore
//! let table = cx.new(|_| TableState::new("deployments", vec![
//!     Column::new("Name").flex().min_width(px(180.)),
//!     Column::new("Ready").mono(),
//!     Column::new("Age").numeric(),
//! ]).empty_state(EmptyState::new("No deployments in this namespace")));
//! cx.subscribe(&table, |this, _, TableEvent::Select { id, .. }, cx| this.inspect(id, cx)).detach();
//! table.update(cx, |t, cx| t.set_rows(rows, cx));
//! // in render: .child(self.table.clone())
//! ```
//!
//! The ordering ([`sort_order`], [`natural_cmp`]), the filter
//! ([`Row::matches`]) and the column sizing ([`column_widths`]) are pure
//! functions.

use std::cmp::Ordering;

use gpui::{
    Context, ElementId, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, px, uniform_list,
};

use crate::{
    caption::uppercase,
    chip::{Tone, status_dot},
    empty::{EmptyState, ErrorState, LoadingState},
    theme,
    ui::{Icon, IconName},
};

/// Horizontal padding inside a cell, each side; two of them make the gap
/// between columns.
const CELL_PAD: Pixels = px(8.);
/// Rows sampled to size columns.
const SAMPLE_ROWS: usize = 200;

/// How a column lines up its cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Right,
}

/// One column of a [`TableState`].
#[derive(Clone, Debug)]
pub struct Column {
    title: SharedString,
    align: Align,
    min: Pixels,
    max: Pixels,
    flex: bool,
    sortable: bool,
    mono: bool,
    muted: bool,
}

impl Column {
    /// A left-aligned, sortable column of UI text, sized to its content
    /// between 48 and 360 px.
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            align: Align::Left,
            min: px(48.),
            max: px(360.),
            flex: false,
            sortable: true,
            mono: false,
            muted: false,
        }
    }

    /// Numbers: mono, aligned right.
    pub fn numeric(mut self) -> Self {
        self.align = Align::Right;
        self.mono = true;
        self
    }

    /// Identifiers, versions, images: mono text.
    pub fn mono(mut self) -> Self {
        self.mono = true;
        self
    }

    /// Secondary values (an age, an image): [`TEXT_2`](theme::TEXT_2).
    pub fn muted(mut self) -> Self {
        self.muted = true;
        self
    }

    pub fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// Takes the width the other columns leave (at least its minimum).
    /// One flexible column per table is the rule.
    pub fn flex(mut self) -> Self {
        self.flex = true;
        self
    }

    pub fn min_width(mut self, min: Pixels) -> Self {
        self.min = min;
        self.max = self.max.max(min);
        self
    }

    pub fn max_width(mut self, max: Pixels) -> Self {
        self.max = max.max(self.min);
        self
    }

    /// A fixed width.
    pub fn width(mut self, width: Pixels) -> Self {
        self.min = width;
        self.max = width;
        self
    }

    /// Whether a header click sorts by it (on by default).
    pub fn sortable(mut self, sortable: bool) -> Self {
        self.sortable = sortable;
        self
    }

    pub fn title(&self) -> &SharedString {
        &self.title
    }
}

/// One cell: its text and how it is drawn.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    text: SharedString,
    dot: Option<Tone>,
    strong: bool,
    muted: bool,
    sort: Option<f64>,
}

impl Cell {
    pub fn new(text: impl Into<SharedString>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    /// Nothing (drawn as a quiet dash).
    pub fn empty() -> Self {
        Self::default()
    }

    /// A status dot before the text.
    pub fn dot(mut self, tone: Tone) -> Self {
        self.dot = Some(tone);
        self
    }

    /// Medium weight (a row's name).
    pub fn strong(mut self) -> Self {
        self.strong = true;
        self
    }

    /// [`TEXT_2`](theme::TEXT_2).
    pub fn muted(mut self) -> Self {
        self.muted = true;
        self
    }

    /// Sorts by this number rather than the text ("33m" as 1980 seconds).
    pub fn sort_key(mut self, key: f64) -> Self {
        self.sort = Some(key);
        self
    }

    pub fn text(&self) -> &SharedString {
        &self.text
    }
}

impl From<&str> for Cell {
    fn from(text: &str) -> Self {
        Cell::new(SharedString::from(text.to_owned()))
    }
}

impl From<String> for Cell {
    fn from(text: String) -> Self {
        Cell::new(text)
    }
}

impl From<SharedString> for Cell {
    fn from(text: SharedString) -> Self {
        Cell::new(text)
    }
}

/// One row: the id the app knows the object by, and one cell per column
/// (missing ones are empty).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub id: SharedString,
    pub cells: Vec<Cell>,
}

impl Row {
    pub fn new<C: Into<Cell>>(
        id: impl Into<SharedString>,
        cells: impl IntoIterator<Item = C>,
    ) -> Self {
        Self {
            id: id.into(),
            cells: cells.into_iter().map(Into::into).collect(),
        }
    }

    /// The cell in column `col`, if any.
    pub fn cell(&self, col: usize) -> Option<&Cell> {
        self.cells.get(col)
    }

    /// Whether any cell contains `query`, ignoring case (an empty query
    /// matches every row).
    pub fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        query.is_empty()
            || self
                .cells
                .iter()
                .any(|c| c.text.to_lowercase().contains(&query))
    }
}

/// Which way a column is sorted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    fn flip(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }
}

/// `a` against `b` as people read them: numbers by value (`9 < 10`,
/// `web-2 < web-10`), letters ignoring case.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    if let (Ok(x), Ok(y)) = (a.trim().parse::<f64>(), b.trim().parse::<f64>()) {
        return x.partial_cmp(&y).unwrap_or(Ordering::Equal);
    }
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut digits = String::new();
                    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
                        digits.push(c);
                        it.next();
                    }
                    digits.trim_start_matches('0').to_owned()
                };
                let (x, y) = (take(&mut a), take(&mut b));
                let ord = x.len().cmp(&y.len()).then_with(|| x.cmp(&y));
                if ord != Ordering::Equal {
                    return ord;
                }
            }
            (Some(x), Some(y)) => {
                let ord = x.to_lowercase().cmp(y.to_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a.next();
                b.next();
            }
        }
    }
}

fn cell_cmp(a: Option<&Cell>, b: Option<&Cell>) -> Ordering {
    match (a, b) {
        (Some(Cell { sort: Some(x), .. }), Some(Cell { sort: Some(y), .. })) => {
            x.partial_cmp(y).unwrap_or(Ordering::Equal)
        }
        _ => natural_cmp(
            a.map_or("", |c| c.text.as_ref()),
            b.map_or("", |c| c.text.as_ref()),
        ),
    }
}

/// The indices of `rows` in display order, sorted by `sort` (stable: ties
/// keep the rows' order) and keeping only those matching `filter`.
pub fn sort_order(rows: &[Row], sort: Option<(usize, SortDir)>, filter: &str) -> Vec<usize> {
    let mut order: Vec<usize> = (0..rows.len())
        .filter(|&ix| rows[ix].matches(filter))
        .collect();
    if let Some((col, dir)) = sort {
        order.sort_by(|&a, &b| {
            let ord = cell_cmp(rows[a].cell(col), rows[b].cell(col));
            match dir {
                SortDir::Asc => ord,
                SortDir::Desc => ord.reverse(),
            }
        });
    }
    order
}

/// A text's width at the table's sizes, estimated from its length: mono
/// cells at 12 px, UI text at 13 px, header captions at 11 px with room
/// for the sort arrow.
fn text_width(chars: usize, mono: bool) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let chars = chars as f32;
    chars * if mono { 7.3 } else { 7.0 }
}

fn header_width(column: &Column) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let chars = column.title.chars().count() as f32;
    chars * 7.0 + if column.sortable { 16. } else { 0. }
}

/// Each column's width: its widest content (header or sampled cell) plus
/// padding, within its limits; a flexible column gets its minimum here
/// (it grows when drawn). A header always fits, whatever the maximum.
pub fn column_widths(columns: &[Column], rows: &[Row]) -> Vec<Pixels> {
    columns
        .iter()
        .enumerate()
        .map(|(col, column)| {
            let pad = f32::from(CELL_PAD) * 2.;
            let header = header_width(column) + pad;
            if column.flex {
                return column.min.max(px(header));
            }
            let content = rows
                .iter()
                .take(SAMPLE_ROWS)
                .filter_map(|row| row.cell(col))
                .map(|cell| {
                    text_width(cell.text.chars().count(), column.mono)
                        + if cell.dot.is_some() { 17. } else { 0. }
                })
                .fold(0., f32::max)
                + pad;
            px(content).clamp(column.min, column.max).max(px(header))
        })
        .collect()
}

/// What the table reports.
#[derive(Clone, Debug, PartialEq)]
pub enum TableEvent {
    /// A row was clicked (and is now selected). `index` is its index in
    /// the rows given to [`TableState::set_rows`].
    Select { index: usize, id: SharedString },
}

/// What the body shows besides rows.
#[derive(Clone)]
enum Status {
    Ready,
    Loading(LoadingState),
    Error(ErrorState),
}

/// A table's state and view: keep the entity in the view, draw it as a
/// child, subscribe to its [`TableEvent`]s.
pub struct TableState {
    id: ElementId,
    columns: Vec<Column>,
    rows: Vec<Row>,
    order: Vec<usize>,
    widths: Vec<Pixels>,
    sort: Option<(usize, SortDir)>,
    filter: String,
    selected: Option<SharedString>,
    status: Status,
    empty: EmptyState,
    no_match: EmptyState,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<TableEvent> for TableState {}

impl TableState {
    /// An empty table. `id` must be unique in the window.
    pub fn new(id: impl Into<ElementId>, columns: Vec<Column>) -> Self {
        let widths = column_widths(&columns, &[]);
        Self {
            id: id.into(),
            columns,
            rows: Vec::new(),
            order: Vec::new(),
            widths,
            sort: None,
            filter: String::new(),
            selected: None,
            status: Status::Ready,
            empty: EmptyState::new("Nothing here yet"),
            no_match: EmptyState::new("No rows match the filter"),
            scroll: UniformListScrollHandle::new(),
        }
    }

    /// What an empty table shows (default "Nothing here yet").
    pub fn empty_state(mut self, empty: EmptyState) -> Self {
        self.empty = empty;
        self
    }

    /// Sorted by `col` from the start.
    pub fn sorted_by(mut self, col: usize, dir: SortDir) -> Self {
        self.sort = Some((col, dir));
        self
    }

    /// Replaces the empty state.
    pub fn set_empty_state(&mut self, empty: EmptyState, cx: &mut Context<Self>) {
        self.empty = empty;
        cx.notify();
    }

    /// Replaces the rows, keeping the sort, the filter and the selection
    /// (when its row is still there), and ends a loading or error state.
    pub fn set_rows(&mut self, rows: Vec<Row>, cx: &mut Context<Self>) {
        self.widths = column_widths(&self.columns, &rows);
        self.rows = rows;
        if let Some(id) = &self.selected
            && !self.rows.iter().any(|r| &r.id == id)
        {
            self.selected = None;
        }
        self.status = Status::Ready;
        self.reorder();
        cx.notify();
    }

    /// Replaces the columns (a list whose columns change with what it
    /// shows) and the rows with them. The sort is kept while its column
    /// still has the same title, else dropped; the filter and the selection
    /// are kept as [`set_rows`](Self::set_rows) keeps them.
    pub fn set_columns(&mut self, columns: Vec<Column>, rows: Vec<Row>, cx: &mut Context<Self>) {
        let same = |col: usize| {
            self.columns.get(col).map(Column::title) == columns.get(col).map(Column::title)
        };
        if let Some((col, _)) = self.sort
            && !same(col)
        {
            self.sort = None;
        }
        self.columns = columns;
        self.set_rows(rows, cx);
    }

    /// Shows the loading state in place of the rows.
    pub fn set_loading(&mut self, loading: LoadingState, cx: &mut Context<Self>) {
        self.status = Status::Loading(loading);
        cx.notify();
    }

    /// Shows an error in place of the rows (with Retry when it has one).
    pub fn set_error(&mut self, error: ErrorState, cx: &mut Context<Self>) {
        self.status = Status::Error(error);
        cx.notify();
    }

    /// Keeps only the rows with a cell containing `query` (ignoring case).
    pub fn set_filter(&mut self, query: impl Into<String>, cx: &mut Context<Self>) {
        self.filter = query.into();
        self.reorder();
        cx.notify();
    }

    /// Sorts by `col` (`None`: the rows' own order).
    pub fn set_sort(&mut self, sort: Option<(usize, SortDir)>, cx: &mut Context<Self>) {
        self.sort = sort;
        self.reorder();
        cx.notify();
    }

    /// Selects the row with `id` (no event), or nothing.
    pub fn select(&mut self, id: Option<SharedString>, cx: &mut Context<Self>) {
        self.selected = id;
        if let Some(pos) = self
            .selected
            .as_ref()
            .and_then(|id| self.order.iter().position(|&ix| &self.rows[ix].id == id))
        {
            self.scroll
                .scroll_to_item(pos, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// The rows shown, in display order (sorted and filtered).
    pub fn visible_rows(&self) -> impl Iterator<Item = &Row> {
        self.order.iter().map(|&ix| &self.rows[ix])
    }

    pub fn sort(&self) -> Option<(usize, SortDir)> {
        self.sort
    }

    pub fn selected_id(&self) -> Option<&SharedString> {
        self.selected.as_ref()
    }

    pub fn selected_row(&self) -> Option<&Row> {
        let id = self.selected.as_ref()?;
        self.rows.iter().find(|r| &r.id == id)
    }

    fn reorder(&mut self) {
        self.order = sort_order(&self.rows, self.sort, &self.filter);
    }

    /// A header click: sort by `col`, ascending first, then flip.
    fn click_header(&mut self, col: usize, cx: &mut Context<Self>) {
        let dir = match self.sort {
            Some((c, dir)) if c == col => dir.flip(),
            _ => SortDir::Asc,
        };
        self.set_sort(Some((col, dir)), cx);
    }

    fn click_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let id = row.id.clone();
        self.selected = Some(id.clone());
        cx.emit(TableEvent::Select { index, id });
        cx.notify();
    }

    /// A cell's frame: its width (or the rest, for the flexible column)
    /// and alignment.
    fn cell_frame(&self, col: usize) -> gpui::Div {
        let column = &self.columns[col];
        let width = self.widths.get(col).copied().unwrap_or(column.min);
        div()
            .flex()
            .items_center()
            .gap(theme::SPACE_10)
            .px(CELL_PAD)
            .overflow_hidden()
            .when_else(
                column.flex,
                |el| el.flex_1().min_w(width),
                |el| el.flex_none().w(width),
            )
            .when(column.align == Align::Right, |el| el.justify_end())
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let cells = self.columns.iter().enumerate().map(|(col, column)| {
            let sorted = self.sort.filter(|(c, _)| *c == col).map(|(_, dir)| dir);
            let cell = self
                .cell_frame(col)
                .id(("th", col))
                .h_full()
                .whitespace_nowrap()
                .text_color(if sorted.is_some() {
                    theme::TEXT_2
                } else {
                    theme::TEXT_3
                })
                .gap(theme::SPACE_4)
                .child(uppercase(&column.title))
                .children(sorted.map(|dir| {
                    Icon::new(match dir {
                        SortDir::Asc => IconName::ArrowUp,
                        SortDir::Desc => IconName::ArrowDown,
                    })
                    .size(px(10.))
                }));
            if column.sortable {
                cell.cursor_pointer()
                    .hover(|s| s.text_color(theme::TEXT))
                    .on_click(cx.listener(move |this, _, _, cx| this.click_header(col, cx)))
            } else {
                cell
            }
        });
        div()
            .flex()
            .flex_none()
            .w_full()
            .h(theme::HEADER_ROW_H)
            // A table wider than its pane: the header is cut where the
            // rows are, not drawn over what's beside it.
            .overflow_hidden()
            .px(theme::SPACE_4)
            .border_t_1()
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .font_family(theme::MONO_FONT_FAMILY)
            .text_size(theme::TEXT_CAPTION)
            .children(cells)
    }

    fn render_row(&self, pos: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let index = self.order[pos];
        let row = &self.rows[index];
        let selected = self.selected.as_ref() == Some(&row.id);
        let cells = self.columns.iter().enumerate().map(|(col, column)| {
            let cell = row.cell(col).cloned().unwrap_or_default();
            let empty = cell.text.is_empty();
            let frame = self.cell_frame(col);
            let text = div()
                .min_w_0()
                .truncate()
                .when(column.mono, |el| {
                    el.font_family(theme::MONO_FONT_FAMILY)
                        .text_size(theme::TEXT_MONO)
                })
                .when(cell.strong, |el| el.font_weight(theme::WEIGHT_MEDIUM))
                .when(column.muted || cell.muted, |el| {
                    el.text_color(theme::TEXT_2)
                })
                .when(empty, |el| el.text_color(theme::BORDER_STRONG))
                .child(if empty { "—".into() } else { cell.text });
            frame.children(cell.dot.map(status_dot)).child(text)
        });
        div()
            .id(("row", index))
            .flex()
            .w_full()
            .h(theme::ROW_H)
            .px(theme::SPACE_4)
            .border_b_1()
            .border_color(theme::HAIRLINE_SOFT)
            .cursor_pointer()
            .when_else(
                selected,
                |el| el.bg(theme::RAISED),
                |el| el.hover(|s| s.bg(theme::HOVER)),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.click_row(index, cx)))
            .children(cells)
    }
}

impl Render for TableState {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.status {
            Status::Loading(loading) => loading.clone().into_any_element(),
            Status::Error(error) => error.clone().into_any_element(),
            Status::Ready if self.rows.is_empty() => self.empty.clone().into_any_element(),
            Status::Ready if self.order.is_empty() => self.no_match.clone().into_any_element(),
            Status::Ready => uniform_list(
                self.id.clone(),
                self.order.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range.map(|pos| this.render_row(pos, cx)).collect()
                }),
            )
            .flex_1()
            .min_h_0()
            .track_scroll(&self.scroll)
            .into_any_element(),
        };
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .text_size(theme::TEXT_BODY)
            .text_color(theme::TEXT)
            .child(self.render_header(cx))
            .child(div().flex_1().min_h_0().flex().flex_col().child(body))
    }
}

impl std::fmt::Debug for TableState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TableState")
            .field("id", &self.id)
            .field("columns", &self.columns)
            .field("rows", &self.rows)
            .field("sort", &self.sort)
            .field("filter", &self.filter)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<Row> {
        vec![
            Row::new("b", ["web-10", "2", "33m"]),
            Row::new("a", ["Web-9", "10", "5m"]),
            Row::new("c", ["api", "2", ""]),
        ]
    }

    #[test]
    fn natural_order() {
        assert_eq!(natural_cmp("web-9", "web-10"), Ordering::Less);
        assert_eq!(natural_cmp("10", "9"), Ordering::Greater);
        assert_eq!(natural_cmp("-3.5", "2"), Ordering::Less);
        assert_eq!(natural_cmp("Api", "api"), Ordering::Equal);
        assert_eq!(natural_cmp("a", "ab"), Ordering::Less);
        assert_eq!(natural_cmp("v007", "v7"), Ordering::Equal);
        assert_eq!(natural_cmp("5m", "33m"), Ordering::Less);
    }

    #[test]
    fn sorts_and_filters() {
        let rows = rows();
        let ids = |order: Vec<usize>| -> Vec<&str> {
            order.iter().map(|&ix| rows[ix].id.as_ref()).collect()
        };
        assert_eq!(ids(sort_order(&rows, None, "")), ["b", "a", "c"]);
        assert_eq!(
            ids(sort_order(&rows, Some((0, SortDir::Asc)), "")),
            ["c", "a", "b"]
        );
        assert_eq!(
            ids(sort_order(&rows, Some((1, SortDir::Desc)), "")),
            ["a", "b", "c"],
            "numbers by value, ties stable"
        );
        assert_eq!(
            ids(sort_order(&rows, Some((0, SortDir::Asc)), "WEB")),
            ["a", "b"]
        );
        assert!(sort_order(&rows, None, "nothing").is_empty());

        let keyed = vec![
            Row::new("x", [Cell::new("1h").sort_key(3600.)]),
            Row::new("y", [Cell::new("5m").sort_key(300.)]),
        ];
        let order = sort_order(&keyed, Some((0, SortDir::Asc)), "");
        assert_eq!(keyed[order[0]].id.as_ref(), "y");
    }

    #[test]
    fn columns_fit_content_within_limits() {
        let columns = vec![
            Column::new("Name").flex().min_width(px(180.)),
            Column::new("Ready").mono(),
            Column::new("Image").mono().max_width(px(120.)),
            Column::new("Up to date").numeric().width(px(40.)),
        ];
        let rows = vec![Row::new(
            "r",
            ["web", "2/2", "registry.example/very/long/image:tag", "1"],
        )];
        let w = column_widths(&columns, &rows);
        assert_eq!(w[0], px(180.), "a flexible column starts at its minimum");
        // "READY" + arrow room is wider than "2/2".
        assert!(w[1] >= px(5. * 7.0 + 16. + 16.));
        assert_eq!(w[2], px(120.), "capped");
        assert!(
            w[3] > px(40.),
            "a header is never truncated, even past a fixed width"
        );
        let empty = column_widths(&columns, &[]);
        assert!(empty.iter().all(|w| *w >= px(48.)));
    }

    #[test]
    fn rows_match_a_filter() {
        let row = Row::new("r", ["Postgres", "17-alpine"]);
        assert!(row.matches(""));
        assert!(row.matches(" postg "));
        assert!(row.matches("ALPINE"));
        assert!(!row.matches("mysql"));
    }
}

/// Draws a table, an inspector with every body kind, the nav and the
/// states in a test window, and clicks through sorting and selection.
#[cfg(test)]
mod render_tests {
    use gpui::{
        AppContext as _, Entity, IntoElement, Render, TestAppContext, VisualTestContext, Window,
        div, px,
    };

    use super::*;
    use crate::{
        chip::state_chip,
        code::{CodeView, Language},
        inspector::{Facts, Inspector, Tabs},
        nav::{Nav, NavGroup, NavItem},
        page::PageHeader,
    };

    struct Shell {
        table: Entity<TableState>,
        picked: Vec<SharedString>,
    }

    impl Render for Shell {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .child(
                    div().w(px(200.)).child(
                        Nav::new("nav").group(
                            NavGroup::new("Objects")
                                .collapsible()
                                .item(NavItem::new("a", "Alpha").count("2").attention()),
                        ),
                    ),
                )
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(PageHeader::new("Things").subtitle("2 objects"))
                        .child(self.table.clone()),
                )
                .child(
                    div().w(px(400.)).child(
                        Inspector::new("insp", "thing", "a")
                            .state(state_chip(Tone::Success, "ok"))
                            .tabs(Tabs::new("tabs", ["One", "Two"]))
                            .child(Facts::new().fact("Key", "value"))
                            .child(
                                CodeView::new("yaml", "a: b\n# c")
                                    .language(Language::Yaml)
                                    .line_numbers(true),
                            )
                            .child(CodeView::diff("diff", "-a\n+b").framed()),
                    ),
                )
        }
    }

    #[gpui::test]
    fn draws_sorts_and_selects(cx: &mut TestAppContext) {
        cx.update(crate::ui::init);
        let (shell, cx): (Entity<Shell>, &mut VisualTestContext) = cx.add_window_view(|_, cx| {
            let table = cx.new(|cx| {
                let mut t = TableState::new(
                    "t",
                    vec![Column::new("Name").flex(), Column::new("N").numeric()],
                );
                t.set_rows(
                    vec![Row::new("x", ["x", "10"]), Row::new("y", ["y", "9"])],
                    cx,
                );
                t
            });
            cx.subscribe(&table, |this: &mut Shell, _, event: &TableEvent, _| {
                let TableEvent::Select { id, .. } = event;
                this.picked.push(id.clone());
            })
            .detach();
            Shell {
                table,
                picked: Vec::new(),
            }
        });
        cx.run_until_parked();
        let table = shell.read_with(cx, |s, _| s.table.clone());

        table.update(cx, |t, cx| t.click_header(1, cx));
        let ids = |t: &TableState, _: &gpui::App| -> Vec<String> {
            t.visible_rows().map(|r| r.id.to_string()).collect()
        };
        assert_eq!(table.read_with(cx, ids), ["y", "x"]);
        table.update(cx, |t, cx| t.click_header(1, cx));
        assert_eq!(table.read_with(cx, ids), ["x", "y"]);

        table.update(cx, |t, cx| t.click_row(1, cx));
        cx.run_until_parked();
        assert_eq!(shell.read_with(cx, |s, _| s.picked.clone()), ["y"]);
        assert_eq!(
            table.read_with(cx, |t, _| t.selected_row().map(|r| r.id.clone())),
            Some("y".into())
        );

        // The states draw too.
        table.update(cx, |t, cx| t.set_loading(LoadingState::new(), cx));
        cx.run_until_parked();
        table.update(cx, |t, cx| t.set_error(ErrorState::new("boom"), cx));
        cx.run_until_parked();
        table.update(cx, |t, cx| t.set_rows(Vec::new(), cx));
        cx.run_until_parked();
        assert!(table.read_with(cx, |t, _| t.selected_id().is_none()));
    }
}
