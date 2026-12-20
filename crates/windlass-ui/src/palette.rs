//! The command palette: entries behind a fuzzy filter.
//!
//! The app gives the entries: usually every registry action
//! ([`PaletteEntry::action`]) plus a few UI-only commands of its own, which
//! agents can't call. `C` is the app's command type; the palette hands the
//! chosen entry back in [`PaletteChosen`].
//!
//! With an empty query the entries show under their group's heading
//! ([`PaletteEntry::group`]: UI commands under "Commands", actions under
//! "Actions" unless the app says otherwise), in the app's order; a query
//! ranks every match in one list, the matched letters drawn in the accent.
//! A row shows its key binding when it has one ([`PaletteEntry::shortcut`],
//! [`PaletteEntry::bound_to`]). Escape clears the query, then closes the
//! palette's dialog.
//!
//! The filtering, grouping and the input skeleton are pure functions; the
//! view only feeds them and renders gpui-component's `Command` list.

use std::ops::Range;

use gpui::{
    AppContext as _, Context, Entity, EventEmitter, HighlightStyle, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, StyledText, Window, div,
    prelude::FluentBuilder as _,
};
use serde_json::{Map, Value};
use windlass_core::{action::ActionSpec, text::effect_word};

use crate::{
    chip::kbd,
    theme::{self, TextScale as _},
    ui::{self, Command, CommandItem, CommandState, Sizable as _},
};

/// The heading of UI-only commands, unless the app picks another.
pub const COMMANDS_GROUP: &str = "Commands";
/// The heading of registry actions, unless the app picks another.
pub const ACTIONS_GROUP: &str = "Actions";

/// One palette row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteEntry<C> {
    pub title: String,
    /// The action id, shown next to the title and searched too; empty for
    /// a UI command.
    pub detail: String,
    /// "read", "write", "external" or "ui". Writes and external calls are
    /// marked on the row.
    pub effect: &'static str,
    /// The heading the entry shows under when the query is empty.
    pub group: String,
    /// The keys that run it without the palette (`⌘R`), drawn as key caps.
    pub shortcut: Option<String>,
    pub command: C,
}

impl<C> PaletteEntry<C> {
    /// The entry of a registry action: its title, id and side effect, under
    /// [`ACTIONS_GROUP`].
    pub fn action(spec: &ActionSpec, command: C) -> Self {
        Self {
            title: spec.title.clone(),
            detail: spec.id.to_string(),
            effect: effect_word(spec.side_effect),
            group: ACTIONS_GROUP.to_owned(),
            shortcut: None,
            command,
        }
    }

    /// A UI-only command (not a registry action), under
    /// [`COMMANDS_GROUP`].
    pub fn ui(title: impl Into<String>, command: C) -> Self {
        Self {
            title: title.into(),
            detail: String::new(),
            effect: "ui",
            group: COMMANDS_GROUP.to_owned(),
            shortcut: None,
            command,
        }
    }

    /// Shows the entry under `group` ("Navigation", say).
    #[must_use]
    pub fn group(mut self, group: impl Into<String>) -> Self {
        self.group = group.into();
        self
    }

    /// The keys that run it elsewhere, as the platform writes them (`⌘R`).
    #[must_use]
    pub fn shortcut(mut self, keys: impl Into<String>) -> Self {
        self.shortcut = Some(keys.into());
        self
    }

    /// The keys bound to `action` in `window`, if any
    /// ([`ui::binding_label`]).
    #[must_use]
    pub fn bound_to(mut self, action: &dyn gpui::Action, window: &Window) -> Self {
        if let Some(keys) = ui::binding_label(action, None, window) {
            self.shortcut = Some(keys);
        }
        self
    }
}

/// `text`'s characters, lowercased, each with its byte range in `text`.
fn lowered(text: &str) -> Vec<(char, Range<usize>)> {
    text.char_indices()
        .flat_map(|(ix, c)| {
            let range = ix..ix + c.len_utf8();
            c.to_lowercase().map(move |l| (l, range.clone()))
        })
        .collect()
}

/// Matches `query` against `text` as a case-insensitive subsequence: the
/// score and the byte ranges of `text` that matched, or `None` if some
/// query character is missing. See [`fuzzy_score`].
pub fn fuzzy_match(query: &str, text: &str) -> Option<(i64, Vec<Range<usize>>)> {
    let text = lowered(text);
    let mut score = 0i64;
    let mut pos = 0usize;
    let mut prev: Option<usize> = None;
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for q in query.chars().flat_map(char::to_lowercase) {
        if q.is_whitespace() {
            continue;
        }
        let found = text[pos..].iter().position(|(c, _)| *c == q)? + pos;
        score += 1;
        if prev.is_some_and(|p| p + 1 == found) {
            score += 5;
        }
        if found == 0 || !text[found - 1].0.is_alphanumeric() {
            score += 3;
        }
        // Earlier matches rank a little higher.
        score -= i64::try_from(found - pos).unwrap_or(i64::MAX).min(3);
        prev = Some(found);
        pos = found + 1;
        let range = text[found].1.clone();
        match ranges.last_mut() {
            Some(last) if last.end == range.start => last.end = range.end,
            Some(last) if *last == range => {}
            _ => ranges.push(range),
        }
    }
    Some((score, ranges))
}

