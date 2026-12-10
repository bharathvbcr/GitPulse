//! Global offline mode gate for outbound Rust network clients.
//!
//! Waylode is local-first: when offline mode is enabled (either via the user's
//! `offlineMode` preference synced from the frontend or via `WAYLODE_OFFLINE=1`
//! at process startup), all non-loopback outbound Rust network seams fail fast
//! with a clear error instead of dialing the network or timing out.
//!
//! Local loopback connections (`127.0.0.1` / `::1`) such as Manvi or the
//! optional browser pane are unaffected.

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

/// Process environment variable that forces offline mode for the lifetime of
/// the process when set to a truthy value (`1`, `true`, `yes`, `on`).
pub const OFFLINE_ENV_VAR: &str = "WAYLODE_OFFLINE";

static OFFLINE_PREF: AtomicBool = AtomicBool::new(false);

/// Snapshot of the current offline mode state returned to the frontend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineModeStatus {
    pub offline: bool,
    pub forced_by_env: bool,
}

fn env_is_truthy(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Returns `true` when `WAYLODE_OFFLINE` is set to a truthy value in the
/// process environment.
pub fn is_forced_by_env() -> bool {
    std::env::var(OFFLINE_ENV_VAR)
        .ok()
        .is_some_and(|raw| env_is_truthy(&raw))
}

/// Returns `true` when global offline mode is active (either by user
/// preference or by `WAYLODE_OFFLINE`).
pub fn is_offline() -> bool {
    OFFLINE_PREF.load(Ordering::Relaxed) || is_forced_by_env()
}

/// Updates the runtime offline preference synced from the frontend.
/// Note that `WAYLODE_OFFLINE=1` in the environment still wins over `false`.
pub fn set_offline_mode(enabled: bool) -> OfflineModeStatus {
    OFFLINE_PREF.store(enabled, Ordering::Relaxed);
    status()
}

/// Current offline mode status.
pub fn status() -> OfflineModeStatus {
    let forced_by_env = is_forced_by_env();
    OfflineModeStatus {
        offline: forced_by_env || OFFLINE_PREF.load(Ordering::Relaxed),
        forced_by_env,
    }
}

/// Fail-fast guard for outbound Rust network entrypoints.
///
/// Returns `Ok(())` when online, or a clear [`CommandError`] describing why
/// `action` was blocked when offline mode is active.
pub fn ensure_online(action: &str) -> Result<(), CommandError> {
    if is_offline() {
        let hint = if is_forced_by_env() {
            "Unset WAYLODE_OFFLINE to allow outbound network requests."
        } else {
            "Turn off Offline mode in Settings to allow outbound network requests."
        };
        return Err(CommandError::from(format!(
            "Waylode is in offline mode — cannot {action}. {hint}"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::env::{bind_env, env_serial};

    #[test]
    fn env_truthy_values_are_recognized() {
        for truthy in ["1", "true", "TRUE", "yes", "on", " 1 "] {
            assert!(env_is_truthy(truthy), "expected truthy: {truthy:?}");
        }
        for falsy in ["", "0", "false", "no", "off", "random"] {
            assert!(!env_is_truthy(falsy), "expected falsy: {falsy:?}");
        }
    }

    #[test]
    fn offline_pref_and_env_override_gate_ensure_online() {
        let serial = env_serial();
        let _env = bind_env(&serial).remove(OFFLINE_ENV_VAR);

        set_offline_mode(false);
        assert!(!is_offline());
        assert!(ensure_online("test request").is_ok());

        set_offline_mode(true);
        assert!(is_offline());
        let err = ensure_online("check for updates").unwrap_err();
        assert!(err.message().contains("offline mode"));
        assert!(err.message().contains("check for updates"));

        set_offline_mode(false);
        assert!(!is_offline());
    }

    #[test]
    fn waylode_offline_env_forces_offline_even_when_pref_is_false() {
        let serial = env_serial();
        let _env = bind_env(&serial).set(OFFLINE_ENV_VAR, "1");

        set_offline_mode(false);
        let st = status();
        assert!(st.offline);
        assert!(st.forced_by_env);
        let err = ensure_online("contact GitHub").unwrap_err();
        assert!(err.message().contains("WAYLODE_OFFLINE"));
    }
}
