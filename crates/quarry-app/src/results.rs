//! The results of the last `query.run` or `query.explain`: a virtualized
//! grid of rows with column types, the summary line (kind, rows, rows
//! affected, timing), the row-limit notice, the plan, or the error.
//! The selected cell or row copies as TSV (⌘C) or JSON (⌘⇧C).

use gpui::{
    ClipboardItem, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use quarry_core::actions::QueryRunOutput;
use windlass_ui::grid::{GridData, GridSelection};

use crate::{
    actions::{CopySelection, CopySelectionJson, RESULTS_CONTEXT},
    model,
    ui::{self, ActiveTheme as _, Button, ButtonVariants as _, Sizable as _, grid::GridState},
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
        let theme = cx.theme();
        let (summary, truncated, sets) = match &self.outcome {
            Outcome::Rows { out, set } => (
                model::run_summary(out),
                out.truncated,
                Some((*set, out.result_sets.len())),
            ),
            Outcome::Plan { kind, .. } => (format!("plan · {kind}"), false, None),
            Outcome::Running(what) => (format!("{what}…"), false, None),
            Outcome::Error(_) => ("error".to_owned(), false, None),
            Outcome::Empty => ("Results".to_owned(), false, None),
        };
        let has_rows =
            matches!(&self.outcome, Outcome::Rows { out, .. } if !out.result_sets.is_empty());
        ui::h_flex()
            .h(px(30.))
            .px_2()
            .gap_2()
            .flex_none()
            .border_b_1()
            .border_color(theme.border)
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().id("results-summary").child(summary))
            .when(truncated, |el| {
                el.child(
                    div()
                        .id("results-truncated")
                        .text_color(theme.warning)
                        .child("truncated: the row limit cut the results short"),
                )
            })
            .when_some(sets.filter(|(_, n)| *n > 1), |el, (set, n)| {
                el.child(
                    Button::new("prev-set")
                        .ghost()
                        .xsmall()
                        .label("‹")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.show_set(set.saturating_sub(1), cx)
                        })),
                )
                .child(format!("result {} of {n}", set + 1))
                .child(
                    Button::new("next-set")
                        .ghost()
                        .xsmall()
                        .label("›")
                        .on_click(cx.listener(move |this, _, _, cx| this.show_set(set + 1, cx))),
                )
            })
            .child(div().flex_1())
            .when(has_rows, |el| {
                el.child(
                    Button::new("copy-tsv")
                        .ghost()
                        .xsmall()
                        .label("Copy")
                        .tooltip("Copy the cell, the row or every row as TSV (⌘C)")
                        .on_click(cx.listener(|this, _, _, cx| this.copy(false, cx))),
                )
                .child(
                    Button::new("copy-json")
                        .ghost()
                        .xsmall()
                        .label("Copy JSON")
                        .tooltip("Copy the cell or the row as JSON (⌘⇧C)")
                        .on_click(cx.listener(|this, _, _, cx| this.copy(true, cx))),
                )
            })
    }
}

impl Render for Results {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.render_header(cx).into_any_element();
        let theme = cx.theme();
        let body = match &self.outcome {
            Outcome::Rows { out, .. } if !out.result_sets.is_empty() => div()
                .size_full()
                .child(ui::grid::grid(&self.grid))
                .into_any_element(),
            Outcome::Rows { out, .. } => div()
                .p_3()
                .text_sm()
                .child(format!(
                    "{} affected.",
                    model::plural(out.rows_affected, "row")
                ))
                .into_any_element(),
            Outcome::Plan { text, .. } => div()
                .id("plan")
                .size_full()
                .overflow_y_scroll()
                .p_3()
                .font_family(theme.mono_font_family.clone())
                .text_xs()
                .child(text.clone())
                .into_any_element(),
            Outcome::Error(message) => div()
                .id("results-error")
                .p_3()
                .text_sm()
                .text_color(theme.danger)
                .child(message.clone())
                .into_any_element(),
            Outcome::Running(_) | Outcome::Empty => div()
                .p_3()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child("Run a statement with ⌘↵, or explain it with ⌘E.")
                .into_any_element(),
        };
        ui::v_flex()
            .id("results")
            .key_context(RESULTS_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &CopySelection, _, cx| this.copy(false, cx)))
            .on_action(cx.listener(|this, _: &CopySelectionJson, _, cx| this.copy(true, cx)))
            .size_full()
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }
}
