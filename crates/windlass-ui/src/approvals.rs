//! Approval prompts: a non-modal stack of cards, one per pending approval,
//! from any caller (agent sessions, MCP clients). The app docks the stack in
//! a bottom corner ([`dock`]), clear of the content the cards are about;
//! with several pending, the oldest shows and the rest fold into "N more".
//!
//! A card reads: who asks and when it expires, one plain sentence (the
//! approval's summary, its identifiers in mono and "prod" in the danger
//! color, [`summary_spans`]), the app's details and diff, then Details
//! (the input and a deny reason), Deny and Allow once with their keys.
//!
//! Cards come from the kernel's `ApprovalRequested` events (the app passes
//! them to [`ApprovalStack::requested`]) and from `approval.list` (startup
//! and re-sync), and leave on `ApprovalResolved`, whoever answered. The
//! buttons call `approval.respond` through the app's [`ActionClient`] as the
//! window's `Ui` caller.
//!
//! What only the app knows comes from its [`ApprovalPresenter`]: how its own
//! windows and clients are named, error wording, and which approvals are
//! confirmations (a [`Confirmation`]: "Confirm" / "Decline", with a note).

use std::{
    collections::HashMap,
    rc::Rc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{
    AnyElement, Context, Div, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledText, Task, TextRun, Window, actions, div, prelude::FluentBuilder as _, px,
    relative,
};
use serde::Deserialize;
use serde_json::json;
use windlass_core::{
    action::{ActionError, ApprovalDecision, Caller, ErrorCode, PendingApproval},
    events::{Event, KernelEventView},
    text::harness_name,
};

use crate::{
    ActionClient,
    chip::{kbd, kbd_on_accent},
    theme::{self, TextScale as _},
    ui::{self, Button, ButtonVariants as _, Disableable as _, Input, InputState, Sizable as _},
};

/// A card's width.
const CARD_WIDTH: f32 = 440.;
/// The tallest a card's diff gets before it scrolls.
const DIFF_HEIGHT: f32 = 220.;
/// The tallest the stack gets before it scrolls (unless the app says).
const STACK_MAX_HEIGHT: f32 = 640.;

/// The key context of a focused approval card.
pub const APPROVAL_CONTEXT: &str = "ApprovalCard";

actions!(
    windlass,
    [
        /// Answers the focused approval card with "allow once".
        AllowOnce,
        /// Denies the focused approval card.
        DenyApproval,
    ]
);

/// What a card says that only the app knows.
pub trait ApprovalPresenter: 'static {
    /// Who is asking, for the card's header ([`caller_label`] by default).
    fn caller_label(&self, caller: &Caller, session_titles: &HashMap<String, String>) -> String {
        caller_label(caller, session_titles)
    }

    /// `Some` when `approval` asks the user to confirm something they just
    /// did elsewhere: the card says "Confirm" / "Decline" and shows the
    /// note.
    fn confirmation(&self, approval: &PendingApproval) -> Option<Confirmation> {
        let _ = approval;
        None
    }

    /// One line for an error, after "Cannot answer the approval: "
    /// (the error's message by default).
    fn error_summary(&self, error: &ActionError) -> String {
        error.message.clone()
    }

    /// Labelled lines shown under the summary: what the approval's target
    /// says that the summary doesn't (a database connection, a statement
    /// kind, ...). None by default.
    fn details(&self, approval: &PendingApproval) -> Vec<ApprovalDetail> {
        let _ = approval;
        Vec::new()
    }

    /// A unified diff of what the call would change (already masked by the
    /// app), drawn under the details ([`crate::diff::diff_view`]). None by
    /// default.
    fn diff(&self, approval: &PendingApproval) -> Option<String> {
        let _ = approval;
        None
    }
}

/// One labelled line of a card ([`ApprovalPresenter::details`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalDetail {
    pub label: String,
    pub value: String,
    /// Drawn in the warning color (a production connection, a dangerous
    /// function).
    pub emphasis: bool,
}

impl ApprovalDetail {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
            emphasis: false,
        }
    }

    /// Drawn in the warning color.
    #[must_use]
    pub fn emphasized(mut self) -> Self {
        self.emphasis = true;
        self
    }
}

