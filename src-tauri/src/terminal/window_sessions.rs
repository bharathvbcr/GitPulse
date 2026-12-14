//! Backend-coordinated multi-window terminal session ownership and handoff.
//!
//! Tracks at most one authoritative Tauri window label per live PTY `session_id`,
//! issues short-lived, single-use opaque handoff tokens when popping out panes or
//! split groups, and releases/detaches owned sessions when a popout window is
//! destroyed or redocked.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Label prefix shared by all popout webview windows.
pub const POPOUT_WINDOW_PREFIX: &str = "waylode-popout-";

/// Main application window label.
pub const MAIN_WINDOW_LABEL: &str = "main";

/// Host event emitted to `"main"` whenever a popout window returns or releases
/// owned terminal sessions (either via explicit redock or `WindowEvent::Destroyed`).
pub const POPOUT_SESSIONS_RETURNED_EVENT: &str = "waylode-popout-sessions-returned";

/// Default lifetime of a single-use popout handoff token.
pub const DEFAULT_HANDOFF_TTL: Duration = Duration::from_secs(30);

/// Metadata for a single terminal session transferred in a popout handoff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffSessionMeta {
    pub session_id: String,
    pub repo_path: String,
    pub launcher: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_named: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

/// Response returned by `cmd_window_popout_terminal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopoutTerminalResult {
    pub window_label: String,
    pub handoff_token: String,
    pub detached_session_ids: Vec<String>,
}

/// Payload returned by `cmd_window_claim_handoff` when a popout window mounts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedHandoff {
    pub window_label: String,
    pub source_window: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    pub sessions: Vec<HandoffSessionMeta>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split_layout: Option<String>,
}

/// Response returned by `cmd_window_redock_terminal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedockTerminalResult {
    pub target_window: String,
    pub redocked_session_ids: Vec<String>,
}

/// Event payload emitted on [`POPOUT_SESSIONS_RETURNED_EVENT`] to `"main"`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopoutSessionsReturnedPayload {
    pub source_window: String,
    pub session_ids: Vec<String>,
}

#[derive(Debug, Clone)]
struct PendingHandoff {
    source_window: String,
    target_window: String,
    repo_path: Option<String>,
    sessions: Vec<HandoffSessionMeta>,
    split_layout: Option<String>,
    created_at: Instant,
    ttl: Duration,
}

#[derive(Default)]
struct RegistryInner {
    /// Authoritative mapping: `session_id -> window_label`.
    owners: HashMap<String, String>,
    /// Short-lived, single-use handoff tokens: `token -> PendingHandoff`.
    handoffs: HashMap<String, PendingHandoff>,
}

/// Thread-safe registry mapping each live backend `session_id` to its current
/// Tauri window label and tracking pending single-use popout handoff tokens.
pub struct WindowSessionRegistry {
    inner: Mutex<RegistryInner>,
    popout_seq: AtomicU64,
    handoff_ttl: Duration,
}

impl Default for WindowSessionRegistry {
    fn default() -> Self {
        Self::new(DEFAULT_HANDOFF_TTL)
    }
}

