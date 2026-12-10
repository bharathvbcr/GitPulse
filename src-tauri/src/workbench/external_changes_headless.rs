//! `external_changes` without a window (`--no-default-features`, spec 004 T-25).
//!
//! The real module polls the app window's state and refreshes it when files move
//! under it. A headless process has no window and starts no such loop, so there is
//! nothing to wake when the store shuts down.

/// Nothing waits on a window here.
pub(crate) fn wake() {}

/// A headless build has no main window on screen.
pub(crate) fn is_main_window_on_screen() -> bool {
    false
}