/// The pending approval an `ApprovalRequested` event describes, from any
/// product's events ([`KernelEventView`]).
pub fn pending_from_event<E: KernelEventView + ?Sized>(event: &E) -> Option<PendingApproval> {
    match &*event.kernel_event()? {
        Event::ApprovalRequested {
            approval_id,
            caller,
            action,
            summary,
            input,
            created_ms,
            expires_ms,
            grantable,
            grant_scope,
            context,
            invocation_id,
        } => Some(PendingApproval {
            approval_id: approval_id.clone(),
            caller: caller.clone(),
            action: action.clone(),
            summary: summary.clone(),
            input: input.clone(),
            created_ms: *created_ms,
            expires_ms: *expires_ms,
            grantable: *grantable,
            grant_scope: grant_scope.clone(),
            context: context.clone(),
            invocation_id: *invocation_id,
        }),
        _ => None,
    }
}

/// The kernel's wording only.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultPresenter;

impl ApprovalPresenter for DefaultPresenter {}

/// How a confirmation card reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Confirmation {
    /// The card's title, in place of the action's.
    pub title: String,
    /// Shown under the summary.
    pub note: String,
}

/// `approval.list`'s output, as far as the cards need it.
#[derive(Deserialize)]
struct ApprovalList {
    approvals: Vec<PendingApproval>,
}

/// Unix milliseconds now.
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// `9:59`, `0:05`, or `expired`.
pub fn countdown(expires_ms: u64, now_ms: u64) -> String {
    if expires_ms <= now_ms {
        return "expired".to_owned();
    }
    let secs = (expires_ms - now_ms).div_ceil(1000);
    format!("{}:{:02}", secs / 60, secs % 60)
}

/// Who is asking, for the card's header: the agent session's title when
/// `session_titles` has it.
pub fn caller_label(caller: &Caller, session_titles: &HashMap<String, String>) -> String {
    match caller {
        Caller::Agent { session } => match session_titles.get(session) {
            Some(title) => format!("Agent · {title}"),
            None => format!("Agent · session {}", short(session)),
        },
        Caller::Mcp { client } => format!("MCP client · {client}"),
        Caller::Ui { client } => format!("App · {client}"),
        Caller::Cli { client } => format!("CLI · {client}"),
        Caller::AgentCli { harness } => format!("{} · via the CLI", harness_name(harness)),
    }
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// How a piece of a card's sentence is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpanKind {
    Plain,
    /// An identifier (`configmap/web`, `api.example.com`, a backquoted
    /// word): the mono face.
    Mono,
    /// `prod` / `production`: the danger color.
    Danger,
}

/// The words that mark production.
fn is_prod_word(word: &str) -> bool {
    word.eq_ignore_ascii_case("prod") || word.eq_ignore_ascii_case("production")
}

/// A word that names something: it has a `/`, `.`, `_`, `:` or `=` between
/// two of its characters (`shop/web`, `request.send`, `a_b`).
fn is_identifier(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    chars.len() > 2
        && chars[1..chars.len() - 1]
            .iter()
            .any(|c| matches!(c, '/' | '.' | '_' | ':' | '='))
        && chars.iter().any(|c| c.is_alphanumeric())
}

/// A summary cut into spans: backquoted words and identifiers in mono
/// (backquotes dropped), production words in danger, the rest plain.
/// Neighbouring spans of a kind are merged.
pub fn summary_spans(text: &str) -> Vec<(String, SpanKind)> {
    let mut out: Vec<(String, SpanKind)> = Vec::new();
    let mut push = |piece: &str, kind: SpanKind| {
        if piece.is_empty() {
            return;
        }
        match out.last_mut() {
            Some((last, k)) if *k == kind => last.push_str(piece),
            _ => out.push((piece.to_owned(), kind)),
        }
    };
    for (ix, part) in text.split('`').enumerate() {
        // Odd parts were between backquotes.
        if ix % 2 == 1 {
            push(part, SpanKind::Mono);
            continue;
        }
        let mut rest = part;
        while !rest.is_empty() {
            let word_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            let (word, tail) = rest.split_at(word_end);
            let space_end = tail
                .find(|c: char| !c.is_whitespace())
                .unwrap_or(tail.len());
            let (space, next) = tail.split_at(space_end);
            // Trailing punctuation stays plain: "on prod." / "(shop/web)".
            let core = word
                .trim_start_matches(['(', '"', '\''])
                .trim_end_matches([',', ';', ':', '!', '?', '.', ')', '"', '\'']);
            let lead = word.len() - word.trim_start_matches(['(', '"', '\'']).len();
            let (before, after) = (&word[..lead], &word[lead + core.len()..]);
            let kind = if is_prod_word(core) {
                SpanKind::Danger
            } else if is_identifier(core) {
                SpanKind::Mono
            } else {
                SpanKind::Plain
            };
            push(before, SpanKind::Plain);
            push(core, kind);
            push(after, SpanKind::Plain);
            push(space, SpanKind::Plain);
            rest = next;
        }
    }
    out
}