/// Scores `text` against `query` as a case-insensitive subsequence match:
/// `None` if some query character is missing. Consecutive matches and
/// matches at word starts score higher. An empty query matches everything.
pub fn fuzzy_score(query: &str, text: &str) -> Option<i64> {
    fuzzy_match(query, text).map(|(score, _)| score)
}

/// Indices of the entries matching `query`, best first; ties keep their
/// order.
pub fn filter<C>(entries: &[PaletteEntry<C>], query: &str) -> Vec<usize> {
    let mut scored: Vec<(i64, usize)> = entries
        .iter()
        .enumerate()
        .filter_map(|(ix, e)| {
            let title = fuzzy_score(query, &e.title);
            let detail = fuzzy_score(query, &e.detail);
            title.max(detail).map(|score| (score, ix))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, ix)| ix).collect()
}

/// A run of rows under one heading.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteSection {
    /// `None`: a query's ranked results, shown without a heading.
    pub heading: Option<String>,
    /// Indices into the entries.
    pub entries: Vec<usize>,
}

/// What the palette shows for `query`: with an empty query, every entry
/// under its group, groups in the order they first appear; otherwise the
/// matches, best first, in one section without a heading. No empty
/// sections.
pub fn sections<C>(entries: &[PaletteEntry<C>], query: &str) -> Vec<PaletteSection> {
    if !query.trim().is_empty() {
        let found = filter(entries, query);
        return if found.is_empty() {
            Vec::new()
        } else {
            vec![PaletteSection {
                heading: None,
                entries: found,
            }]
        };
    }
    let mut out: Vec<PaletteSection> = Vec::new();
    for (ix, entry) in entries.iter().enumerate() {
        let heading = Some(entry.group.clone());
        match out.iter_mut().find(|s| s.heading == heading) {
            Some(section) => section.entries.push(ix),
            None => out.push(PaletteSection {
                heading,
                entries: vec![ix],
            }),
        }
    }
    out
}

/// An input inferred from what the app knows, and the required fields it
/// lacks.
#[derive(Clone, Debug, PartialEq)]
pub struct Inferred {
    pub input: Map<String, Value>,
    pub missing: Vec<String>,
}

/// The JSON the input dialog starts with: the inferred fields plus a
/// placeholder of the right type for every missing required field.
pub fn skeleton(schema: &Value, inferred: &Inferred) -> Value {
    let mut input = inferred.input.clone();
    for name in &inferred.missing {
        let ty = schema
            .pointer(&format!("/properties/{name}/type"))
            .map(|t| match t {
                // `["string", "null"]` and the like: the first non-null type.
                Value::Array(types) => types
                    .iter()
                    .filter_map(Value::as_str)
                    .find(|t| *t != "null")
                    .unwrap_or("null")
                    .to_owned(),
                other => other.as_str().unwrap_or("null").to_owned(),
            });
        let placeholder = match ty.as_deref() {
            Some("string") => Value::String(String::new()),
            Some("integer" | "number") => Value::from(0),
            Some("boolean") => Value::Bool(false),
            Some("array") => Value::Array(Vec::new()),
            Some("object") => Value::Object(Map::new()),
            _ => Value::Null,
        };
        input.insert(name.clone(), placeholder);
    }
    Value::Object(input)
}

/// Emitted when the user confirms an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteChosen<C>(pub PaletteEntry<C>);

pub struct Palette<C> {
    entries: Vec<PaletteEntry<C>>,
    query: String,
    sections: Vec<PaletteSection>,
    state: Entity<CommandState>,
}

impl<C: Clone + 'static> EventEmitter<PaletteChosen<C>> for Palette<C> {}

impl<C> std::fmt::Debug for Palette<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Palette")
            .field("entries", &self.entries.len())
            .field("query", &self.query)
            .finish_non_exhaustive()
    }
}

