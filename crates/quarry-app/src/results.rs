//! The results of the last `query.run` or `query.explain`: a virtualized
//! grid of rows with column types, the summary line (kind, rows, rows
//! affected, timing), the row-limit notice, the plan, or the error.
//! The selected cell or row copies as TSV (⌘C) or JSON (⌘⇧C).

use gpui::{
    ClipboardItem, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _,
};
use quarry_core::actions::QueryRunOutput;
use windlass_ui::{
    button::ghost_button,
    caption::{caption, section_label},
    chip::{Tone, kbd, state_chip},
    code::CodeView,
    empty::{EmptyState, ErrorState, LoadingState},
    grid::{GridData, GridSelection},
    theme::{self, TextScale as _},
};

use crate::{
    actions::{CopySelection, CopySelectionJson, RESULTS_CONTEXT, RunStatement},
    model,
    ui::{self, IconName, grid::GridState},
};

/// What the panel shows.
#[derive(Debug, Default)]
pub enum Outcome {
    #[default]
    Empty,
    /// A call in flight: what it is.
    Running(String),
    Rows {
        out: Box<QueryRunOutput>,
        /// The result set shown.
        set: usize,
    },
    Plan {
        kind: String,
        text: String,
    },
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResultsEvent {
    Copied(String),
}

pub struct Results {
    pub(crate) outcome: Outcome,
    pub(crate) grid: Entity<GridState>,
    focus: FocusHandle,
}

impl EventEmitter<ResultsEvent> for Results {}

impl Results {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            outcome: Outcome::Empty,
            grid: ui::grid::grid_state(GridData::default(), window, cx),
            focus: cx.focus_handle(),
        }
    }

    pub fn running(&mut self, what: impl Into<String>, cx: &mut Context<Self>) {
        self.outcome = Outcome::Running(what.into());
        cx.notify();
    }

    pub fn show_rows(&mut self, out: QueryRunOutput, cx: &mut Context<Self>) {
        ui::grid::set_data(&self.grid, model::grid_of(&out, 0), cx);
        self.outcome = Outcome::Rows {
            out: Box::new(out),
            set: 0,
        };
        cx.notify();
    }

    pub fn show_plan(&mut self, kind: String, text: String, cx: &mut Context<Self>) {
        self.outcome = Outcome::Plan { kind, text };
        cx.notify();
    }

    pub fn show_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.outcome = Outcome::Error(message);
        cx.notify();
    }

    fn show_set(&mut self, set: usize, cx: &mut Context<Self>) {
        if let Outcome::Rows { out, set: shown } = &mut self.outcome
            && set < out.result_sets.len()
        {
            *shown = set;
            let data = model::grid_of(out, set);
            ui::grid::set_data(&self.grid, data, cx);
            cx.notify();
        }
    }

    /// The text a copy of the selection gives.
    pub fn copy_text(&self, json: bool, cx: &gpui::App) -> Option<String> {
        let data = ui::grid::data(&self.grid, cx);
        let selection = ui::grid::selection(&self.grid, cx);
        match selection {
            GridSelection::None if !data.rows.is_empty() && !json => Some(data.all_tsv()),
            selection => data.copy(selection, json),
        }
    }

    fn copy(&mut self, json: bool, cx: &mut Context<Self>) {
        if let Some(text) = self.copy_text(json, cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            let what = match ui::grid::selection(&self.grid, cx) {
                GridSelection::Cell(..) => "cell",
                GridSelection::Row(_) => "row",
                GridSelection::None => "rows",
            };
            cx.emit(ResultsEvent::Copied(format!(
                "Copied the {what} as {}",
                if json { "JSON" } else { "TSV" }
            )));
        }
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (summary, color, truncated, sets) = match &self.outcome {
            Outcome::Rows { out, set } => (
                model::run_summary(out),
                theme::TEXT_2,
                out.truncated,
                Some((*set, out.result_sets.len())),
            ),
            Outcome::Plan { kind, .. } => (format!("plan · {kind}"), theme::TEXT_2, false, None),
            Outcome::Running(what) => (format!("{what}…"), theme::TEXT_3, false, None),
            Outcome::Error(_) => ("failed".to_owned(), theme::DANGER, false, None),
            Outcome::Empty => ("no results yet".to_owned(), theme::TEXT_3, false, None),
        };
        let has_rows =
            matches!(&self.outcome, Outcome::Rows { out, .. } if !out.result_sets.is_empty());
        ui::h_flex()
            .h(theme::HEADER_ROW_H)
            .px(theme::SPACE_16)
            .gap(theme::SPACE_12)
            .flex_none()
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .bg(theme::BG)
            .child(section_label("Results"))
            .child(
                div()
                    .id("results-summary")
                    .text_mono()
                    .text_color(color)
                    .whitespace_nowrap()
                    .child(summary),
            )
            .when(truncated, |el| {
                el.child(state_chip(Tone::Accent, "cut at the row limit").id("results-truncated"))
            })
            .when_some(sets.filter(|(_, n)| *n > 1), |el, (set, n)| {
                el.child(ghost_button("prev-set", "‹").on_click(
                    cx.listener(move |this, _, _, cx| this.show_set(set.saturating_sub(1), cx)),
                ))
                .child(caption(format!("result {} of {n}", set + 1)))
                .child(
                    ghost_button("next-set", "›")
                        .on_click(cx.listener(move |this, _, _, cx| this.show_set(set + 1, cx))),
                )
            })
            .child(div().flex_1())
            .when(has_rows, |el| {
                el.child(
                    ghost_button("copy-tsv", "Copy")
                        .child(kbd("⌘C"))
                        .on_click(cx.listener(|this, _, _, cx| this.copy(false, cx))),
                )
                .child(
                    ghost_button("copy-json", "Copy JSON")
                        .child(kbd("⌘⇧C"))
                        .on_click(cx.listener(|this, _, _, cx| this.copy(true, cx))),
                )
            })
    }
}

impl Render for Results {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx).into_any_element();
        let body = match &self.outcome {
            Outcome::Rows { out, .. } if !out.result_sets.is_empty() => div()
                .size_full()
                .child(ui::grid::grid(&self.grid))
                .into_any_element(),
            Outcome::Rows { out, .. } => EmptyState::new(format!(
                "{} affected.",
                model::plural(out.rows_affected, "row")
            ))
            .icon(IconName::CircleCheck)
            .detail(model::run_summary(out))
            .into_any_element(),
            Outcome::Plan { text, .. } => div()
                .size_full()
                .px(theme::SPACE_16)
                .py(theme::SPACE_12)
                .child(CodeView::new("plan", text.clone()).line_numbers(true))
                .into_any_element(),
            Outcome::Error(message) => ErrorState::new(message.clone())
                .title("The statement failed")
                .on_retry(|window, cx| window.dispatch_action(Box::new(RunStatement), cx))
                .into_any_element(),
            Outcome::Running(what) => LoadingState::new()
                .caption(format!("{what}…"))
                .into_any_element(),
            Outcome::Empty => EmptyState::new("Run a statement with ⌘↵")
                .icon(IconName::Play)
                .detail("⌘E explains it · ⌘S saves it as a query")
                .into_any_element(),
        };
        ui::v_flex()
            .id("results")
            .key_context(RESULTS_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CopySelection, _, cx| this.copy(false, cx)))
            .on_action(cx.listener(|this, _: &CopySelectionJson, _, cx| this.copy(true, cx)))
            .size_full()
            .bg(theme::BG)
            .text_body()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}