/// Where the docked stack sits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DockCorner {
    #[default]
    BottomLeft,
    BottomRight,
}

/// The stack, docked in a bottom corner of its (relatively positioned)
/// parent, above a status bar: put it last in the window's root. It takes
/// no room when nothing is pending.
pub fn dock(stack: Entity<ApprovalStack>, corner: DockCorner) -> Div {
    let el = div()
        .absolute()
        .bottom(theme::STATUS_BAR_H + theme::SPACE_16)
        .max_h(relative(0.85))
        .child(stack);
    match corner {
        DockCorner::BottomLeft => el.left(theme::SPACE_24),
        DockCorner::BottomRight => el.right(theme::SPACE_24),
    }
}

/// The pending approvals, oldest first. Pure; the view wraps it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pending {
    pub items: Vec<PendingApproval>,
}

impl Pending {
    /// Adds `approval` unless it is already known. Returns whether it was
    /// added.
    pub fn add(&mut self, approval: PendingApproval) -> bool {
        if self
            .items
            .iter()
            .any(|a| a.approval_id == approval.approval_id)
        {
            return false;
        }
        self.items.push(approval);
        true
    }

    pub fn remove(&mut self, approval_id: &str) -> Option<PendingApproval> {
        let ix = self
            .items
            .iter()
            .position(|a| a.approval_id == approval_id)?;
        Some(self.items.remove(ix))
    }

    /// Replaces everything with `approval.list`'s answer. Returns the ids
    /// that went away and the approvals that are new.
    pub fn sync(&mut self, list: Vec<PendingApproval>) -> (Vec<String>, Vec<PendingApproval>) {
        let gone: Vec<String> = self
            .items
            .iter()
            .filter(|a| !list.iter().any(|b| b.approval_id == a.approval_id))
            .map(|a| a.approval_id.clone())
            .collect();
        let new: Vec<PendingApproval> = list
            .iter()
            .filter(|b| !self.items.iter().any(|a| a.approval_id == b.approval_id))
            .cloned()
            .collect();
        self.items = list;
        self.items.sort_by_key(|a| a.created_ms);
        (gone, new)
    }
}

/// Tells the app about approvals coming and going and about errors to
/// show.
#[derive(Clone, Debug, PartialEq)]
pub enum ApprovalEvent {
    Added(Box<PendingApproval>),
    Removed(String),
    Error(String),
}

struct Card {
    focus: FocusHandle,
    reason: Entity<InputState>,
    show_input: bool,
    /// The input, pretty-printed once.
    pretty: SharedString,
    /// An answer is in flight; the buttons are disabled.
    answering: bool,
}

pub struct ApprovalStack {
    client: Rc<dyn ActionClient>,
    presenter: Rc<dyn ApprovalPresenter>,
    pending: Pending,
    cards: HashMap<String, Card>,
    /// Action titles from the specs, by id.
    titles: HashMap<String, String>,
    /// Agent session titles, by id.
    session_titles: HashMap<String, String>,
    /// Re-renders every second while cards show a countdown.
    ticker: Option<Task<()>>,
    /// Every card shows, not only the oldest.
    expanded: bool,
    max_height: Pixels,
    tasks: Vec<Task<()>>,
    /// Decisions sent, for tests: (approval id, decision, reason).
    #[doc(hidden)]
    pub sent: Vec<(String, ApprovalDecision, Option<String>)>,
}

impl EventEmitter<ApprovalEvent> for ApprovalStack {}

