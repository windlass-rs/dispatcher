//! The main-plus-inspector split: the page on the left, the inspector on
//! the right, resizable by the hairline between them.

use gpui::{IntoElement, ParentElement as _, Pixels, px};

use super::{h_resizable, resizable_panel};

/// `main` and `inspector` side by side; the inspector starts `width` wide
/// and can be dragged between 320 and 760 px. `id` must be unique in the
/// window (it keys the sizes).
pub fn inspector_split(
    id: impl Into<gpui::ElementId>,
    main: impl IntoElement,
    inspector: impl IntoElement,
    width: Pixels,
) -> impl IntoElement {
    h_resizable(id).child(resizable_panel().child(main)).child(
        resizable_panel()
            .size(width)
            .size_range(px(320.)..px(760.))
            .child(inspector),
    )
}
