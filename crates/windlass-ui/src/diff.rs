//! A unified diff, read-only: its lines classified (pure, [`lines`]) and
//! drawn ([`diff_view`]): additions on the soft success fill, removals on
//! the soft danger fill, headers and hunk lines in
//! [`TEXT_3`](crate::theme::TEXT_3), in Geist Mono 12/20, scrolling inside
//! a hairline box. Approval cards show one when the app's presenter has a
//! diff ([`ApprovalPresenter::diff`](crate::approvals::ApprovalPresenter::diff)),
//! and an app can put one anywhere (a dry run's result, a confirm
//! dialog: [`ui::open_diff_confirm_dialog`](crate::ui::open_diff_confirm_dialog)).
//! [`CodeView::diff`](crate::code::CodeView::diff) draws the same lines
//! with the code view's chrome (copy button, no box).
//!
//! The text is the app's own: the view escapes nothing and computes no
//! diff, so whatever masking the app did (Secret values, say) is what the
//! user sees.

use gpui::{
    App, Div, ElementId, InteractiveElement as _, ParentElement as _, Pixels, Stateful,
    StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::theme;

/// The most lines drawn; the rest is summed up in a last line.
pub const MAX_LINES: usize = 2000;

/// What a diff line is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    /// `--- a`, `+++ b`, `diff ...`, `index ...`.
    Header,
    /// `@@ -1,3 +1,4 @@`.
    Hunk,
    Added,
    Removed,
    Context,
    /// `\ No newline at end of file`, or the view's own "… more lines".
    Note,
}

/// One classified line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub text: String,
}

/// The old and new line counts of a hunk header (`@@ -1,3 +1,4 @@`; a
/// missing count is 1).
fn hunk_counts(line: &str) -> Option<(usize, usize)> {
    let mut parts = line.split_whitespace().skip(1);
    let count = |part: Option<&str>, sign: char| -> Option<usize> {
        let range = part?.strip_prefix(sign)?;
        match range.split_once(',') {
            Some((_, n)) => n.parse().ok(),
            None => Some(1),
        }
    };
    Some((count(parts.next(), '-')?, count(parts.next(), '+')?))
}

/// `text`'s lines, classified. Hunk headers say how many lines follow, so
/// a line starting with `---` or `+++` inside a hunk is a removal or an
/// addition, and the same line after it the next file's header (several
/// files in one text).
pub fn lines(text: &str) -> Vec<DiffLine> {
    // Old and new lines left in the current hunk.
    let (mut old, mut new) = (0usize, 0usize);
    text.lines()
        .map(|line| {
            let in_hunk = old > 0 || new > 0;
            let kind = if line.starts_with("@@") {
                (old, new) = hunk_counts(line).unwrap_or((usize::MAX, usize::MAX));
                DiffLineKind::Hunk
            } else if !in_hunk
                && ["--- ", "+++ ", "diff ", "index "]
                    .iter()
                    .any(|p| line.starts_with(p))
            {
                DiffLineKind::Header
            } else if line.starts_with('+') {
                new = new.saturating_sub(1);
                DiffLineKind::Added
            } else if line.starts_with('-') {
                old = old.saturating_sub(1);
                DiffLineKind::Removed
            } else if line.starts_with('\\') {
                DiffLineKind::Note
            } else {
                old = old.saturating_sub(1);
                new = new.saturating_sub(1);
                DiffLineKind::Context
            };
            DiffLine {
                kind,
                text: line.to_owned(),
            }
        })
        .collect()
}

/// Lines added and removed.
pub fn stats(text: &str) -> (usize, usize) {
    lines(text)
        .iter()
        .fold((0, 0), |(added, removed), line| match line.kind {
            DiffLineKind::Added => (added + 1, removed),
            DiffLineKind::Removed => (added, removed + 1),
            _ => (added, removed),
        })
}