impl std::fmt::Debug for ApprovalStack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApprovalStack")
            .field("pending", &self.pending)
            .finish_non_exhaustive()
    }
}

impl ApprovalStack {
    pub fn new(client: Rc<dyn ActionClient>, presenter: Rc<dyn ApprovalPresenter>) -> Self {
        Self {
            client,
            presenter,
            pending: Pending::default(),
            cards: HashMap::new(),
            titles: HashMap::new(),
            session_titles: HashMap::new(),
            ticker: None,
            expanded: false,
            max_height: px(STACK_MAX_HEIGHT),
            tasks: Vec::new(),
            sent: Vec::new(),
        }
    }

    /// The tallest the stack gets before it scrolls (640 px by default).
    pub fn set_max_height(&mut self, height: Pixels, cx: &mut Context<Self>) {
        self.max_height = height;
        cx.notify();
    }

    /// Whether every card shows (else the oldest and "N more").
    pub fn expanded(&self) -> bool {
        self.expanded
    }

    /// Shows every card, or folds them back under the oldest.
    pub fn set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        self.expanded = expanded;
        cx.notify();
    }

    pub fn count(&self) -> usize {
        self.pending.items.len()
    }

    pub fn pending(&self) -> &[PendingApproval] {
        &self.pending.items
    }

    pub fn set_action_titles(&mut self, titles: HashMap<String, String>, cx: &mut Context<Self>) {
        self.titles = titles;
        cx.notify();
    }

    pub fn set_session_titles(&mut self, titles: HashMap<String, String>, cx: &mut Context<Self>) {
        self.session_titles = titles;
        cx.notify();
    }

    /// The oldest card's focus handle; focusing it makes its keybindings
    /// apply.
    pub fn first_focus(&self) -> Option<FocusHandle> {
        self.pending
            .items
            .first()
            .and_then(|a| self.cards.get(&a.approval_id))
            .map(|card| card.focus.clone())
    }

    /// The focus handle of `approval_id`'s card. A folded card only shows
    /// once the stack is expanded ([`ApprovalStack::set_expanded`]).
    pub fn focus_of(&self, approval_id: &str) -> Option<FocusHandle> {
        self.cards.get(approval_id).map(|card| card.focus.clone())
    }

    /// `ApprovalRequested`.
    pub fn requested(
        &mut self,
        approval: PendingApproval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.pending.add(approval.clone()) {
            return;
        }
        self.add_card(&approval, window, cx);
        cx.emit(ApprovalEvent::Added(Box::new(approval)));
        self.start_ticker(cx);
        cx.notify();
    }

    /// `ApprovalResolved`, or our own answer went through.
    pub fn resolved(&mut self, approval_id: &str, cx: &mut Context<Self>) {
        if self.pending.remove(approval_id).is_some() {
            self.cards.remove(approval_id);
            if self.pending.items.len() <= 1 {
                self.expanded = false;
            }
            cx.emit(ApprovalEvent::Removed(approval_id.to_owned()));
            cx.notify();
        }
    }

    /// Applies an event: `ApprovalRequested` adds a card,
    /// `ApprovalResolved` removes one. Takes any product's events
    /// ([`KernelEventView`]: the kernel's own, or a product's enum that
    /// carries them). Returns whether the event was about approvals.
    pub fn on_event<E: KernelEventView + ?Sized>(
        &mut self,
        event: &E,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(event) = event.kernel_event() else {
            return false;
        };
        match &*event {
            Event::ApprovalRequested { .. } => {
                if let Some(approval) = pending_from_event(&*event) {
                    self.requested(approval, window, cx);
                }
                true
            }
            Event::ApprovalResolved { approval_id, .. } => {
                self.resolved(approval_id, cx);
                true
            }
            _ => false,
        }
    }

    /// Re-reads `approval.list` (startup, after events were dropped).
    pub fn resync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = self.client.invoke("approval.list", json!({}));
        let task = cx.spawn_in(window, async move |this, cx| {
            // `unsupported` when the backend has no broker: nothing to show.
            let Some(out) = list
                .await
                .ok()
                .and_then(|out| serde_json::from_value::<ApprovalList>(out).ok())
            else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                let (gone, new) = this.pending.sync(out.approvals);
                for id in gone {
                    this.cards.remove(&id);
                    cx.emit(ApprovalEvent::Removed(id));
                }
                for approval in new {
                    this.add_card(&approval, window, cx);
                    cx.emit(ApprovalEvent::Added(Box::new(approval)));
                }
                this.start_ticker(cx);
                cx.notify();
            })
            .ok();
        });
        self.push_task(task);
    }

    /// Answers `approval_id`. A deny takes the card's reason, if typed.
    pub fn respond(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(card) = self.cards.get_mut(approval_id) else {
            return;
        };
        if card.answering {
            return;
        }
        card.answering = true;
        let reason = match decision {
            ApprovalDecision::Deny => {
                Some(card.reason.read(cx).value().trim().to_owned()).filter(|r| !r.is_empty())
            }
            _ => None,
        };
        self.sent
            .push((approval_id.to_owned(), decision, reason.clone()));
        let mut input = json!({ "approval_id": approval_id, "decision": decision });
        if let Some(reason) = reason {
            input["reason"] = json!(reason);
        }
        let call = self.client.invoke("approval.respond", input);
        let presenter = Rc::clone(&self.presenter);
        let id = approval_id.to_owned();
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = call.await;
            this.update(cx, |this, cx| match result {
                Ok(_) => this.resolved(&id, cx),
                // Someone else answered first, or it expired.
                Err(e) if e.code == ErrorCode::NotFound => this.resolved(&id, cx),
                Err(e) => {
                    if let Some(card) = this.cards.get_mut(&id) {
                        card.answering = false;
                    }
                    cx.emit(ApprovalEvent::Error(format!(
                        "Cannot answer the approval: {}",
                        presenter.error_summary(&e)
                    )));
                    cx.notify();
                }
            })
            .ok();
        });
        self.push_task(task);
        cx.notify();
    }

    fn add_card(
        &mut self,
        approval: &PendingApproval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let reason = ui::text_input("Reason (optional)", "", window, cx);
        let pretty = serde_json::to_string_pretty(&approval.input)
            .unwrap_or_else(|_| approval.input.to_string());
        self.cards.insert(
            approval.approval_id.clone(),
            Card {
                focus: cx.focus_handle(),
                reason,
                show_input: false,
                pretty: pretty.into(),
                answering: false,
            },
        );
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticker.is_some() || self.pending.items.is_empty() {
            return;
        }
        self.ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let more = this
                    .update(cx, |this, cx| {
                        cx.notify();
                        let more = !this.pending.items.is_empty();
                        if !more {
                            this.ticker = None;
                        }
                        more
                    })
                    .unwrap_or(false);
                if !more {
                    break;
                }
            }
        }));
    }

    fn push_task(&mut self, task: Task<()>) {
        self.tasks.retain(|t| !t.is_ready());
        self.tasks.push(task);
    }

    fn toggle_input(&mut self, approval_id: &str, cx: &mut Context<Self>) {
        if let Some(card) = self.cards.get_mut(approval_id) {
            card.show_input = !card.show_input;
            cx.notify();
        }
    }

    fn render_card(
        &self,
        approval: &PendingApproval,
        card: &Card,
        now: u64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = approval.approval_id.clone();
        let confirmation = self.presenter.confirmation(approval);
        let confirm = confirmation.is_some();
        let action_title = self
            .titles
            .get(&approval.action)
            .cloned()
            .unwrap_or_else(|| approval.action.clone());
        let (title, note) = match confirmation {
            Some(Confirmation { title, note }) => (title, Some(note)),
            None => (action_title, None),
        };
        let caller = self
            .presenter
            .caller_label(&approval.caller, &self.session_titles);
        let left = countdown(approval.expires_ms, now);
        let urgent = approval.expires_ms.saturating_sub(now) < 60_000;
        let (allow_id, session_id, deny_id) = (id.clone(), id.clone(), id.clone());
        let (once_key, deny_key, toggle_id) = (id.clone(), id.clone(), id.clone());
        let busy = card.answering;
        let details = self.presenter.details(approval);
        let diff = self
            .presenter
            .diff(approval)
            .filter(|d| !d.trim().is_empty())
            .map(|d| {
                crate::diff::diff_view(
                    SharedString::from(format!("diff-{id}")),
                    &d,
                    px(DIFF_HEIGHT),
                    cx,
                )
            });
        let allow_keys = ui::binding_label(&AllowOnce, Some(APPROVAL_CONTEXT), window);
        let deny_keys = ui::binding_label(&DenyApproval, Some(APPROVAL_CONTEXT), window);
        let sentence = sentence(&approval.summary, window);
        let pad = |el: Div| el.px(px(14.));
        ui::v_flex()
            .id(SharedString::from(format!("approval-{id}")))
            .key_context(APPROVAL_CONTEXT)
            .track_focus(&card.focus)
            .on_action(cx.listener(move |this, _: &AllowOnce, window, cx| {
                this.respond(&once_key, ApprovalDecision::AllowOnce, window, cx);
            }))
            .on_action(cx.listener(move |this, _: &DenyApproval, window, cx| {
                this.respond(&deny_key, ApprovalDecision::Deny, window, cx);
            }))
            .w(px(CARD_WIDTH))
            .flex_none()
            .rounded(theme::RADIUS_LG)
            .border_1()
            .border_color(theme::ACCENT_SOFT_BORDER)
            .focus(|s| s.border_color(theme::ACCENT))
            .bg(theme::SURFACE)
            .text_color(theme::TEXT)
            .text_body()
            .shadow_lg()
            .overflow_hidden()
            // Who asks, and how long the question stays open.
            .child(
                pad(ui::h_flex())
                    .pt(theme::SPACE_12)
                    .gap(theme::SPACE_8)
                    .text_size(theme::TEXT_MONO)
                    .text_color(theme::TEXT_2)
                    .child(
                        div()
                            .flex_none()
                            .size(px(7.))
                            .rounded_full()
                            .bg(theme::ACCENT),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(caller))
                    .child(
                        div()
                            .flex_none()
                            .text_caption()
                            .text_color(if urgent { theme::DANGER } else { theme::TEXT_3 })
                            .child(if left == "expired" {
                                left
                            } else {
                                format!("expires {left}")
                            }),
                    ),
            )
            // One plain sentence, then what is asked by name.
            .child(
                pad(ui::v_flex())
                    .pt(theme::SPACE_8)
                    .pb(theme::SPACE_10)
                    .gap(theme::SPACE_4)
                    .child(
                        div()
                            .text_size(theme::TEXT_EMPHASIS)
                            .line_height(relative(1.45))
                            .child(sentence),
                    )
                    .child(
                        ui::h_flex()
                            .gap(theme::SPACE_6)
                            .text_caption()
                            .when(title != approval.action, |el| {
                                el.child(div().text_color(theme::TEXT_2).child(title))
                                    .child("·")
                            })
                            .child(div().truncate().child(approval.action.clone())),
                    ),
            )
            .when(!details.is_empty(), |el| {
                el.child(
                    pad(ui::v_flex())
                        .pb(theme::SPACE_10)
                        .gap(theme::SPACE_4)
                        .children(details.into_iter().map(|d| {
                            ui::h_flex()
                                .gap(theme::SPACE_8)
                                .child(div().w(px(84.)).flex_none().text_caption().child(d.label))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_mono()
                                        .when(d.emphasis, |v| v.text_color(theme::DANGER))
                                        .child(d.value),
                                )
                        })),
                )
            })
            .children(diff.map(|d| pad(div()).child(d)))
            .when_some(note, |el, note| {
                el.child(
                    pad(div())
                        .pt(theme::SPACE_8)
                        .text_color(theme::TEXT_2)
                        .child(note),
                )
            })
            .when_some(
                approval
                    .grant_scope
                    .clone()
                    .filter(|s| s.contains(' ') && approval.grantable),
                |el, scope| {
                    el.child(
                        pad(div())
                            .pt(theme::SPACE_8)
                            .text_caption()
                            .child(format!("Allow for session covers {scope}")),
                    )
                },
            )
            .when(card.show_input, |el| {
                el.child(
                    pad(ui::v_flex())
                        .pt(theme::SPACE_10)
                        .gap(theme::SPACE_8)
                        .child(
                            div()
                                .id(SharedString::from(format!("input-{id}")))
                                .max_h(px(180.))
                                .overflow_y_scroll()
                                .px(theme::SPACE_10)
                                .py(theme::SPACE_6)
                                .rounded(theme::RADIUS)
                                .border_1()
                                .border_color(theme::BORDER)
                                .bg(theme::BG)
                                .text_mono()
                                .text_color(theme::TEXT_2)
                                .child(card.pretty.clone()),
                        )
                        .child(Input::new(&card.reason).small()),
                )
            })
            .child(
                pad(ui::h_flex())
                    .py(theme::SPACE_12)
                    .gap(theme::SPACE_8)
                    .child(
                        div()
                            .id(SharedString::from(format!("toggle-{id}")))
                            .text_color(theme::TEXT_2)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::TEXT))
                            .child(if card.show_input {
                                "Hide details"
                            } else {
                                "Details"
                            })
                            .on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.toggle_input(&toggle_id, cx)
                                }),
                            ),
                    )
                    .child(div().flex_1())
                    .when(approval.grantable, |el| {
                        el.child(
                            Button::new(SharedString::from(format!("session-{id}")))
                                .ghost()
                                .label(session_label(approval.grant_scope.as_deref()))
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.respond(
                                        &session_id,
                                        ApprovalDecision::AllowSession,
                                        window,
                                        cx,
                                    );
                                })),
                        )
                    })
                    .child(
                        Button::new(SharedString::from(format!("deny-{id}")))
                            .outline()
                            .label(if confirm { "Decline" } else { "Deny" })
                            .when_some(deny_keys, |b, keys| b.child(kbd(keys)))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.respond(&deny_id, ApprovalDecision::Deny, window, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("once-{id}")))
                            .primary()
                            .label(if confirm { "Confirm" } else { "Allow once" })
                            .when_some(allow_keys, |b, keys| b.child(kbd_on_accent(keys)))
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.respond(&allow_id, ApprovalDecision::AllowOnce, window, cx);
                            })),
                    ),
            )
    }
}

