//! The response viewer: status line (state chip, time, size, phases), then
//! Pretty / Raw / Headers / Checks tabs, and a search bar over the body
//! (⌘F). The body stays in a read-only editor (its search engine drives
//! ⌘F and it copes with bodies far past a code view's line limit); the
//! headers are a table.

use dispatcher_core::actions::ResponseView;
use dispatcher_core::expect::ExpectReport;
use gpui::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px, relative,
};
use windlass_ui::{
    chip::{Tone, state_chip, status_dot},
    empty::{EmptyState, ErrorState, LoadingState},
    inspector::Tabs,
    table::{Column, Row, TableEvent, TableState},
    theme::{self, TextScale as _},
};

use crate::{
    actions::{FindInResponse, Invoke, RESPONSE_CONTEXT},
    present::{self, ErrorView, StatusClass},
    ui::{
        self, Button, ButtonVariants as _, Editor, EditorState, Escape, IconName, Input,
        InputEvent, InputState, Search, Sizable as _,
    },
};

/// The most body bytes the viewer asks `response.get` for.
pub const MAX_BODY_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResponseTab {
    Pretty,
    Raw,
    Headers,
    /// The request's `[expect]` results from the last send.
    Checks,
}

impl ResponseTab {
    const ALL: [ResponseTab; 4] = [
        ResponseTab::Pretty,
        ResponseTab::Raw,
        ResponseTab::Headers,
        ResponseTab::Checks,
    ];

