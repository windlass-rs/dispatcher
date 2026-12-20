//! What a pane shows when it has nothing to show: an [`EmptyState`] (one
//! sentence and the one action that fills it), a [`LoadingState`] (three
//! quiet dots and an optional caption) and an [`ErrorState`] (the error
//! and Retry). Tables, panes and first-run screens use them; never blank
//! striped rows or half a window of "Pick a row".

use std::{f32::consts::PI, rc::Rc, time::Duration};

use gpui::{
    Animation, AnimationExt as _, App, IntoElement, ParentElement as _, RenderOnce, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::{
    button::{primary_button, secondary_button},
    theme,
    ui::{Icon, IconName},
};

/// Called when a state's button is pressed.
pub type OnAction = Rc<dyn Fn(&mut Window, &mut App)>;

/// An empty pane: an optional icon, one sentence, one optional action.
#[derive(Clone, IntoElement)]
pub struct EmptyState {
    icon: Option<Icon>,
    message: SharedString,
    detail: Option<SharedString>,
    action: Option<(SharedString, OnAction)>,
    primary: bool,
}

impl EmptyState {
    /// An empty state saying `message` (one short sentence).
    pub fn new(message: impl Into<SharedString>) -> Self {
        Self {
            icon: None,
            message: message.into(),
            detail: None,
            action: None,
            primary: false,
        }
    }

    /// An icon above the sentence.
    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// A second, quieter line (a hint, a mono path).
    pub fn detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// The action that fills the pane: an outlined button.
    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.action = Some((label.into(), Rc::new(on_click)));
        self
    }

    /// Draws the action as the accent button (a first-run screen's one
    /// way forward).
    pub fn primary(mut self) -> Self {
        self.primary = true;
        self
    }
}

/// The centered column every state draws in.
fn frame() -> gpui::Div {
    div()
        .size_full()
        .min_h(px(120.))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::SPACE_12)
        .p(theme::SPACE_24)
        .text_size(theme::TEXT_BODY)
}

/// An icon in a quiet rounded square.
fn icon_tile(icon: Icon, color: theme::Hex) -> gpui::Div {
    div()
        .size(px(36.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS)
        .border_1()
        .border_color(theme::HAIRLINE)
        .bg(theme::SURFACE)
        .child(icon.size(px(16.)).text_color(color))
}

impl RenderOnce for EmptyState {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        frame()
            .children(self.icon.map(|icon| icon_tile(icon, theme::TEXT_3)))
            .child(
                div()
                    .max_w(px(360.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::SPACE_4)
                    .child(
                        div()
                            .text_color(theme::TEXT_2)
                            .text_center()
                            .child(self.message),
                    )
                    .children(self.detail.map(|d| {
                        div()
                            .text_center()
                            .font_family(theme::MONO_FONT_FAMILY)
                            .text_size(theme::TEXT_MONO)
                            .text_color(theme::TEXT_3)
                            .child(d)
                    })),
            )
            .children(self.action.map(|(label, on_click)| {
                let button = if self.primary {
                    primary_button("empty-action", label)
                } else {
                    secondary_button("empty-action", label)
                };
                button.on_click(move |_, window, cx| on_click(window, cx))
            }))
    }
}

/// A pane waiting for its data: three dots breathing, and an optional
/// caption ("Connecting to the daemon").
#[derive(Clone, Default, IntoElement)]
pub struct LoadingState {
    caption: Option<SharedString>,
}

impl LoadingState {
    pub fn new() -> Self {
        Self::default()
    }

    /// A mono caption under the dots.
    pub fn caption(mut self, caption: impl Into<SharedString>) -> Self {
        self.caption = Some(caption.into());
        self
    }
}

/// A dot's opacity at `delta` (0..1 over one cycle), `phase` later than
/// the first: a slow sine between 0.25 and 1.
pub(crate) fn breathe(delta: f32, phase: f32) -> f32 {
    let t = (delta - phase).rem_euclid(1.0);
    0.25 + 0.75 * (0.5 - 0.5 * (2.0 * PI * t).cos())
}

impl RenderOnce for LoadingState {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let dots = (0..3usize).map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let phase = i as f32 * 0.18;
            div()
                .size(px(6.))
                .rounded_full()
                .bg(theme::TEXT_3)
                .with_animation(
                    ("loading-dot", i),
                    Animation::new(Duration::from_millis(1200)).repeat(),
                    move |dot, delta| dot.opacity(breathe(delta, phase)),
                )
        });
        frame()
            .child(div().flex().gap(theme::SPACE_6).children(dots))
            .children(self.caption.map(|c| {
                div()
                    .font_family(theme::MONO_FONT_FAMILY)
                    .text_size(theme::TEXT_MONO)
                    .text_color(theme::TEXT_3)
                    .child(c)
            }))
    }
}

/// A pane whose data failed to load: the error and, when given, Retry.
#[derive(Clone, IntoElement)]
pub struct ErrorState {
    title: SharedString,
    message: SharedString,
    on_retry: Option<OnAction>,
}

impl ErrorState {
    /// `message` is the error as the action returned it.
    pub fn new(message: impl Into<SharedString>) -> Self {
        Self {
            title: "Couldn't load this".into(),
            message: message.into(),
            on_retry: None,
        }
    }

    /// The first line (default "Couldn't load this").
    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    /// Shows Retry, calling `on_retry`.
    pub fn on_retry(mut self, on_retry: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_retry = Some(Rc::new(on_retry));
        self
    }
}

impl RenderOnce for ErrorState {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        frame()
            .child(icon_tile(Icon::new(IconName::CircleAlert), theme::DANGER))
            .child(
                div()
                    .max_w(px(420.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(theme::SPACE_4)
                    .child(div().text_color(theme::TEXT).child(self.title))
                    .child(
                        div()
                            .text_center()
                            .font_family(theme::MONO_FONT_FAMILY)
                            .text_size(theme::TEXT_MONO)
                            .text_color(theme::DANGER_SOFT_TEXT)
                            .child(self.message),
                    ),
            )
            .children(self.on_retry.map(|on_retry| {
                secondary_button("error-retry", "Retry")
                    .on_click(move |_, window, cx| on_retry(window, cx))
            }))
    }
}

impl std::fmt::Debug for EmptyState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmptyState")
            .field("message", &self.message)
            .field("detail", &self.detail)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for LoadingState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoadingState")
            .field("caption", &self.caption)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for ErrorState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ErrorState")
            .field("title", &self.title)
            .field("message", &self.message)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::breathe;

    #[test]
    fn dots_breathe_in_turn() {
        assert!((breathe(0.0, 0.0) - 0.25).abs() < 1e-4);
        assert!((breathe(0.5, 0.0) - 1.0).abs() < 1e-4);
        assert!(breathe(0.5, 0.18) < 1.0, "a later dot lags");
        assert!((breathe(0.1, 0.3) - breathe(0.8, 0.0)).abs() < 1e-4);
    }
}
