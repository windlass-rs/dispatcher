//! A read-only code view: Geist Mono 12/20, highlighted with the syntax
//! tokens (keys [`SYNTAX_KEY`](theme::SYNTAX_KEY), strings
//! [`SYNTAX_STRING`](theme::SYNTAX_STRING), comments
//! [`SYNTAX_COMMENT`](theme::SYNTAX_COMMENT), the rest
//! [`SYNTAX_PLAIN`](theme::SYNTAX_PLAIN)), optional line numbers and a
//! copy button (in a column of its own at the right, so it never covers
//! the first line). [`CodeView::diff`] draws a unified diff in the same frame.
//!
//! The highlighting is a small line tokenizer ([`tokenize`], pure and
//! tested) for the languages a shell shows: JSON, YAML, SQL and plain
//! text. Four colors don't need a grammar, and it keeps the view off the
//! widget library's editor.

use std::{ops::Range, time::Duration};

use gpui::{
    AnyElement, App, ClipboardItem, ElementId, HighlightStyle, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledText, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    diff, theme,
    ui::{Icon, IconName},
};

/// The most lines drawn; the rest is summed up in a last line.
pub const MAX_LINES: usize = 5000;

/// The line height of code, in px.
pub const LINE_HEIGHT: Pixels = px(20.);

/// What the text is, for highlighting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Language {
    #[default]
    Plain,
    Json,
    Yaml,
    Sql,
}

impl Language {
    /// The language a name or file extension stands for (`json`, `yaml`,
    /// `yml`, `sql`, any case); anything else is plain text.
    pub fn from_name(name: &str) -> Self {
        match name.trim_start_matches('.').to_ascii_lowercase().as_str() {
            "json" | "jsonl" | "json5" => Language::Json,
            "yaml" | "yml" => Language::Yaml,
            "sql" | "psql" | "pgsql" | "sqlite" => Language::Sql,
            _ => Language::Plain,
        }
    }
}

/// What a highlighted run is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TokenKind {
    /// Keys and keywords.
    Key,
    String,
    Comment,
}

impl TokenKind {
    fn color(self) -> theme::Hex {
        match self {
            TokenKind::Key => theme::SYNTAX_KEY,
            TokenKind::String => theme::SYNTAX_STRING,
            TokenKind::Comment => theme::SYNTAX_COMMENT,
        }
    }
}

/// A highlighted run of one line: a byte range and its kind. The bytes
/// between runs are plain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub range: Range<usize>,
    pub kind: TokenKind,
}

fn token(range: Range<usize>, kind: TokenKind) -> Token {
    Token { range, kind }
}

/// `text`'s lines, each with its highlighted runs.
pub fn tokenize(language: Language, text: &str) -> Vec<Vec<Token>> {
    let mut in_block_comment = false;
    text.lines()
        .map(|line| match language {
            Language::Plain => Vec::new(),
            Language::Json => json_line(line),
            Language::Yaml => yaml_line(line),
            Language::Sql => sql_line(line, &mut in_block_comment),
        })
        .collect()
}

/// The end (exclusive) of a string opened by `quote` at `start`: past the
/// closing quote, or the line's end. `\` escapes when `backslash`; a
/// doubled quote escapes when not (SQL, YAML single quotes).
fn string_end(line: &str, start: usize, quote: u8, backslash: bool) -> usize {
    let bytes = line.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if backslash => i += 2,
            b if b == quote => {
                if !backslash && bytes.get(i + 1) == Some(&quote) {
                    i += 2;
                } else {
                    return i + 1;
                }
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

fn json_line(line: &str) -> Vec<Token> {
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let end = string_end(line, i, b'"', true);
            let after = line[end..].trim_start();
            let kind = if after.starts_with(':') {
                TokenKind::Key
            } else {
                TokenKind::String
            };
            tokens.push(token(i..end, kind));
            i = end;
        } else {
            i += 1;
        }
    }
    tokens
}