    fn label(self) -> &'static str {
        match self {
            ResponseTab::Pretty => "Pretty",
            ResponseTab::Raw => "Raw",
            ResponseTab::Headers => "Headers",
            ResponseTab::Checks => "Checks",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ResponseState {
    Empty,
    Loading,
    Ready {
        response: Box<ResponseView>,
        /// The body is JSON, so Pretty shows it formatted.
        json: bool,
    },
    Failed(ErrorView),
}

/// What the viewer asks the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResponseViewerEvent {
    /// Fetch `response_id` again with secrets shown (`reveal: true`) or
    /// masked. Only the app can reveal (`response.get`'s `reveal_secrets`).
    Reveal { response_id: String, reveal: bool },
}

impl gpui::EventEmitter<ResponseViewerEvent> for ResponseViewer {}

pub struct ResponseViewer {
    state: ResponseState,
    /// The response on screen shows the secrets the server echoed back.
    revealed: bool,
    pretty: Entity<EditorState>,
    raw: Entity<EditorState>,
    active_tab: ResponseTab,
    /// The checks of the send on screen (`None` for a response loaded from
    /// history, or a request without `[expect]`/`[capture]`).
    checks: Option<ExpectReport>,
    /// The search bar is showing.
    search_open: bool,
    search: Entity<InputState>,
    /// The Headers tab.
    headers: Entity<TableState>,
    /// The header a click last copied, named in the tab's toolbar.
    copied: Option<SharedString>,
    _format_task: Option<Task<()>>,
    _search_events: Subscription,
    _header_events: Subscription,
}

impl ResponseViewer {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let pretty = ui::body_viewer(true, window, cx);
        let raw = ui::body_viewer(false, window, cx);
        let search = ui::text_input("Find in body", "", window, cx);
        let search_events = cx.subscribe_in(
            &search,
            window,
            |this, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => this.run_search(cx),
                // Enter steps forward, Shift-Enter back.
                InputEvent::PressEnter { shift, .. } => this.step_search(!*shift, window, cx),
                _ => {}
            },
        );
        let headers = cx.new(|_| {
            TableState::new(
                "response-headers",
                vec![
                    Column::new("Name").mono().max_width(px(280.)),
                    Column::new("Value").flex().min_width(px(160.)),
                ],
            )
            .empty_state(EmptyState::new("The response has no headers"))
        });
        // A click copies `Name: value`.
        let header_events = cx.subscribe(&headers, |this, table, event: &TableEvent, cx| {
            let TableEvent::Select { index, .. } = event;
            let line = table.read(cx).rows().get(*index).map(|row| {
                let cell = |ix| {
                    row.cell(ix)
                        .map(|c| c.text().to_string())
                        .unwrap_or_default()
                };
                (cell(0), format!("{}: {}", cell(0), cell(1)))
            });
            if let Some((name, line)) = line {
                cx.write_to_clipboard(ClipboardItem::new_string(line));
                this.copied = Some(name.into());
                cx.notify();
            }
        });
        Self {
            state: ResponseState::Empty,
            revealed: false,
            pretty,
            raw,
            active_tab: ResponseTab::Pretty,
            checks: None,
            search_open: false,
            search,
            headers,
            copied: None,
            _format_task: None,
            _search_events: search_events,
            _header_events: header_events,
        }
    }

    /// The editor the body tab shows: formatted JSON on Pretty, the raw
    /// text otherwise. `None` without a response.
    fn body_editor(&self) -> Option<&Entity<EditorState>> {
        match &self.state {
            ResponseState::Ready { json: true, .. } if self.active_tab == ResponseTab::Pretty => {
                Some(&self.pretty)
            }
            ResponseState::Ready { .. } => Some(&self.raw),
            _ => None,
        }
    }

    /// ⌘F: opens the search bar (from Headers, on the body), or selects its
    /// text when already open.
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, ResponseState::Ready { .. }) {
            return;
        }
        if self.active_tab == ResponseTab::Headers {
            self.active_tab = ResponseTab::Pretty;
        }
        self.search_open = true;
        let focus = self.search.focus_handle(cx);
        focus.focus(window, cx);
        self.search.update(cx, |s, cx| s.select_all(window, cx));
        self.run_search(cx);
        cx.notify();
    }

    /// Esc: hides the bar and its highlights, back to the body.
    pub fn close_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_open {
            return;
        }
        self.search_open = false;
        for editor in [&self.pretty, &self.raw] {
            editor.update(cx, |s, cx| s.close_search(cx));
        }
        if let Some(editor) = self.body_editor() {
            editor.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    /// Searches the shown body for the bar's text, case-insensitively, and
    /// reveals the first match from the top of the view.
    fn run_search(&mut self, cx: &mut Context<Self>) {
        if !self.search_open {
            return;
        }
        let query = self.search.read(cx).value().to_string();
        let shown = self.body_editor().cloned();
        for editor in [&self.pretty, &self.raw] {
            let editor = editor.clone();
            if Some(&editor) != shown.as_ref() {
                editor.update(cx, |s, cx| s.close_search(cx));
                continue;
            }
            editor.update(cx, |s, cx| {
                s.set_search_query(query.clone(), true, cx);
                // The engine starts at the match nearest the viewport; step
                // back and forth to scroll it into view.
                if s.previous_search_match(cx).is_some() {
                    s.next_search_match(cx);
                }
            });
        }
        cx.notify();
    }

    fn step_search(&mut self, forward: bool, _: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.body_editor().cloned() else {
            return;
        };
        editor.update(cx, |s, cx| {
            if forward {
                s.next_search_match(cx);
            } else {
                s.previous_search_match(cx);
            }
        });
        cx.notify();
    }

    /// The bar's count: `3 of 12`, `No matches`, or empty.
    pub fn search_label(&self, cx: &gpui::App) -> String {
        let query = self.search.read(cx).value();
        let (current, total) = self.body_editor().map_or((None, 0), |editor| {
            let matcher = &editor.read(cx).search_session().matcher;
            (matcher.current(), matcher.len())
        });
        present::match_label(&query, current, total)
    }

    #[cfg(test)]
    pub fn search_is_open(&self) -> bool {
        self.search_open
    }

    #[cfg(test)]
    pub fn body_focus(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        self.body_editor().map(|e| e.focus_handle(cx))
    }

    #[cfg(test)]
    pub fn state(&self) -> &ResponseState {
        &self.state
    }

    /// The id of the response on screen, if any.
    pub fn response_id(&self) -> Option<String> {
        match &self.state {
            ResponseState::Ready { response, .. } => Some(response.id.to_string()),
            _ => None,
        }
    }

    /// Shows the checks of the send whose response is on screen.
    pub fn set_checks(&mut self, checks: Option<ExpectReport>, cx: &mut Context<Self>) {
        // Failures open the tab; otherwise a passing summary is enough.
        if checks.as_ref().is_some_and(|c| !c.ok()) {
            self.active_tab = ResponseTab::Checks;
        } else if checks.is_none() && self.active_tab == ResponseTab::Checks {
            self.active_tab = ResponseTab::Pretty;
        }
        self.checks = checks;
        cx.notify();
    }

    #[cfg(test)]
    pub fn checks(&self) -> Option<&ExpectReport> {
        self.checks.as_ref()
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.state = ResponseState::Empty;
        self.copied = None;
        self.checks = None;
        self.revealed = false;
        self.search_open = false;
        self._format_task = None;
        cx.notify();
    }

    pub fn set_loading(&mut self, cx: &mut Context<Self>) {
        self.state = ResponseState::Loading;
        cx.notify();
    }

    pub fn set_error(&mut self, error: ErrorView, cx: &mut Context<Self>) {
        self.state = ResponseState::Failed(error);
        cx.notify();
    }

    /// Shows `response`. JSON is formatted on the background executor, so a
    /// big body never stalls the UI; Raw shows the text at once.
    pub fn set_response(
        &mut self,
        response: ResponseView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_response(response, false, window, cx);
    }

    /// [`set_response`](Self::set_response) for a response fetched with
    /// `reveal_secrets: true`.
    pub fn set_revealed_response(
        &mut self,
        response: ResponseView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_response(response, true, window, cx);
    }

    fn show_response(
        &mut self,
        response: ResponseView,
        revealed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.revealed = revealed;
        let body = response.body.clone().unwrap_or_default();
        let json = present::is_json_content_type(&response.headers);
        let rows = response
            .headers
            .iter()
            .enumerate()
            .map(|(ix, h)| Row::new(ix.to_string(), [h.name.clone(), h.value.clone()]))
            .collect();
        self.copied = None;
        self.headers.update(cx, |t, cx| {
            t.select(None, cx);
            t.set_rows(rows, cx);
        });
        self.raw
            .update(cx, |s, cx| s.set_value(body.clone(), window, cx));
        self.pretty.update(cx, |s, cx| s.set_value("", window, cx));
        self._format_task = json.then(|| {
            let format =
                cx.background_spawn(async move { present::pretty_json(&body).unwrap_or(body) });
            cx.spawn_in(window, async move |this, cx| {
                let pretty = format.await;
                this.update_in(cx, |this, window, cx| {
                    this.pretty
                        .update(cx, |s, cx| s.set_value(pretty, window, cx));
                    this.run_search(cx);
                })
                .ok();
            })
        });
        self.state = ResponseState::Ready {
            response: Box::new(response),
            json,
        };
        // An open search follows the new body.
        self.run_search(cx);
        cx.notify();
    }

    fn render_status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let row = ui::h_flex()
            .flex_none()
            .h(px(44.))
            .px(theme::SPACE_16)
            .gap(theme::SPACE_12)
            .border_t_1()
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .child(windlass_ui::caption::section_label("Response"));
        let mono = |text: String| div().text_mono().text_color(theme::TEXT_2).child(text);
        match &self.state {
            ResponseState::Empty => row,
            ResponseState::Loading => row.child(state_chip(Tone::Accent, "Sending")),
            ResponseState::Failed(error) => {
                row.child(state_chip(Tone::Danger, error.title.clone()))
            }
            ResponseState::Ready { response: r, .. } => row
                .child(state_chip(
                    ui::status_tone(StatusClass::of(r.status)),
                    r.status.to_string(),
                ))
                .child(mono(present::format_duration(r.timing.total_ms)))
                .child(mono(present::format_size(r.body_size)))
                .child(mono(r.http_version.clone()).text_color(theme::TEXT_3))
                .when_some(present::format_phases(&r.timing), |row, phases| {
                    row.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_mono()
                            .text_color(theme::TEXT_3)
                            .child(phases),
                    )
                })
                .when_some(self.checks.as_ref(), |row, checks| {
                    let total = checks.passed + checks.failed;
                    let chip = if checks.ok() {
                        state_chip(Tone::Success, present::checks_passed(total))
                    } else {
                        state_chip(Tone::Danger, present::checks_failed(checks.failed, total))
                    };
                    row.child(chip)
                })
                .child(div().flex_1())
                // The server echoed a secret back: it is shown as ••••
                // until the user (never an agent) reveals it.
                .when(r.secrets_masked || self.revealed, |row| {
                    let revealed = self.revealed;
                    let response_id = r.id.to_string();
                    row.child(
                        Button::new("reveal-secrets")
                            .ghost()
                            .xsmall()
                            .icon(if revealed {
                                IconName::EyeOff
                            } else {
                                IconName::Eye
                            })
                            .label(if revealed {
                                "Hide secrets"
                            } else {
                                "Show secrets"
                            })
                            .tooltip("The response contains secret values, masked as ••••")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ResponseViewerEvent::Reveal {
                                    response_id: response_id.clone(),
                                    reveal: !revealed,
                                });
                            })),
                    )
                })
                .child({
                    let body = r.body.clone().unwrap_or_default();
                    Button::new("copy-body")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Copy)
                        .label("Copy body")
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(body.clone()));
                        })
                }),
        }
    }

    fn render_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let (response, json) = match &self.state {
            ResponseState::Ready { response, json } => (response, *json),
            ResponseState::Loading => {
                return LoadingState::new()
                    .caption("Waiting for the response")
                    .into_any_element();
            }
            ResponseState::Empty => {
                return EmptyState::new(send_hint())
                    .icon(IconName::Play)
                    .detail("The response shows here: body, headers and checks.")
                    .into_any_element();
            }
            ResponseState::Failed(error) => {
                return ErrorState::new(error.lines.join("\n"))
                    .title(error.title.clone())
                    .on_retry(|window, cx| window.dispatch_action(Box::new(Invoke::send()), cx))
                    .into_any_element();
            }
        };
        let editor = |state: &Entity<EditorState>| {
            div()
                .size_full()
                .px(theme::SPACE_8)
                .child(Editor::new(state).readonly(true).h(relative(1.)))
                .into_any_element()
        };
        let content = match self.active_tab {
            ResponseTab::Pretty if json => editor(&self.pretty),
            ResponseTab::Pretty | ResponseTab::Raw => editor(&self.raw),
            ResponseTab::Checks => self.render_checks(cx),
            ResponseTab::Headers => self.render_headers(response, cx),
        };
        let body_tab = !matches!(self.active_tab, ResponseTab::Headers | ResponseTab::Checks);
        let truncated = response.body_truncated && body_tab;
        let searching = self.search_open && body_tab;
        let search_bar = searching.then(|| self.render_search(cx).into_any_element());
        ui::v_flex()
            .size_full()
            .children(search_bar)
            .when(truncated, |d| {
                d.child(
                    div()
                        .flex_none()
                        .px(theme::SPACE_16)
                        .py(theme::SPACE_6)
                        .text_size(px(12.))
                        .bg(theme::ACCENT_SOFT_BG)
                        .text_color(theme::ACCENT)
                        .child(format!(
                            "Body truncated: showing the first {} of {}.",
                            present::format_size(MAX_BODY_BYTES),
                            present::format_size(response.body_size)
                        )),
                )
            })
            .child(div().flex_1().min_h_0().child(content))
            .into_any_element()
    }

    /// The headers table under a toolbar: the count, what a click copied,
    /// and Copy all.
    fn render_headers(&self, response: &ResponseView, _: &mut Context<Self>) -> AnyElement {
        let all: String = response
            .headers
            .iter()
            .map(|h| format!("{}: {}\n", h.name, h.value))
            .collect();
        let note = match &self.copied {
            Some(name) => format!("Copied {name}"),
            None => "Click a header to copy it".to_owned(),
        };
        ui::v_flex()
            .size_full()
            .child(
                ui::h_flex()
                    .flex_none()
                    .h(px(36.))
                    .px(theme::SPACE_16)
                    .gap(theme::SPACE_10)
                    .child(
                        div()
                            .text_caption()
                            .text_color(theme::TEXT_3)
                            .child(format!("{} headers", response.headers.len())),
                    )
                    .child(windlass_ui::caption::note(note).flex_1())
                    .child(
                        Button::new("copy-headers")
                            .ghost()
                            .xsmall()
                            .icon(IconName::Copy)
                            .label("Copy all")
                            .on_click(move |_, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(all.clone()));
                            }),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px(theme::SPACE_8)
                    .child(self.headers.clone()),
            )
            .into_any_element()
    }
}