impl WindowSessionRegistry {
    pub fn new(handoff_ttl: Duration) -> Self {
        Self {
            inner: Mutex::new(RegistryInner::default()),
            popout_seq: AtomicU64::new(0),
            handoff_ttl,
        }
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, RegistryInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Generates a unique popout window label (e.g. `waylode-popout-terminal-1`).
    pub fn next_popout_label(&self, kind: &str) -> String {
        let seq = self.popout_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("{POPOUT_WINDOW_PREFIX}{kind}-{seq}")
    }

    /// Records `window_label` as the single authoritative owner of `session_id`.
    pub fn register_owner(&self, session_id: &str, window_label: &str) {
        if session_id.trim().is_empty() || window_label.trim().is_empty() {
            return;
        }
        let mut inner = self.lock_inner();
        inner
            .owners
            .insert(session_id.to_string(), window_label.to_string());
    }

    /// Returns the current authoritative owner window label for `session_id`, if any.
    pub fn owner_of(&self, session_id: &str) -> Option<String> {
        self.lock_inner().owners.get(session_id).cloned()
    }

    /// Removes ownership tracking for `session_id` (e.g. on kill or exit).
    pub fn clear_owner(&self, session_id: &str) {
        let mut inner = self.lock_inner();
        inner.owners.remove(session_id);
        for handoff in inner.handoffs.values_mut() {
            handoff.sessions.retain(|s| s.session_id != session_id);
        }
    }

    /// Returns all session IDs currently owned by `window_label`.
    pub fn sessions_owned_by(&self, window_label: &str) -> Vec<String> {
        let inner = self.lock_inner();
        let mut ids: Vec<String> = inner
            .owners
            .iter()
            .filter_map(|(sid, owner)| (owner == window_label).then(|| sid.clone()))
            .collect();
        ids.sort();
        ids
    }

    /// Atomically transfers ownership of `sessions` to `target_window` and
    /// issues a short-lived, single-use opaque handoff token.
    pub fn create_handoff(
        &self,
        source_window: &str,
        target_window: &str,
        repo_path: Option<String>,
        sessions: Vec<HandoffSessionMeta>,
        split_layout: Option<String>,
        now: Instant,
    ) -> Result<String, String> {
        if target_window.trim().is_empty() {
            return Err("Target window label cannot be empty.".to_string());
        }
        let token = generate_handoff_token()?;
        let mut inner = self.lock_inner();
        prune_expired_locked(&mut inner, now);

        let transferred_ids: HashSet<&str> =
            sessions.iter().map(|s| s.session_id.as_str()).collect();
        // Ensure no previously issued unclaimed handoff can still claim these sessions.
        for pending in inner.handoffs.values_mut() {
            pending
                .sessions
                .retain(|s| !transferred_ids.contains(s.session_id.as_str()));
        }
        // Assign target_window as the single authoritative owner of each session.
        for meta in &sessions {
            inner
                .owners
                .insert(meta.session_id.clone(), target_window.to_string());
        }
        inner.handoffs.insert(
            token.clone(),
            PendingHandoff {
                source_window: source_window.to_string(),
                target_window: target_window.to_string(),
                repo_path,
                sessions,
                split_layout,
                created_at: now,
                ttl: self.handoff_ttl,
            },
        );
        Ok(token)
    }

    /// Claims a single-use handoff token for `claiming_window`.
    ///
    /// Returns an error if the token is unknown, already consumed, expired, or
    /// belongs to a different window. Any session that another window has
    /// already reclaimed is excluded so reloading or late-claiming cannot steal
    /// ownership.
    pub fn claim_handoff(
        &self,
        token: &str,
        claiming_window: &str,
        now: Instant,
    ) -> Result<ClaimedHandoff, String> {
        let mut inner = self.lock_inner();
        prune_expired_locked(&mut inner, now);

        let Some(pending) = inner.handoffs.get(token) else {
            return Err("Handoff token is invalid, expired, or already claimed.".to_string());
        };
        if pending.target_window != claiming_window {
            return Err("Handoff token belongs to a different window.".to_string());
        }
        let pending = inner
            .handoffs
            .remove(token)
            .expect("handoff token checked above");
        if now.saturating_duration_since(pending.created_at) > pending.ttl {
            for meta in &pending.sessions {
                if inner
                    .owners
                    .get(&meta.session_id)
                    .is_some_and(|owner| owner == &pending.target_window)
                {
                    inner.owners.remove(&meta.session_id);
                }
            }
            return Err("Handoff token has expired.".to_string());
        }

        // Only return sessions still owned by `claiming_window`.
        let sessions: Vec<HandoffSessionMeta> = pending
            .sessions
            .into_iter()
            .filter(|meta| {
                inner
                    .owners
                    .get(&meta.session_id)
                    .is_some_and(|owner| owner == claiming_window)
            })
            .collect();

        Ok(ClaimedHandoff {
            window_label: pending.target_window,
            source_window: pending.source_window,
            repo_path: pending.repo_path,
            sessions,
            split_layout: pending.split_layout,
        })
    }

    /// Transfers ownership of `requested_ids` (or all sessions owned by
    /// `source_window` when `requested_ids` is empty) to `target_window`.
    pub fn redock_sessions(
        &self,
        source_window: &str,
        target_window: &str,
        requested_ids: &[String],
    ) -> Vec<String> {
        let mut inner = self.lock_inner();
        let requested_set: HashSet<&str> = requested_ids.iter().map(String::as_str).collect();
        let mut transferred: Vec<String> = inner
            .owners
            .iter()
            .filter_map(|(sid, owner)| {
                if owner != source_window {
                    return None;
                }
                if !requested_set.is_empty() && !requested_set.contains(sid.as_str()) {
                    return None;
                }
                Some(sid.clone())
            })
            .collect();
        transferred.sort();

        for sid in &transferred {
            inner.owners.insert(sid.clone(), target_window.to_string());
        }
        if !transferred.is_empty() {
            let moved: HashSet<&str> = transferred.iter().map(String::as_str).collect();
            for pending in inner.handoffs.values_mut() {
                pending
                    .sessions
                    .retain(|s| !moved.contains(s.session_id.as_str()));
            }
        }
        transferred
    }

    /// Releases every session and pending handoff owned by `window_label`.
    ///
    /// Called when a popout window is destroyed or fails to open, returning
    /// every `session_id` that must be detached and surfaced back to `"main"`.
    pub fn release_window(&self, window_label: &str) -> Vec<String> {
        let mut inner = self.lock_inner();
        let mut released: HashSet<String> = HashSet::new();

        inner.owners.retain(|sid, owner| {
            if owner == window_label {
                released.insert(sid.clone());
                false
            } else {
                true
            }
        });
        inner.handoffs.retain(|_, pending| {
            if pending.target_window == window_label {
                for meta in &pending.sessions {
                    released.insert(meta.session_id.clone());
                }
                false
            } else {
                true
            }
        });

        let mut ids: Vec<String> = released.into_iter().collect();
        ids.sort();
        ids
    }
}

fn prune_expired_locked(inner: &mut RegistryInner, now: Instant) {
    let mut expired_sessions: Vec<(String, String)> = Vec::new();
    inner.handoffs.retain(|_, pending| {
        if now.saturating_duration_since(pending.created_at) > pending.ttl {
            for meta in &pending.sessions {
                expired_sessions.push((meta.session_id.clone(), pending.target_window.clone()));
            }
            false
        } else {
            true
        }
    });
    for (sid, target_window) in expired_sessions {
        if inner
            .owners
            .get(&sid)
            .is_some_and(|owner| owner == &target_window)
        {
            inner.owners.remove(&sid);
        }
    }
}

fn generate_handoff_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|err| format!("Could not generate popout handoff token: {err}"))?;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Builds the relative webview URL path for a terminal popout window carrying
/// an opaque handoff token and optional repository path.
pub fn build_popout_app_path(handoff_token: &str, repo_path: Option<&str>) -> String {
    let mut path = format!("index.html?popout=terminal&handoff={handoff_token}");
    if let Some(repo) = repo_path.map(str::trim).filter(|r| !r.is_empty()) {
        path.push_str("&repo=");
        path.push_str(&percent_encode_query_value(repo));
    }
    path
}

