//! Process host mode: whether this process runs in a headless CLI/daemon host
//! (no desktop app UI) or as part of the Waylode desktop application bundle.
//!
//! Defaults to headless (`true`) so standalone `waylode-core` and `waylode-cli`
//! builds direct trust prompts to `waylode-mcp trust` and report
//! `no_desktop_on_host` when no desktop owner answers a kickoff. Desktop app
//! entrypoints (`src-tauri`) call [`set_desktop_mode`] at startup so refusal
//! messages point at the Waylode desktop UI instead.

use std::sync::atomic::{AtomicBool, Ordering};

static HEADLESS: AtomicBool = AtomicBool::new(true);

/// Returns `true` when this process is running in headless mode (no desktop app).
pub fn is_headless() -> bool {
    HEADLESS.load(Ordering::Relaxed)
}

/// Marks this process as running inside the Waylode desktop application bundle.
pub fn set_desktop_mode() {
    HEADLESS.store(false, Ordering::Relaxed);
}

/// Explicitly sets whether this process is headless. Intended for tests.
pub fn set_headless(headless: bool) {
    HEADLESS.store(headless, Ordering::Relaxed);
}
