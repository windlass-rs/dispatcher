//! The inspector: the right-side pane for the selected object. A mono
//! kind caption, the object's name (17 px) and a state chip; a row of
//! action buttons (the destructive one a danger outline:
//! [`danger_button`](crate::button::danger_button)); [`Tabs`] with the
//! accent underline; a scrolling body. [`Facts`] is the key/value list
//! its overview usually starts with.
//!
//! ```ignore
//! Inspector::new("inspector", "deployment", "web")
//!     .state(chip::state_chip(Tone::Success, "2/2 ready"))
//!     .action(button::secondary_button("scale", "Scale").on_click(..))
//!     .action(button::danger_button("delete", "Delete").on_click(..))
//!     .tabs(Tabs::new("inspector-tabs", ["Overview", "YAML", "Events"])
//!         .selected(self.tab)
//!         .on_select(cx.listener(|this, ix: &usize, _, cx| this.tab = *ix)))
//!     .child(Facts::new().fact("Namespace", "shop").fact("Image", "nginx:alpine"))
//! ```
//!
//! The pane draws no border or width: put it in
//! [`ui::inspector_split`](crate::ui::inspector_split) (resizable, with the
//! hairline) or give it a width and a left border yourself.

use std::rc::Rc;

use gpui::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::theme::{self, TextScale as _};

/// Called with the picked tab's index.
pub type OnTab = Rc<dyn Fn(&usize, &mut Window, &mut App)>;

/// A row of text tabs; the selected one is underlined in the accent.
#[derive(Clone, IntoElement)]
pub struct Tabs {
    id: ElementId,
    labels: Vec<SharedString>,
    selected: usize,
    on_select: Option<OnTab>,
}

impl Tabs {
    pub fn new(
        id: impl Into<ElementId>,
        labels: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        Self {
            id: id.into(),
            labels: labels.into_iter().map(Into::into).collect(),
            selected: 0,
            on_select: None,
        }
    }

    pub fn selected(mut self, ix: usize) -> Self {
        self.selected = ix;
        self
    }

    pub fn on_select(
        mut self,
        on_select: impl Fn(&usize, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(on_select));
        self
    }
}

impl RenderOnce for Tabs {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let tabs = self.labels.into_iter().enumerate().map(|(ix, label)| {
            let active = ix == self.selected;
            let on_select = self.on_select.clone();
            div()
                .id(ElementId::from((
                    self.id.clone(),
                    SharedString::from(format!("tab-{ix}")),
                )))
                .h(px(36.))
                .flex()
                .items_center()
                .border_b_2()
                .border_color(if active {
                    theme::ACCENT.hsla()
                } else {
                    gpui::transparent_black()
                })
                .font_weight(theme::WEIGHT_MEDIUM)
                .text_color(if active { theme::TEXT } else { theme::TEXT_3 })
                .cursor_pointer()
                .when(!active, |el| el.hover(|s| s.text_color(theme::TEXT_2)))
                .child(label)
                .when_some(on_select, |el, on_select| {
                    el.on_click(move |_, window, cx| on_select(&ix, window, cx))
                })
        });
        div()
            .flex()
            .flex_none()
            .gap(px(18.))
            .px(theme::SPACE_20)
            .border_b_1()
            .border_color(theme::HAIRLINE)
            .text_size(theme::TEXT_BODY)
            .children(tabs)
    }
}

/// A key/value list: labels in [`TEXT_3`](theme::TEXT_3), values in mono.
#[derive(Default, IntoElement)]
pub struct Facts {
    label_width: Option<gpui::Pixels>,
    facts: Vec<(SharedString, AnyElement)>,
}

impl Facts {
    pub fn new() -> Self {
        Self::default()
    }

    /// A fact with a text value (drawn in mono, wrapping).
    pub fn fact(mut self, label: impl Into<SharedString>, value: impl Into<SharedString>) -> Self {
        let value = div()
            .min_w_0()
            .text_mono()
            .text_color(theme::TEXT)
            .child(value.into())
            .into_any_element();
        self.facts.push((label.into(), value));
        self
    }

    /// A fact whose value is any element (a chip, a link).
    pub fn fact_element(mut self, label: impl Into<SharedString>, value: impl IntoElement) -> Self {
        self.facts.push((label.into(), value.into_any_element()));
        self
    }

    /// The label column's width (default 110 px).
    pub fn label_width(mut self, width: gpui::Pixels) -> Self {
        self.label_width = Some(width);
        self
    }
}

impl RenderOnce for Facts {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let width = self.label_width.unwrap_or(px(110.));
        div()
            .flex()
            .flex_col()
            .gap(px(9.))
            .text_size(theme::TEXT_BODY)
            .children(self.facts.into_iter().map(|(label, value)| {
                div()
                    .flex()
                    .items_start()
                    .gap(theme::SPACE_12)
                    .child(
                        div()
                            .flex_none()
                            .w(width)
                            .text_color(theme::TEXT_3)
                            .child(label),
                    )
                    .child(div().flex_1().min_w_0().child(value))
            }))
    }
}

/// The inspector pane; children are its body.
#[derive(IntoElement)]
pub struct Inspector {
    id: ElementId,
    kind: SharedString,
    name: SharedString,
    state: Option<AnyElement>,
    actions: Vec<AnyElement>,
    tabs: Option<Tabs>,
    body: Vec<AnyElement>,
    padded: bool,
}

impl Inspector {
    /// The inspector of a `kind` (a mono caption: "deployment", "request")
    /// named `name`. `id` keys the body's scroll position.
    pub fn new(
        id: impl Into<ElementId>,
        kind: impl Into<SharedString>,
        name: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            name: name.into(),
            state: None,
            actions: Vec::new(),
            tabs: None,
            body: Vec::new(),
            padded: true,
        }
    }

    /// The chip after the name ([`chip::state_chip`](crate::chip::state_chip)).
    pub fn state(mut self, chip: impl IntoElement) -> Self {
        self.state = Some(chip.into_any_element());
        self
    }

    /// A button in the action row ([`crate::button`]).
    pub fn action(mut self, button: impl IntoElement) -> Self {
        self.actions.push(button.into_any_element());
        self
    }

    pub fn tabs(mut self, tabs: Tabs) -> Self {
        self.tabs = Some(tabs);
        self
    }

    /// Draws the body edge to edge (a code view brings its own padding).
    pub fn flush(mut self) -> Self {
        self.padded = false;
        self
    }
}

impl ParentElement for Inspector {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.body.extend(elements);
    }
}

impl RenderOnce for Inspector {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let head = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(theme::SPACE_10)
            .pt(px(18.))
            .pb(theme::SPACE_12)
            .px(theme::SPACE_20)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_10)
                    .min_w_0()
                    .child(div().flex_none().text_caption().child(self.kind))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_title()
                            .text_color(theme::TEXT)
                            .child(self.name),
                    )
                    .children(self.state),
            )
            .when(!self.actions.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(theme::SPACE_6)
                        .children(self.actions),
                )
            });
        let body = div()
            .id(self.id)
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .when(self.padded, |el| {
                el.overflow_y_scroll()
                    .gap(px(18.))
                    .py(theme::SPACE_16)
                    .px(theme::SPACE_20)
            })
            .children(self.body);
        div()
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .text_size(theme::TEXT_BODY)
            .text_color(theme::TEXT)
            .child(head)
            .children(self.tabs)
            .child(body)
    }
}

impl std::fmt::Debug for Tabs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tabs")
            .field("id", &self.id)
            .field("labels", &self.labels)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Facts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Facts")
            .field("label_width", &self.label_width)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Inspector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inspector")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}