fn percent_encode_query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        let is_unreserved =
            byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~');
        if is_unreserved {
            out.push(*byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

/// Intercepts `WindowEvent::Destroyed` for `waylode-popout-*` windows: releases
/// every session owned by the destroyed window, detaches them in the terminal
/// host, and emits [`POPOUT_SESSIONS_RETURNED_EVENT`] to `"main"`.
#[cfg(feature = "gui")]
pub fn handle_popout_window_destroyed<R: tauri::Runtime>(window: &tauri::Window<R>) {
    use tauri::{Emitter, Manager};

    let label = window.label().to_string();
    if !label.starts_with(POPOUT_WINDOW_PREFIX) {
        return;
    }
    let app = window.app_handle().clone();
    let Some(sessions_state) = app.try_state::<crate::terminal::TerminalSessions>() else {
        return;
    };
    let released = sessions_state.window_sessions().release_window(&label);
    if released.is_empty() {
        return;
    }
    log::info!(
        target: "terminal",
        "popout window destroyed; detaching {} owned session(s) for main recovery",
        released.len()
    );
    let state = sessions_state.inner().clone();
    tauri::async_runtime::spawn(async move {
        let mut returned = Vec::with_capacity(released.len());
        for sid in released {
            let detach_id = sid.clone();
            match crate::terminal::control_async(&state, "popout_destroy_detach", move |s| {
                crate::terminal::detach_session(s, &detach_id)
            })
            .await
            {
                Ok(true) => returned.push(sid),
                Ok(false) => {}
                Err(error) => {
                    log::warn!(
                        target: "terminal",
                        "failed to detach session during popout window cleanup: {error}"
                    );
                }
            }
        }
        if !returned.is_empty() {
            let payload = PopoutSessionsReturnedPayload {
                source_window: label,
                session_ids: returned,
            };
            if let Err(error) =
                app.emit_to(MAIN_WINDOW_LABEL, POPOUT_SESSIONS_RETURNED_EVENT, payload)
            {
                log::warn!(
                    target: "terminal",
                    "failed to notify main window of recovered popout sessions: {error}"
                );
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_meta(id: &str) -> HandoffSessionMeta {
        HandoffSessionMeta {
            session_id: id.to_string(),
            repo_path: "/repo/app".to_string(),
            launcher: "shell".to_string(),
            title: Some("zsh".to_string()),
            name: None,
            user_named: None,
            pinned: None,
        }
    }

    #[test]
    fn atomic_ownership_transfer_and_single_use_claim() {
        let reg = WindowSessionRegistry::new(Duration::from_secs(30));
        let now = Instant::now();
        reg.register_owner("s-1", MAIN_WINDOW_LABEL);
        assert_eq!(reg.owner_of("s-1").as_deref(), Some(MAIN_WINDOW_LABEL));

        let target = reg.next_popout_label("terminal");
        assert_eq!(target, "waylode-popout-terminal-1");

        let token = reg
            .create_handoff(
                MAIN_WINDOW_LABEL,
                &target,
                Some("/repo/app".to_string()),
                vec![sample_meta("s-1")],
                Some("{\"v\":1}".to_string()),
                now,
            )
            .expect("handoff created");

        // Authoritative owner moved atomically to popout window.
        assert_eq!(reg.owner_of("s-1").as_deref(), Some(target.as_str()));

        // Wrong window cannot claim the token.
        let wrong = reg.claim_handoff(&token, MAIN_WINDOW_LABEL, now);
        assert!(wrong.is_err());
        // Token still valid for the intended target window.
        let claimed = reg
            .claim_handoff(&token, &target, now + Duration::from_secs(1))
            .expect("target window claims handoff");
        assert_eq!(claimed.window_label, target);
        assert_eq!(claimed.source_window, MAIN_WINDOW_LABEL);
        assert_eq!(claimed.sessions.len(), 1);
        assert_eq!(claimed.sessions[0].session_id, "s-1");
        assert_eq!(claimed.split_layout.as_deref(), Some("{\"v\":1}"));

        // Single-use: a reload in the popout window cannot re-claim the same token.
        let second = reg.claim_handoff(&token, &target, now + Duration::from_secs(2));
        assert!(second.is_err());
    }

    #[test]
    fn expired_handoff_token_is_rejected_and_clears_unclaimed_ownership() {
        let reg = WindowSessionRegistry::new(Duration::from_secs(10));
        let now = Instant::now();
        let target = reg.next_popout_label("terminal");
        let token = reg
            .create_handoff(
                MAIN_WINDOW_LABEL,
                &target,
                Some("/repo/app".to_string()),
                vec![sample_meta("s-exp")],
                None,
                now,
            )
            .expect("handoff created");

        assert_eq!(reg.owner_of("s-exp").as_deref(), Some(target.as_str()));
        let res = reg.claim_handoff(&token, &target, now + Duration::from_secs(11));
        assert!(res.is_err());
        assert_eq!(reg.owner_of("s-exp"), None);
    }

    #[test]
    fn destroy_time_release_recovers_claimed_and_unclaimed_sessions() {
        let reg = WindowSessionRegistry::new(Duration::from_secs(30));
        let now = Instant::now();
        let target = reg.next_popout_label("terminal");

        let token = reg
            .create_handoff(
                MAIN_WINDOW_LABEL,
                &target,
                Some("/repo/app".to_string()),
                vec![sample_meta("s-a"), sample_meta("s-b")],
                None,
                now,
            )
            .expect("handoff created");
        // Claiming transfers them into active popout ownership; also register a third session spawned directly in popout.
        let _ = reg.claim_handoff(&token, &target, now).expect("claimed");
        reg.register_owner("s-c", &target);
        // Main window still owns s-main.
        reg.register_owner("s-main", MAIN_WINDOW_LABEL);

        let released = reg.release_window(&target);
        assert_eq!(released, vec!["s-a", "s-b", "s-c"]);
        assert_eq!(reg.owner_of("s-a"), None);
        assert_eq!(reg.owner_of("s-b"), None);
        assert_eq!(reg.owner_of("s-c"), None);
        assert_eq!(reg.owner_of("s-main").as_deref(), Some(MAIN_WINDOW_LABEL));
    }

    #[test]
    fn redock_returns_sessions_to_main_and_prevents_stale_handoff_theft() {
        let reg = WindowSessionRegistry::new(Duration::from_secs(30));
        let now = Instant::now();
        let target = reg.next_popout_label("terminal");

        let token = reg
            .create_handoff(
                MAIN_WINDOW_LABEL,
                &target,
                Some("/repo/app".to_string()),
                vec![sample_meta("s-1"), sample_meta("s-2")],
                None,
                now,
            )
            .expect("handoff created");

        // Redock s-1 before the popout even claims the token.
        let redocked = reg.redock_sessions(&target, MAIN_WINDOW_LABEL, &["s-1".to_string()]);
        assert_eq!(redocked, vec!["s-1"]);
        assert_eq!(reg.owner_of("s-1").as_deref(), Some(MAIN_WINDOW_LABEL));

        // Claiming the token must NOT steal s-1 back from main; only s-2 remains.
        let claimed = reg.claim_handoff(&token, &target, now).expect("claimed");
        assert_eq!(claimed.sessions.len(), 1);
        assert_eq!(claimed.sessions[0].session_id, "s-2");
    }

    #[test]
    fn build_popout_app_path_encodes_repo_and_token() {
        assert_eq!(
            build_popout_app_path("abc123", Some("/work/my repo")),
            "index.html?popout=terminal&handoff=abc123&repo=%2Fwork%2Fmy%20repo"
        );
        assert_eq!(
            build_popout_app_path("abc123", None),
            "index.html?popout=terminal&handoff=abc123"
        );
    }
}
