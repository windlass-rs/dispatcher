//! A page's header: its title (22 px), a mono subtitle (where it is, how
//! many objects, when it was refreshed) and a right-side slot for the
//! filter input and the primary action.
//!
//! ```ignore
//! PageHeader::new("Deployments")
//!     .subtitle("cluster / shop · 2 objects · refreshed 3s ago")
//!     .child(ui::Input::new(&self.filter).w(px(220.)))
//!     .child(button::primary_button("apply", "Apply manifest"))
//! ```

use gpui::{
    AnyElement, App, IntoElement, ParentElement, RenderOnce, SharedString, Styled as _, Window, div,
};

use crate::theme::{self, TextScale as _};

/// The header of a page; children go in its right-side slot.
#[derive(IntoElement)]
pub struct PageHeader {
    title: SharedString,
    subtitle: Option<SharedString>,
    leading: Option<AnyElement>,
    slot: Vec<AnyElement>,
}

impl PageHeader {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            leading: None,
            slot: Vec::new(),
        }
    }

    /// The mono line under the title.
    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    /// Something drawn right after the title, on its line (a PROD chip, a
    /// state chip).
    pub fn title_suffix(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(element.into_any_element());
        self
    }
}

impl ParentElement for PageHeader {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.slot.extend(elements);
    }
}

impl RenderOnce for PageHeader {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .flex()
            .flex_none()
            .items_end()
            .gap(theme::SPACE_12)
            .pt(theme::SPACE_20)
            .pb(theme::SPACE_16)
            .px(theme::SPACE_24)
            .text_size(theme::TEXT_BODY)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(theme::SPACE_4)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(theme::SPACE_10)
                            .child(
                                div()
                                    .text_page_title()
                                    .text_color(theme::TEXT)
                                    .truncate()
                                    .child(self.title),
                            )
                            .children(self.leading),
                    )
                    .children(self.subtitle.map(|s| {
                        div()
                            .text_mono()
                            .text_color(theme::TEXT_3)
                            .truncate()
                            .child(s)
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::SPACE_8)
                    .children(self.slot),
            )
    }
}

impl std::fmt::Debug for PageHeader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageHeader")
            .field("title", &self.title)
            .field("subtitle", &self.subtitle)
            .finish_non_exhaustive()
    }
}