/// Where a YAML comment starts: a `#` at the start or after whitespace,
/// outside quotes.
fn yaml_comment(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            q @ (b'"' | b'\'') if i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b':' | b'-') => {
                i = string_end(line, i, q, q == b'"');
            }
            b'#' if i == 0 || matches!(bytes[i - 1], b' ' | b'\t') => return Some(i),
            _ => i += 1,
        }
    }
    None
}

/// A YAML scalar that reads as a value of its own type, not a string.
fn yaml_literal(value: &str) -> bool {
    matches!(
        value,
        "true" | "false" | "True" | "False" | "yes" | "no" | "null" | "Null" | "~"
    ) || value.parse::<f64>().is_ok()
        || value.starts_with(['|', '>', '&', '*', '!', '{', '[', '%'])
}

fn yaml_line(line: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let comment = yaml_comment(line);
    let code_end = comment.unwrap_or(line.len());
    // Past the indentation and any `- ` list markers.
    let mut start = 0;
    loop {
        let rest = &line[start..code_end];
        let trimmed = rest.trim_start();
        start += rest.len() - trimmed.len();
        if trimmed.starts_with("- ") || trimmed == "-" {
            start += 1;
        } else {
            break;
        }
    }
    let code = &line[start..code_end];
    if code.starts_with("---") || code.starts_with("...") {
        if let Some(c) = comment {
            tokens.push(token(c..line.len(), TokenKind::Comment));
        }
        return tokens;
    }
    // The key: up to a `:` followed by a space or the end, outside quotes.
    let bytes = code.as_bytes();
    let mut colon = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            q @ (b'"' | b'\'') if i == 0 => i = string_end(code, i, q, q == b'"'),
            b':' if i + 1 == bytes.len() || bytes[i + 1] == b' ' => {
                colon = Some(i);
                break;
            }
            _ => i += 1,
        }
    }
    let value_start = match colon {
        Some(c) => {
            let key = code[..c].trim_end();
            if !key.is_empty() {
                tokens.push(token(start..start + key.len(), TokenKind::Key));
            }
            start + c + 1
        }
        None => start,
    };
    let raw = &line[value_start..code_end];
    let value = raw.trim();
    if !value.is_empty() && !yaml_literal(value) {
        let from = value_start + (raw.len() - raw.trim_start().len());
        let to = if value.starts_with(['"', '\'']) {
            let q = value.as_bytes()[0];
            string_end(line, from, q, q == b'"').min(code_end)
        } else {
            from + value.len()
        };
        tokens.push(token(from..to, TokenKind::String));
    }
    if let Some(c) = comment {
        tokens.push(token(c..line.len(), TokenKind::Comment));
    }
    tokens
}

const SQL_KEYWORDS: &[&str] = &[
    "ADD",
    "ALL",
    "ALTER",
    "AND",
    "AS",
    "ASC",
    "BEGIN",
    "BETWEEN",
    "BY",
    "CASE",
    "CAST",
    "CHECK",
    "COLUMN",
    "COMMIT",
    "CONSTRAINT",
    "CREATE",
    "CROSS",
    "DEFAULT",
    "DELETE",
    "DESC",
    "DISTINCT",
    "DROP",
    "ELSE",
    "END",
    "EXISTS",
    "EXPLAIN",
    "FALSE",
    "FOREIGN",
    "FROM",
    "FULL",
    "GROUP",
    "HAVING",
    "IF",
    "IN",
    "INDEX",
    "INNER",
    "INSERT",
    "INTO",
    "IS",
    "JOIN",
    "KEY",
    "LEFT",
    "LIKE",
    "LIMIT",
    "NOT",
    "NULL",
    "OFFSET",
    "ON",
    "OR",
    "ORDER",
    "OUTER",
    "PRIMARY",
    "REFERENCES",
    "RETURNING",
    "RIGHT",
    "ROLLBACK",
    "SELECT",
    "SET",
    "TABLE",
    "THEN",
    "TRUE",
    "UNION",
    "UNIQUE",
    "UPDATE",
    "USING",
    "VALUES",
    "VIEW",
    "WHEN",
    "WHERE",
    "WITH",
];

