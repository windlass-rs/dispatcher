//! The left navigation: grouped sections under mono uppercase captions,
//! each item an icon, a label and a right-aligned mono count. The active
//! item sits on [`RAISED`](theme::RAISED), a hovered one on
//! [`HOVER`](theme::HOVER); items are 30 px.
//!
//! ```ignore
//! Nav::new("nav")
//!     .group(NavGroup::new("Workloads")
//!         .item(NavItem::new("pods", "Pods").icon(IconName::Box).count("3"))
//!         .item(NavItem::new("jobs", "Jobs").count("1").attention()))
//!     .active(self.page.id())
//!     .on_select(cx.listener(|this, id: &SharedString, _, cx| this.open(id, cx)))
//! ```
//!
//! The nav draws nothing but its items: the caller sets its width (232 px
//! in the reference layout) and the border next to it.

use std::rc::Rc;

use gpui::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};

use crate::{
    caption::uppercase,
    chip,
    theme::{self, TextScale as _},
    ui::{Icon, IconName},
};

/// Called with the picked item's id.
pub type OnSelect = Rc<dyn Fn(&SharedString, &mut Window, &mut App)>;

/// One item: an id the app knows it by, a label, and optionally an icon
/// and a count.
#[derive(Clone)]
pub struct NavItem {
    id: SharedString,
    label: SharedString,
    icon: Option<Icon>,
    count: Option<SharedString>,
    attention: bool,
}

impl NavItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            count: None,
            attention: false,
        }
    }

    pub fn icon(mut self, icon: impl Into<Icon>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    /// The right-aligned mono count (an empty string shows none).
    pub fn count(mut self, count: impl Into<SharedString>) -> Self {
        let count = count.into();
        self.count = (!count.is_empty()).then_some(count);
        self
    }

    /// Draws the count in the accent: something here needs a look.
    pub fn attention(mut self) -> Self {
        self.attention = true;
        self
    }
}

/// A titled section of items.
#[derive(Clone)]
pub struct NavGroup {
    title: Option<SharedString>,
    items: Vec<NavItem>,
    collapsible: bool,
}

impl NavGroup {
    /// A group under `title` (drawn uppercase).
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: Some(title.into()),
            items: Vec::new(),
            collapsible: false,
        }
    }

    /// A group with no caption (the top of the nav).
    pub fn untitled() -> Self {
        Self {
            title: None,
            items: Vec::new(),
            collapsible: false,
        }
    }

    pub fn item(mut self, item: NavItem) -> Self {
        self.items.push(item);
        self
    }

    pub fn items(mut self, items: impl IntoIterator<Item = NavItem>) -> Self {
        self.items.extend(items);
        self
    }

    /// A click on the caption folds the group (kept while the nav is drawn).
    pub fn collapsible(mut self) -> Self {
        self.collapsible = true;
        self
    }
}

/// The navigation column.
#[derive(IntoElement)]
pub struct Nav {
    id: ElementId,
    groups: Vec<NavGroup>,
    active: Option<SharedString>,
    on_select: Option<OnSelect>,
}

impl Nav {
    /// `id` must be unique in the window (it keys the scroll position and
    /// the folded groups).
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            groups: Vec::new(),
            active: None,
            on_select: None,
        }
    }

    pub fn group(mut self, group: NavGroup) -> Self {
        self.groups.push(group);
        self
    }

    /// The active item's id.
    pub fn active(mut self, id: impl Into<SharedString>) -> Self {
        self.active = Some(id.into());
        self
    }

    pub fn on_select(
        mut self,
        on_select: impl Fn(&SharedString, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Rc::new(on_select));
        self
    }
}

fn render_item(item: NavItem, active: bool, on_select: Option<OnSelect>) -> impl IntoElement {
    let id = item.id.clone();
    div()
        .id(ElementId::Name(format!("nav-{}", item.id).into()))
        .flex()
        .items_center()
        .gap(theme::SPACE_10)
        .h(px(30.))
        .px(theme::SPACE_8)
        .rounded(theme::RADIUS_SM)
        .cursor_pointer()
        .text_color(if active { theme::TEXT } else { theme::TEXT_2 })
        .when_else(
            active,
            |el| el.bg(theme::RAISED),
            |el| el.hover(|s| s.bg(theme::HOVER).text_color(theme::TEXT)),
        )
        .children(item.icon.map(|icon| {
            icon.size(px(15.)).flex_none().text_color(if active {
                theme::TEXT_2
            } else {
                theme::TEXT_3
            })
        }))
        .child(div().flex_1().min_w_0().truncate().child(item.label))
        .children(
            item.count
                .map(|count| chip::count(count, item.attention).text_caption()),
        )
        .when_some(on_select, |el, on_select| {
            el.on_click(move |_, window, cx| on_select(&id, window, cx))
        })
}

impl RenderOnce for Nav {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let groups = self.groups.into_iter().enumerate().map(|(ix, group)| {
            let folded = group.collapsible.then(|| {
                window.use_keyed_state(
                    ElementId::from((self.id.clone(), SharedString::from(format!("group-{ix}")))),
                    cx,
                    |_, _| false,
                )
            });
            let is_folded = folded.as_ref().is_some_and(|f| *f.read(cx));
            let caption = group.title.map(|title| {
                let row = div()
                    .id(ElementId::Name(format!("nav-group-{ix}").into()))
                    .flex()
                    .items_center()
                    .gap(theme::SPACE_4)
                    .px(theme::SPACE_8)
                    .pb(theme::SPACE_6)
                    .text_caption()
                    .child(uppercase(&title));
                match folded.clone() {
                    Some(state) => row
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme::TEXT_2))
                        .child(
                            Icon::new(if is_folded {
                                IconName::ChevronRight
                            } else {
                                IconName::ChevronDown
                            })
                            .size(px(11.)),
                        )
                        .on_click(move |_, _, cx| {
                            state.update(cx, |folded, cx| {
                                *folded = !*folded;
                                cx.notify();
                            });
                        }),
                    None => row,
                }
            });
            let active = self.active.clone();
            let on_select = self.on_select.clone();
            div()
                .flex()
                .flex_col()
                .gap(px(1.))
                .children(caption)
                .when(!is_folded, |el| {
                    el.children(group.items.into_iter().map(move |item| {
                        let is_active = active.as_ref() == Some(&item.id);
                        render_item(item, is_active, on_select.clone())
                    }))
                })
        });
        div()
            .id(self.id.clone())
            .size_full()
            .flex()
            .flex_col()
            .gap(px(18.))
            .py(px(14.))
            .px(theme::SPACE_10)
            .overflow_y_scroll()
            .text_size(theme::TEXT_BODY)
            .children(groups)
    }
}

impl std::fmt::Debug for NavItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NavItem")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("count", &self.count)
            .field("attention", &self.attention)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for NavGroup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NavGroup")
            .field("title", &self.title)
            .field("items", &self.items)
            .field("collapsible", &self.collapsible)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Nav {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Nav")
            .field("id", &self.id)
            .field("groups", &self.groups)
            .field("active", &self.active)
            .finish_non_exhaustive()
    }
}