/// The card's sentence: [`summary_spans`] as text runs.
fn sentence(summary: &str, window: &Window) -> StyledText {
    let base = gpui::Font {
        family: theme::FONT_FAMILY.into(),
        ..window.text_style().font()
    };
    let mono = gpui::Font {
        family: theme::MONO_FONT_FAMILY.into(),
        ..base.clone()
    };
    let mut text = String::new();
    let mut runs = Vec::new();
    for (piece, kind) in summary_spans(summary) {
        text.push_str(&piece);
        let (font, color) = match kind {
            SpanKind::Plain => (base.clone(), theme::TEXT.hsla()),
            SpanKind::Mono => (mono.clone(), theme::TEXT.hsla()),
            SpanKind::Danger => (
                gpui::Font {
                    weight: theme::WEIGHT_MEDIUM,
                    ..base.clone()
                },
                theme::DANGER.hsla(),
            ),
        };
        runs.push(TextRun {
            len: piece.len(),
            font,
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
    }
    StyledText::new(text).with_runs(runs)
}

impl Render for ApprovalStack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = now_ms();
        let total = self.pending.items.len();
        let shown = if self.expanded { total } else { total.min(1) };
        let cards: Vec<AnyElement> = self
            .pending
            .items
            .iter()
            .take(shown)
            .filter_map(|a| {
                let card = self.cards.get(&a.approval_id)?;
                Some(
                    self.render_card(a, card, now, window, cx)
                        .into_any_element(),
                )
            })
            .collect();
        let more = total.saturating_sub(shown);
        let fold = (total > 1).then(|| {
            let label = if more > 0 {
                format!(
                    "+ {more} more {}",
                    if more == 1 { "approval" } else { "approvals" }
                )
            } else {
                "Show only the oldest".to_owned()
            };
            ui::h_flex()
                .id("approvals-fold")
                .flex_none()
                .h(theme::CONTROL_H_SM)
                .px(theme::SPACE_10)
                .gap(theme::SPACE_6)
                .rounded(theme::RADIUS)
                .border_1()
                .border_color(theme::ACCENT_SOFT_BORDER)
                .bg(theme::ACCENT_SOFT_BG)
                .text_color(theme::ACCENT)
                .text_body()
                .shadow_md()
                .cursor_pointer()
                .hover(|s| s.border_color(theme::ACCENT))
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| {
                    let expanded = !this.expanded;
                    this.set_expanded(expanded, cx);
                }))
        });
        ui::v_flex()
            .id("approval-stack")
            .max_h(self.max_height)
            .overflow_y_scroll()
            .gap(theme::SPACE_8)
            .children(cards)
            .children(fold)
    }
}