fn sql_line(line: &str, in_block_comment: &mut bool) -> Vec<Token> {
    let bytes = line.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if *in_block_comment {
            let end = line[i..].find("*/").map_or(bytes.len(), |e| {
                *in_block_comment = false;
                i + e + 2
            });
            tokens.push(token(i..end, TokenKind::Comment));
            i = end;
            continue;
        }
        match bytes[i] {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                tokens.push(token(i..bytes.len(), TokenKind::Comment));
                break;
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                let end = line[i + 2..].find("*/").map_or_else(
                    || {
                        *in_block_comment = true;
                        bytes.len()
                    },
                    |e| i + 2 + e + 2,
                );
                tokens.push(token(i..end, TokenKind::Comment));
                i = end;
            }
            b'\'' => {
                let end = string_end(line, i, b'\'', false);
                tokens.push(token(i..end, TokenKind::String));
                i = end;
            }
            b'"' => i = string_end(line, i, b'"', false),
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let end = line[i..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                    .map_or(bytes.len(), |e| i + e);
                let word = line[i..end].to_ascii_uppercase();
                if SQL_KEYWORDS.binary_search(&word.as_str()).is_ok() {
                    tokens.push(token(i..end, TokenKind::Key));
                }
                i = end;
            }
            _ => i += 1,
        }
    }
    tokens
}

/// What the view draws: highlighted code or a diff.
#[derive(Clone)]
enum Body {
    Code(Language),
    Diff,
}

/// A read-only code view; see the module docs.
#[derive(Clone, IntoElement)]
pub struct CodeView {
    id: ElementId,
    text: SharedString,
    body: Body,
    line_numbers: bool,
    copy: bool,
    framed: bool,
    max_h: Option<Pixels>,
}

impl CodeView {
    /// `text`, plain. `id` must be unique in the window (it keys the
    /// scroll position and the copy button's state).
    pub fn new(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            body: Body::Code(Language::Plain),
            line_numbers: false,
            copy: true,
            framed: false,
            max_h: None,
        }
    }

    /// A unified diff ([`crate::diff`]) in the code view's frame.
    pub fn diff(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Self {
        Self {
            body: Body::Diff,
            ..Self::new(id, text)
        }
    }

    pub fn language(mut self, language: Language) -> Self {
        self.body = Body::Code(language);
        self
    }

    /// A gutter of line numbers (code only).
    pub fn line_numbers(mut self, on: bool) -> Self {
        self.line_numbers = on;
        self
    }

    /// The copy button at the top right, in a column of its own beside the
    /// text (on by default).
    pub fn copy_button(mut self, on: bool) -> Self {
        self.copy = on;
        self
    }

    /// A hairline box on the window's ground (inside a card); bare by
    /// default (an inspector's body).
    pub fn framed(mut self) -> Self {
        self.framed = true;
        self
    }

    /// Scrolls past this height; fills its parent by default.
    pub fn max_h(mut self, max_h: Pixels) -> Self {
        self.max_h = Some(max_h);
        self
    }
}

/// One line of code with its runs colored.
fn code_line(line: &str, tokens: &[Token]) -> AnyElement {
    if line.is_empty() {
        return div().child(" ").into_any_element();
    }
    let highlights: Vec<(Range<usize>, HighlightStyle)> = tokens
        .iter()
        .filter(|t| t.range.start < t.range.end && t.range.end <= line.len())
        .map(|t| {
            (
                t.range.clone(),
                HighlightStyle {
                    color: Some(t.kind.color().hsla()),
                    ..HighlightStyle::default()
                },
            )
        })
        .collect();
    div()
        .whitespace_nowrap()
        .child(StyledText::new(SharedString::from(line.to_owned())).with_highlights(highlights))
        .into_any_element()
}