impl<C: Clone + 'static> Palette<C> {
    pub fn new(entries: Vec<PaletteEntry<C>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sections = sections(&entries, "");
        Self {
            entries,
            query: String::new(),
            sections,
            state: cx.new(|cx| CommandState::new(window, cx)),
        }
    }

    pub fn state(&self) -> &Entity<CommandState> {
        &self.state
    }

    /// What the palette shows now.
    pub fn shown(&self) -> &[PaletteSection] {
        &self.sections
    }

    fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        query.clone_into(&mut self.query);
        self.sections = sections(&self.entries, query);
        cx.notify();
    }

    /// The entry at a row of the list (section, row).
    fn entry_at(&self, section: usize, row: usize) -> Option<&PaletteEntry<C>> {
        let ix = *self.sections.get(section)?.entries.get(row)?;
        self.entries.get(ix)
    }

    fn item(entry: &PaletteEntry<C>, query: &str) -> CommandItem {
        let title: SharedString = entry.title.clone().into();
        let highlights: Vec<(Range<usize>, HighlightStyle)> = if query.trim().is_empty() {
            Vec::new()
        } else {
            fuzzy_match(query, &entry.title)
                .map(|(_, ranges)| ranges)
                .unwrap_or_default()
                .into_iter()
                .map(|r| {
                    (
                        r,
                        HighlightStyle {
                            color: Some(theme::ACCENT.hsla()),
                            ..HighlightStyle::default()
                        },
                    )
                })
                .collect()
        };
        let detail: SharedString = entry.detail.clone().into();
        let effect = matches!(entry.effect, "write" | "external").then_some(entry.effect);
        let shortcut = entry.shortcut.clone();
        CommandItem::new()
            .label(entry.title.clone())
            .child(move |_, _| {
                ui::h_flex()
                    .w_full()
                    .gap(theme::SPACE_8)
                    .text_body()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_color(theme::TEXT)
                            .child(
                                StyledText::new(title.clone()).with_highlights(highlights.clone()),
                            ),
                    )
                    .when(!detail.is_empty(), |el| {
                        el.child(div().text_caption().truncate().child(detail.clone()))
                    })
                    .when_some(effect, |el, effect| {
                        el.child(
                            div()
                                .px(theme::SPACE_6)
                                .rounded(theme::RADIUS_SM)
                                .bg(theme::RAISED)
                                .text_caption()
                                .text_color(theme::TEXT_2)
                                .child(effect),
                        )
                    })
                    .when_some(shortcut.clone(), |el, keys| el.child(kbd(keys)))
            })
    }
}

/// The hint row under the list.
fn footer() -> impl IntoElement {
    let hint = |keys: &'static str, what: &'static str| {
        ui::h_flex()
            .gap(theme::SPACE_6)
            .child(kbd(keys))
            .child(div().text_caption().child(what))
    };
    ui::h_flex()
        .w_full()
        .gap(theme::SPACE_16)
        .px(theme::SPACE_12)
        .py(theme::SPACE_8)
        .border_t_1()
        .border_color(theme::HAIRLINE)
        .child(hint("↑↓", "move"))
        .child(hint("↵", "run"))
        .child(hint("esc", "close"))
}