/// One diff line, drawn: its fill and text color by kind, `pad` on each
/// side.
pub(crate) fn diff_row(line: DiffLine, pad: Pixels) -> Div {
    let row = div()
        .px(pad)
        .whitespace_nowrap()
        .child(if line.text.is_empty() {
            " ".to_owned()
        } else {
            line.text
        });
    match line.kind {
        DiffLineKind::Added => row
            .bg(theme::SUCCESS_SOFT_BG)
            .text_color(theme::SUCCESS_SOFT_TEXT),
        DiffLineKind::Removed => row
            .bg(theme::DANGER_SOFT_BG)
            .text_color(theme::DANGER_SOFT_TEXT),
        DiffLineKind::Hunk | DiffLineKind::Header | DiffLineKind::Note => {
            row.text_color(theme::TEXT_3)
        }
        DiffLineKind::Context => row.text_color(theme::SYNTAX_PLAIN),
    }
}

/// The drawn rows of `text`: at most [`MAX_LINES`], then a "more lines"
/// note; "No change" for an empty diff.
pub(crate) fn diff_rows(text: &str, pad: Pixels) -> Vec<Div> {
    if text.trim().is_empty() {
        return vec![div().px(pad).text_color(theme::TEXT_3).child("No change")];
    }
    let all = lines(text);
    let more = all.len().saturating_sub(MAX_LINES);
    let mut rows: Vec<Div> = all
        .into_iter()
        .take(MAX_LINES)
        .map(|line| diff_row(line, pad))
        .collect();
    if more > 0 {
        rows.push(
            div()
                .px(pad)
                .text_color(theme::TEXT_3)
                .child(format!("… {more} more lines")),
        );
    }
    rows
}

/// The diff, drawn in a scrolling box at most `max_height` tall. `id` must
/// be unique in the window (it keys the scroll position).
pub fn diff_view(
    id: impl Into<ElementId>,
    text: &str,
    max_height: Pixels,
    _cx: &App,
) -> Stateful<Div> {
    div()
        .id(id)
        .max_h(max_height)
        .min_h(px(24.))
        .overflow_scroll()
        .py(theme::SPACE_6)
        .rounded(theme::RADIUS)
        .border_1()
        .border_color(theme::BORDER)
        .bg(theme::BG)
        .font_family(theme::MONO_FONT_FAMILY)
        .text_size(theme::TEXT_MONO)
        .line_height(px(20.))
        .children(diff_rows(text, theme::SPACE_10))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two files; the first hunk removes a line that starts with `--`.
    const DIFF: &str = "--- live/configmap/cfg\n+++ applied/configmap/cfg\n@@ -1,4 +1,3 @@\n apiVersion: v1\n data:\n-  mode: fast\n--- not a header\n+  mode: slow\n\\ No newline at end of file\n--- live/svc/web\n+++ applied/svc/web\n@@ -2 +2 @@\n-a\n+b\n";

    #[test]
    fn classifies_lines() {
        use DiffLineKind::{Added, Context, Header, Hunk, Note, Removed};
        let kinds: Vec<DiffLineKind> = lines(DIFF).into_iter().map(|l| l.kind).collect();
        assert_eq!(
            kinds,
            [
                Header, Header, Hunk, Context, Context, Removed, Removed, Added, Note, Header,
                Header, Hunk, Removed, Added,
            ]
        );
        assert_eq!(stats(DIFF), (2, 3));
        assert_eq!(stats(""), (0, 0));
        assert_eq!(hunk_counts("@@ -1,4 +1,3 @@"), Some((4, 3)));
        assert_eq!(hunk_counts("@@ -2 +2 @@ fn x"), Some((1, 1)));
    }

    #[test]
    fn rows_are_capped() {
        let long: String = (0..MAX_LINES + 5).map(|i| format!("+{i}\n")).collect();
        assert_eq!(diff_rows(&long, px(0.)).len(), MAX_LINES + 1);
        assert_eq!(diff_rows("  \n", px(0.)).len(), 1, "No change");
    }
}