impl ResponseViewer {
    /// One line per check: ✓/✗, what it looked at, what was expected and,
    /// for failures, what came back (masked by `request.send`).
    fn render_checks(&self, _: &mut Context<Self>) -> AnyElement {
        let Some(checks) = &self.checks else {
            return EmptyState::new("No checks for this response")
                .icon(IconName::CircleCheck)
                .detail(
                    "Add rows in the request's Expect tab (status, header.<Name>, \
                     $.json.path, capture.<name>) and send it.",
                )
                .into_any_element();
        };
        div()
            .id("response-checks")
            .size_full()
            .overflow_y_scroll()
            .child(
                ui::v_flex()
                    .w_full()
                    .px(theme::SPACE_16)
                    .py(theme::SPACE_8)
                    .children(checks.results.iter().map(|r| {
                        let (icon, tone) = if r.ok {
                            (IconName::Check, Tone::Success)
                        } else {
                            (IconName::Close, Tone::Danger)
                        };
                        ui::h_flex()
                            .min_h(px(36.))
                            .gap(theme::SPACE_10)
                            .border_b_1()
                            .border_color(theme::HAIRLINE_SOFT)
                            .child(status_dot(tone))
                            .child(
                                ui::Icon::new(icon)
                                    .size(px(14.))
                                    .text_color(tone.solid().hsla()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_mono()
                                    .text_color(if r.ok { theme::TEXT_2 } else { theme::TEXT })
                                    .child(r.describe()),
                            )
                    })),
            )
            .into_any_element()
    }

    fn render_search(&self, cx: &mut Context<Self>) -> impl IntoElement {
        ui::h_flex()
            .px(theme::SPACE_16)
            .py(theme::SPACE_6)
            .gap(theme::SPACE_4)
            .flex_none()
            .border_b_1()
            .border_color(theme::HAIRLINE)
            // Esc in the field (it propagates when there's nothing to undo).
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_search(window, cx);
            }))
            .child(div().flex_1().child(Input::new(&self.search).small()))
            .child(
                div()
                    .min_w(px(72.))
                    .text_caption()
                    .text_color(theme::TEXT_3)
                    .child(self.search_label(cx)),
            )
            .child(
                Button::new("search-prev")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronUp)
                    .tooltip("Previous match (Shift-Enter)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_search(false, window, cx);
                    })),
            )
            .child(
                Button::new("search-next")
                    .ghost()
                    .xsmall()
                    .icon(IconName::ChevronDown)
                    .tooltip("Next match (Enter)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.step_search(true, window, cx);
                    })),
            )
            .child(
                Button::new("search-close")
                    .ghost()
                    .xsmall()
                    .icon(IconName::Close)
                    .tooltip("Close (Esc)")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.close_search(window, cx);
                    })),
            )
    }
}

