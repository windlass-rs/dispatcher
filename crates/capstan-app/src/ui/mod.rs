//! Capstan's widgets: the Windlass shell's [`windlass_ui::ui`], re-exported
//! whole. Capstan needs nothing of gpui-component beyond it; were it to,
//! the widget would go here, the only module of the app allowed to import
//! `gpui-component`.

pub use windlass_ui::ui::*;