/// The copy button: a quiet icon that turns into a check for a moment.
fn copy_button(
    id: &ElementId,
    text: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let copied = window.use_keyed_state(
        ElementId::from((id.clone(), SharedString::from("copied"))),
        cx,
        |_, _| false,
    );
    let done = *copied.read(cx);
    div()
        .id(ElementId::from((id.clone(), SharedString::from("copy"))))
        .flex_none()
        .size(px(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .border_1()
        .border_color(theme::BORDER)
        .bg(theme::SURFACE)
        .cursor_pointer()
        .text_color(if done { theme::SUCCESS } else { theme::TEXT_3 })
        .hover(|s| s.text_color(theme::TEXT).bg(theme::RAISED))
        .child(
            Icon::new(if done {
                IconName::Check
            } else {
                IconName::Copy
            })
            .size(px(13.)),
        )
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
            copied.update(cx, |c, cx| {
                *c = true;
                cx.notify();
            });
            let copied = copied.clone();
            let timer = cx.background_executor().timer(Duration::from_millis(1500));
            cx.spawn(async move |cx| {
                timer.await;
                copied.update(cx, |c, cx| {
                    *c = false;
                    cx.notify();
                });
            })
            .detach();
        })
        .into_any_element()
}

impl RenderOnce for CodeView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pad_x = if self.framed {
            theme::SPACE_10
        } else {
            theme::SPACE_20
        };
        let pad_y = if self.framed {
            theme::SPACE_6
        } else {
            theme::SPACE_16
        };
        let (gutter, rows): (Option<Vec<AnyElement>>, Vec<AnyElement>) = match self.body {
            Body::Diff => (
                None,
                diff::diff_rows(&self.text, pad_x)
                    .into_iter()
                    .map(IntoElement::into_any_element)
                    .collect(),
            ),
            Body::Code(language) => {
                let lines: Vec<&str> = self.text.lines().collect();
                let more = lines.len().saturating_sub(MAX_LINES);
                let tokens = tokenize(language, &self.text);
                let empty = Vec::new();
                let mut rows: Vec<AnyElement> = lines
                    .iter()
                    .take(MAX_LINES)
                    .enumerate()
                    .map(|(ix, line)| code_line(line, tokens.get(ix).unwrap_or(&empty)))
                    .collect();
                if more > 0 {
                    rows.push(
                        div()
                            .text_color(theme::TEXT_3)
                            .child(format!("… {more} more lines"))
                            .into_any_element(),
                    );
                }
                let gutter = self.line_numbers.then(|| {
                    (1..=lines.len().clamp(1, MAX_LINES))
                        .map(|n| div().child(n.to_string()).into_any_element())
                        .collect()
                });
                (gutter, rows)
            }
        };
        let is_diff = matches!(self.body, Body::Diff);
        let content = div()
            .flex()
            .min_w_full()
            .py(pad_y)
            .children(gutter.map(|numbers| {
                div()
                    .flex_none()
                    .pl(pad_x)
                    .pr(theme::SPACE_12)
                    .flex()
                    .flex_col()
                    .items_end()
                    .text_color(theme::BORDER_STRONG)
                    .children(numbers)
            }))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .when(!is_diff && !self.line_numbers, |el| el.pl(pad_x))
                    .when(!is_diff, |el| el.pr(pad_x))
                    .children(rows),
            );
        let copy = self
            .copy
            .then(|| copy_button(&self.id, self.text.clone(), window, cx))
            // Beside the scrolling text, not over it: a long first line
            // scrolls under nothing.
            .map(|button| {
                div()
                    .flex_none()
                    .pt(if self.framed {
                        theme::SPACE_4
                    } else {
                        theme::SPACE_8
                    })
                    .pr(if self.framed {
                        theme::SPACE_4
                    } else {
                        theme::SPACE_8
                    })
                    .child(button)
            });
        let scroll_id = ElementId::from((self.id.clone(), SharedString::from("scroll")));
        div()
            .id(self.id)
            .relative()
            .flex()
            .flex_col()
            .min_h(px(28.))
            .when_some(self.max_h, |el, h| el.max_h(h))
            .when(self.max_h.is_none(), |el| el.size_full())
            .when(self.framed, |el| {
                el.rounded(theme::RADIUS)
                    .border_1()
                    .border_color(theme::BORDER)
                    .bg(theme::BG)
            })
            .font_family(theme::MONO_FONT_FAMILY)
            .text_size(theme::TEXT_MONO)
            .line_height(LINE_HEIGHT)
            .text_color(theme::SYNTAX_PLAIN)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .id(scroll_id)
                            .flex_1()
                            .min_w_0()
                            .overflow_scroll()
                            .child(content),
                    )
                    .children(copy),
            )
    }
}