/// The "allow for session" button's label: what the grant covers.
/// `Allow docs.rs for session` for a short scope (a host); a long one (a
/// scope with conditions) is spelled out under the summary instead.
fn session_label(scope: Option<&str>) -> SharedString {
    match scope {
        Some(scope) if !scope.contains(' ') => format!("Allow {scope} for session").into(),
        _ => "Allow for session".into(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn approval(id: &str, created_ms: u64) -> PendingApproval {
        PendingApproval {
            approval_id: id.into(),
            caller: Caller::Mcp {
                client: "claude-code".into(),
            },
            action: "request.send".into(),
            summary: "Send GET /users".into(),
            input: json!({}),
            created_ms,
            expires_ms: created_ms + 600_000,
            grantable: true,
            grant_scope: None,
            context: None,
            invocation_id: None,
        }
    }

    #[test]
    fn session_button_names_its_scope() {
        assert_eq!(session_label(None), "Allow for session");
        assert_eq!(session_label(Some("docs.rs")), "Allow docs.rs for session");
        assert_eq!(
            session_label(Some("write requests to api.example.com in prod")),
            "Allow for session"
        );
    }

    #[test]
    fn summary_marks_identifiers_and_prod() {
        use SpanKind::{Danger, Mono, Plain};
        let spans = summary_spans("Apply configmap/feature-flags in shop on prod.");
        assert_eq!(
            spans,
            [
                ("Apply ".to_owned(), Plain),
                ("configmap/feature-flags".to_owned(), Mono),
                (" in shop on ".to_owned(), Plain),
                ("prod".to_owned(), Danger),
                (".".to_owned(), Plain),
            ]
        );
        let spans = summary_spans("Run `select 1` (on api.example.com), PRODUCTION");
        assert_eq!(
            spans,
            [
                ("Run ".to_owned(), Plain),
                ("select 1".to_owned(), Mono),
                (" (on ".to_owned(), Plain),
                ("api.example.com".to_owned(), Mono),
                ("), ".to_owned(), Plain),
                ("PRODUCTION".to_owned(), Danger),
            ]
        );
        // Plain words, a sentence's full stop and "e.g" stay plain enough.
        assert_eq!(
            summary_spans("Send GET /users"),
            [("Send GET /users".to_owned(), Plain)]
        );
        let joined: String = summary_spans("a b  c").into_iter().map(|s| s.0).collect();
        assert_eq!(joined, "a b  c");
    }

    #[test]
    fn countdown_formats_minutes_and_seconds() {
        assert_eq!(countdown(600_000, 0), "10:00");
        assert_eq!(countdown(5_500, 0), "0:06");
        assert_eq!(countdown(1_000, 1_000), "expired");
    }

    #[test]
    fn caller_labels_name_the_session_or_client() {
        let titles = HashMap::from([("abc".to_owned(), "Make a request".to_owned())]);
        let agent = Caller::Agent {
            session: "abc".into(),
        };
        assert_eq!(caller_label(&agent, &titles), "Agent · Make a request");
        let other = Caller::Agent {
            session: "0123456789".into(),
        };
        assert_eq!(caller_label(&other, &titles), "Agent · session 01234567");
        let mcp = Caller::Mcp {
            client: "cursor".into(),
        };
        assert_eq!(caller_label(&mcp, &titles), "MCP client · cursor");
    }

    #[test]
    fn pending_dedups_and_syncs() {
        let mut p = Pending::default();
        assert!(p.add(approval("a", 1)));
        assert!(!p.add(approval("a", 1)));
        assert!(p.add(approval("b", 2)));
        let (gone, new) = p.sync(vec![approval("c", 3), approval("b", 2)]);
        assert_eq!(gone, ["a"]);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].approval_id, "c");
        let ids: Vec<_> = p.items.iter().map(|a| a.approval_id.as_str()).collect();
        assert_eq!(ids, ["b", "c"]);
        assert!(p.remove("b").is_some());
        assert!(p.remove("b").is_none());
    }
}
