//! Trait and callback boundaries between `waylode-core` and `waylode-desktop`.
//!
//! Headless binaries (`waylode-mcp`, `waylode-hook`, `wayloded`, `waylode-ptyd`)
//! and `waylode-core` unit tests run with lightweight no-op defaults. The desktop
//! shell (`waylode-desktop`) registers concrete implementations during startup.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use serde_json::Value;

use crate::workbench::{WorkbenchError, WorkbenchState};

/// Desktop-shell lifecycle and UI callbacks invoked by core modules when running
/// inside the desktop app. All methods have safe no-op / fail-closed defaults for
/// headless execution.
pub trait DesktopHost: Send + Sync {
    /// Whether this process is running inside the desktop shell rather than as
    /// a standalone headless binary.
    fn is_desktop(&self) -> bool {
        true
    }

    /// Stops macOS single-instance launch handling during clean shutdown.
    fn on_launch_shutdown(&self) {}

    /// Updates the desktop mods safe-mode state when crash recovery trips.
    fn set_mods_safe_mode(&self, _enabled: bool, _reason: Option<String>) {}

    /// Asks the user for interactive native confirmation. Fail-closed (`false`)
    /// when no desktop window exists.
    fn confirm_native(&self, _title: &str, _message: &str) -> bool {
        false
    }

    /// Returns true when `exe` resides inside a macOS `.app` bundle.
    fn is_macos_app_bundle(&self, exe: &Path) -> bool {
        default_is_macos_app_bundle(exe)
    }
}

/// Default no-op host used by headless binaries and `waylode-core` tests.
pub struct HeadlessDesktopHost;

impl DesktopHost for HeadlessDesktopHost {
    fn is_desktop(&self) -> bool {
        false
    }
}

static DESKTOP_HOST: OnceLock<Arc<dyn DesktopHost>> = OnceLock::new();
static HEADLESS_HOST: HeadlessDesktopHost = HeadlessDesktopHost;

/// Registers the desktop shell's [`DesktopHost`] implementation. Called once
/// during `waylode-desktop::run()`.
pub fn install_desktop_host(host: Arc<dyn DesktopHost>) {
    let _ = DESKTOP_HOST.set(host);
}

/// Returns the active [`DesktopHost`] (or [`HeadlessDesktopHost`] when none was
/// installed).
pub fn desktop_host() -> &'static dyn DesktopHost {
    DESKTOP_HOST
        .get()
        .map(Arc::as_ref)
        .unwrap_or(&HEADLESS_HOST)
}

/// Pure path check for macOS `.app` bundle ancestry (no AppKit dependency).
pub fn default_is_macos_app_bundle(exe: &Path) -> bool {
    exe.ancestors().any(|ancestor| {
        ancestor
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("app"))
    })
}

/// Bridge for native desktop notifications inside [`WorkbenchState`].
///
/// `waylode-desktop` implements this with its Tauri notification coordinator;
/// headless processes leave it unset and receive an explicit `unavailable`
/// error for native notification requests.
pub trait NotificationBridge: Send + Sync {
    fn wake(&self);

    fn native_request(
        &self,
        host: &WorkbenchState,
        method: &str,
        input: &str,
    ) -> Result<Value, WorkbenchError>;

    fn as_any(&self) -> &dyn std::any::Any;
}

/// Default headless error for native notification requests.
pub fn headless_notification_unavailable() -> WorkbenchError {
    WorkbenchError::new(
        "unavailable",
        "Native notifications are delivered by the Waylode desktop app, which this process is not.",
    )
}

/// Bridge for waking the desktop window's external-change watcher when
/// workbench state mutates or shuts down.
pub trait ExternalChangesHost: Send + Sync {
    fn wake(&self);
}

static EXTERNAL_CHANGES_HOST: OnceLock<Arc<dyn ExternalChangesHost>> = OnceLock::new();

/// Registers the desktop shell's [`ExternalChangesHost`]. Called once during
/// `waylode-desktop::run()`.
pub fn install_external_changes_host(host: Arc<dyn ExternalChangesHost>) {
    let _ = EXTERNAL_CHANGES_HOST.set(host);
}

/// Wakes the registered external-changes poller, or does nothing headless.
pub fn wake_external_changes() {
    if let Some(host) = EXTERNAL_CHANGES_HOST.get() {
        host.wake();
    }
}
