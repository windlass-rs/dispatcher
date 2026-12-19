//! GPUI actions and their default keybindings. These are UI commands;
//! everything they change goes through Quarry's registry actions.

use gpui::{App, KeyBinding, actions};
pub use windlass_ui::approvals::{APPROVAL_CONTEXT, AllowOnce, DenyApproval};

/// The key context of the main window's root element.
pub const APP_CONTEXT: &str = "QuarryApp";

/// The key context of the results view.
pub const RESULTS_CONTEXT: &str = "QuarryResults";

actions!(
    quarry,
    [
        /// Runs the selection, or the statement under the cursor (`query.run`).
        RunStatement,
        /// Explains the statement under the cursor (`query.explain`).
        ExplainStatement,
        /// Saves the editor's SQL (`query.save`).
        SaveQuery,
        /// Asks for a workspace directory and adds it to the tree.
        OpenWorkspace,
        /// Re-reads the tree.
        Refresh,
        ToggleSidebar,
        OpenCommandPalette,
        /// Focuses the oldest approval card.
        FocusApprovals,
        OpenSettings,
        /// Copies the selected cell or row as TSV.
        CopySelection,
        /// Copies the selected cell or row as JSON.
        CopySelectionJson,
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
    let results = Some(RESULTS_CONTEXT);
    vec![
        // A card's context is nested inside the app's: these win while a
        // card is focused.
        KeyBinding::new(primary!("enter"), AllowOnce, card),
        KeyBinding::new(primary!("backspace"), DenyApproval, card),
        KeyBinding::new(primary!("c"), CopySelection, results),
        KeyBinding::new(primary!("shift-c"), CopySelectionJson, results),
        // In the editor, ⌘↵ arrives as the editor's submit event.
        KeyBinding::new(primary!("enter"), RunStatement, ctx),
        KeyBinding::new(primary!("e"), ExplainStatement, ctx),
        KeyBinding::new(primary!("s"), SaveQuery, ctx),
        KeyBinding::new(primary!("o"), OpenWorkspace, ctx),
        KeyBinding::new(primary!("r"), Refresh, ctx),
        KeyBinding::new(primary!("b"), ToggleSidebar, ctx),
        KeyBinding::new(primary!("k"), OpenCommandPalette, ctx),
        KeyBinding::new(primary!("shift-p"), OpenCommandPalette, ctx),
        KeyBinding::new(primary!(","), OpenSettings, None),
        KeyBinding::new(primary!("q"), Quit, None),
    ]
}

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys(bindings());
}