impl<C: Clone + 'static> Render for Palette<C> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.query.clone();
        let groups: Vec<ui::CommandGroup> = self
            .sections
            .iter()
            .map(|section| {
                let items = section
                    .entries
                    .iter()
                    .filter_map(|ix| self.entries.get(*ix))
                    .map(|entry| Self::item(entry, &query));
                let group = ui::CommandGroup::new().items(items);
                match &section.heading {
                    Some(heading) => group.label(heading.clone()),
                    None => group,
                }
            })
            .collect();
        let query_owner = cx.weak_entity();
        let confirm_owner = cx.weak_entity();
        let mut command = Command::new(&self.state)
            .large()
            .bordered(false)
            .filterable(false)
            .placeholder(crate::top_bar::SEARCH_PLACEHOLDER)
            .max_h(gpui::px(420.))
            .on_query(move |query, _, cx| {
                query_owner
                    .update(cx, |this, cx| this.set_query(query, cx))
                    .ok();
            })
            .on_confirm(move |ix, _, cx| {
                confirm_owner
                    .update(cx, |this, cx| {
                        let entry = this.entry_at(ix.section, ix.row).cloned();
                        if let Some(entry) = entry {
                            cx.emit(PaletteChosen(entry));
                        }
                    })
                    .ok();
            })
            .footer(|_, _, _| footer());
        for group in groups {
            command = command.group(group);
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(title: &str, detail: &str) -> PaletteEntry<String> {
        PaletteEntry {
            title: title.into(),
            detail: detail.into(),
            effect: "read",
            group: ACTIONS_GROUP.into(),
            shortcut: None,
            command: detail.into(),
        }
    }

    #[test]
    fn match_ranges_cover_the_matched_letters() {
        let (_, ranges) = fuzzy_match("srq", "Send Request").unwrap();
        assert_eq!(ranges, [0..1, 5..6, 7..8]);
        let (_, ranges) = fuzzy_match("req", "Send Request").unwrap();
        assert_eq!(ranges, vec![5..8]);
        // Multi-byte letters keep their byte ranges.
        let (_, ranges) = fuzzy_match("é", "Café").unwrap();
        assert_eq!(ranges, vec![3..5]);
        assert!(fuzzy_match("x", "Café").is_none());
    }

    #[test]
    fn ui_entries_have_no_id_badge() {
        let e = PaletteEntry::ui("Refresh", ());
        assert_eq!(e.detail, "");
        assert_eq!(e.group, COMMANDS_GROUP);
        let e = e.group("Navigation").shortcut("⌘R");
        assert_eq!(e.group, "Navigation");
        assert_eq!(e.shortcut.as_deref(), Some("⌘R"));
    }

    #[test]
    fn empty_query_groups_in_first_seen_order() {
        let entries = vec![
            PaletteEntry::ui("Refresh", "r".to_owned()),
            entry("Open Workspace", "workspace.open"),
            PaletteEntry::ui("Go to Pods", "p".to_owned()).group("Navigation"),
            PaletteEntry::ui("Settings", "s".to_owned()),
            entry("Send Request", "request.send"),
        ];
        let shown = sections(&entries, "");
        let got: Vec<(Option<&str>, &[usize])> = shown
            .iter()
            .map(|s| (s.heading.as_deref(), s.entries.as_slice()))
            .collect();
        assert_eq!(
            got,
            [
                (Some(COMMANDS_GROUP), &[0, 3][..]),
                (Some(ACTIONS_GROUP), &[1, 4][..]),
                (Some("Navigation"), &[2][..]),
            ]
        );
        // A query ranks everything in one unheaded list.
        let shown = sections(&entries, "send");
        assert_eq!(
            shown,
            [PaletteSection {
                heading: None,
                entries: vec![4]
            }]
        );
        assert!(sections(&entries, "zzz").is_empty());
    }

    #[test]
    fn fuzzy_matches_subsequences_case_insensitively() {
        assert!(fuzzy_score("sr", "Send Request").is_some());
        assert!(fuzzy_score("SEND", "send request").is_some());
        assert!(fuzzy_score("xyz", "Send Request").is_none());
        assert_eq!(fuzzy_score("", "anything"), Some(0));
        // Word starts and runs beat scattered letters.
        let start = fuzzy_score("req", "Send Request").unwrap_or_default();
        let scattered = fuzzy_score("req", "rope eq").unwrap_or_default();
        assert!(start > scattered, "{start} vs {scattered}");
    }

    #[test]
    fn filter_ranks_and_searches_ids() {
        let entries = vec![
            entry("Open Workspace", "workspace.open"),
            entry("Send Request", "request.send"),
            entry("Get Response", "response.get"),
        ];
        assert_eq!(filter(&entries, ""), [0, 1, 2]);
        assert_eq!(filter(&entries, "send"), [1]);
        assert_eq!(filter(&entries, "response.g"), [2]);
        assert_eq!(filter(&entries, "zzz"), Vec::<usize>::new());
        // "re" matches all three; the word-start match wins.
        assert_eq!(filter(&entries, "res").first(), Some(&2));
    }

    #[test]
    fn missing_fields_get_a_typed_skeleton() {
        let schema = json!({
            "type": "object",
            "properties": {
                "workspace": { "type": ["string", "null"] },
                "name": { "type": "string" },
                "count": { "type": "integer" },
                "patch": { "type": "object" },
            },
            "required": ["name", "count", "patch"],
        });
        let inferred = Inferred {
            input: json!({ "workspace": "acme" })
                .as_object()
                .cloned()
                .unwrap_or_default(),
            missing: vec!["name".into(), "count".into(), "patch".into()],
        };
        assert_eq!(
            skeleton(&schema, &inferred),
            json!({ "workspace": "acme", "name": "", "count": 0, "patch": {} })
        );
    }

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    #[gpui::test]
    fn escape_clears_the_query_then_closes(cx: &mut gpui::TestAppContext) {
        use crate::ui::WindowExt as _;

        cx.update(crate::ui::init);
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let blank = cx.new(|_| Blank);
            ui::Root::new(blank, window, cx)
        });
        let palette = cx.update(|window, cx| {
            let entries = vec![
                PaletteEntry::ui("Refresh", "r".to_owned()),
                entry("Send Request", "request.send"),
            ];
            let palette = cx.new(|cx| Palette::new(entries, window, cx));
            let focus = gpui::Focusable::focus_handle(palette.read(cx).state().read(cx), cx);
            ui::open_view_dialog(palette.clone().into(), focus, window, cx);
            palette
        });
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        cx.simulate_input("send");
        cx.run_until_parked();
        assert_eq!(palette.read_with(cx, |p, _| p.shown().len()), 1);
        // The first Escape clears the query, the second closes the dialog.
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(palette.read_with(cx, |p, _| p.shown().len()), 2);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }
}
