//! GPUI actions and their default keybindings. These are UI commands;
//! everything they change goes through Capstan's registry actions.

use gpui::{App, KeyBinding, actions};
pub use windlass_ui::approvals::{APPROVAL_CONTEXT, AllowOnce, DenyApproval};

/// The key context of the main window's root element.
pub const APP_CONTEXT: &str = "CapstanApp";

actions!(
    capstan,
    [
        /// Opens the context picker.
        PickContext,
        /// Opens the namespace picker.
        PickNamespace,
        /// Re-reads the table (and the object shown).
        Refresh,
        /// Turns the table's auto-refresh on or off.
        ToggleAutoRefresh,
        /// Shows the resource browser.
        ShowResources,
        /// Shows the apply panel (paste a manifest, dry-run, apply).
        ShowApply,
        /// Shows the port forwards.
        ShowForwards,
        OpenCommandPalette,
        /// Closes the inspector (the picked object or forward).
        CloseInspector,
        /// Focuses the oldest approval card.
        FocusApprovals,
        OpenSettings,
        Quit,
    ]
);

#[cfg(target_os = "macos")]
macro_rules! primary {
    ($key:literal) => {
        concat!("cmd-", $key)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! primary {
    ($key:literal) => {
        concat!("ctrl-", $key)
    };
}

pub fn bindings() -> Vec<KeyBinding> {
    let ctx = Some(APP_CONTEXT);
    let card = Some(APPROVAL_CONTEXT);
    vec![
        // A card's context is nested inside the app's: these win while a
        // card is focused.
        KeyBinding::new(primary!("enter"), AllowOnce, card),
        KeyBinding::new(primary!("backspace"), DenyApproval, card),
        KeyBinding::new(primary!("shift-k"), PickContext, ctx),
        KeyBinding::new(primary!("shift-n"), PickNamespace, ctx),
        KeyBinding::new(primary!("r"), Refresh, ctx),
        KeyBinding::new("escape", CloseInspector, ctx),
        KeyBinding::new(primary!("1"), ShowResources, ctx),
        KeyBinding::new(primary!("2"), ShowApply, ctx),
        KeyBinding::new(primary!("3"), ShowForwards, ctx),
        KeyBinding::new(primary!("k"), OpenCommandPalette, ctx),
        KeyBinding::new(primary!("shift-p"), OpenCommandPalette, ctx),
        KeyBinding::new(primary!(","), OpenSettings, None),
        KeyBinding::new(primary!("q"), Quit, None),
    ]
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}