impl std::fmt::Debug for CodeView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CodeView")
            .field("id", &self.id)
            .field("text", &self.text)
            .field("line_numbers", &self.line_numbers)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runs(language: Language, text: &str) -> Vec<Vec<(String, TokenKind)>> {
        let lines: Vec<&str> = text.lines().collect();
        tokenize(language, text)
            .into_iter()
            .zip(lines)
            .map(|(tokens, line)| {
                tokens
                    .into_iter()
                    .map(|t| (line[t.range].to_owned(), t.kind))
                    .collect()
            })
            .collect()
    }

    use TokenKind::{Comment, Key, String as Str};

    #[test]
    fn languages_by_name() {
        assert_eq!(Language::from_name("YAML"), Language::Yaml);
        assert_eq!(Language::from_name(".yml"), Language::Yaml);
        assert_eq!(Language::from_name("json"), Language::Json);
        assert_eq!(Language::from_name("sql"), Language::Sql);
        assert_eq!(Language::from_name("toml"), Language::Plain);
        assert!(SQL_KEYWORDS.windows(2).all(|w| w[0] < w[1]), "sorted");
    }

    #[test]
    fn yaml_keys_strings_and_comments() {
        let text = "metadata:\n  name: web # the app\n  replicas: 2\n  - image: \"nginx:alpine\"\n  url: http://x#y\n---\n# all of it";
        assert_eq!(
            runs(Language::Yaml, text),
            vec![
                vec![("metadata".into(), Key)],
                vec![
                    ("name".into(), Key),
                    ("web".into(), Str),
                    ("# the app".into(), Comment)
                ],
                vec![("replicas".into(), Key)],
                vec![("image".into(), Key), ("\"nginx:alpine\"".into(), Str)],
                vec![("url".into(), Key), ("http://x#y".into(), Str)],
                vec![],
                vec![("# all of it".into(), Comment)],
            ]
        );
        assert_eq!(
            runs(Language::Yaml, "- plain item\n- 3"),
            vec![vec![("plain item".into(), Str)], vec![]]
        );
    }

    #[test]
    fn json_keys_and_strings() {
        assert_eq!(
            runs(Language::Json, r#"{ "a\"b": "x", "n": 1, "l": ["y"] }"#),
            vec![vec![
                (r#""a\"b""#.into(), Key),
                (r#""x""#.into(), Str),
                (r#""n""#.into(), Key),
                (r#""l""#.into(), Key),
                (r#""y""#.into(), Str),
            ]]
        );
    }

    #[test]
    fn sql_keywords_strings_and_comments() {
        let text = "select id, 'it''s' from \"Order\" -- note\n/* a\nb */ where x = 1";
        assert_eq!(
            runs(Language::Sql, text),
            vec![
                vec![
                    ("select".into(), Key),
                    ("'it''s'".into(), Str),
                    ("from".into(), Key),
                    ("-- note".into(), Comment),
                ],
                vec![("/* a".into(), Comment)],
                vec![("b */".into(), Comment), ("where".into(), Key)],
            ]
        );
        assert!(runs(Language::Plain, "select 1").iter().all(Vec::is_empty));
    }
}