fn send_hint() -> &'static str {
    if cfg!(target_os = "macos") {
        "Send the request with ⌘↵"
    } else {
        "Send the request with Ctrl+Enter"
    }
}

impl Render for ResponseViewer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = ResponseTab::ALL
            .iter()
            .position(|t| *t == self.active_tab)
            .unwrap_or(0);
        let owner = cx.weak_entity();
        ui::v_flex()
            .key_context(RESPONSE_CONTEXT)
            .on_action(cx.listener(|this, _: &FindInResponse, window, cx| {
                this.open_search(window, cx);
            }))
            // The body editors' own ⌘F, which they leave to the viewer.
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                this.open_search(window, cx);
            }))
            .size_full()
            .bg(theme::BG)
            .text_body()
            .child(self.render_status(cx))
            .when(matches!(self.state, ResponseState::Ready { .. }), |col| {
                col.child(
                    Tabs::new("response-tabs", ResponseTab::ALL.map(ResponseTab::label))
                        .selected(selected)
                        .on_select(move |ix, _, cx| {
                            owner
                                .update(cx, |this, cx| {
                                    if let Some(tab) = ResponseTab::ALL.get(*ix) {
                                        this.active_tab = *tab;
                                        cx.notify();
                                    }
                                })
                                .ok();
                        }),
                )
            })
            .child(div().flex_1().min_h_0().child(self.render_body(cx)))
    }
}
