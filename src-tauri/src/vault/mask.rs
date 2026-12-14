//! Per-session dynamic masking of decrypted vault `.env` literal values.
//!
//! Static credential regexes (`ledger::redact`) only recognise vendor-prefixed
//! tokens and named `KEY=value` assignments. An opaque `.env` value printed by
//! a script (`echo "$MY_CUSTOM_TOKEN"`) would pass through unredacted unless
//! the exact decrypted literal is tracked for the lifetime of the session.
//!
//! [`SessionMasker`] tracks decrypted literal values (length >= [`MIN_MASK_LEN`]
//! bytes) per terminal session and per hydrated worktree, stores them in
//! [`Zeroizing`] buffers, replaces occurrences with `<redacted>` (longest match
//! first), and wipes a session's entries when [`super::end_session`] runs.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use zeroize::Zeroizing;

/// Minimum byte length for a decrypted literal value to be registered for
/// dynamic output masking. Shorter values (e.g. `"true"`, `"3000"`, `"prod"`)
/// are not registered so normal terminal output is not corrupted.
pub const MIN_MASK_LEN: usize = 8;

/// Replacement text substituted for every registered secret literal.
pub const REDACTED_PLACEHOLDER: &str = "<redacted>";

/// Per-session and hydrated-worktree registry of active decrypted secret
/// literals. All stored values live in [`Zeroizing<String>`] so dropping or
/// clearing a session wipes the underlying heap buffers.
pub struct SessionMasker {
    sessions: Mutex<HashMap<String, Vec<Zeroizing<String>>>>,
    hydrated: Mutex<HashMap<String, Vec<Zeroizing<String>>>>,
    /// Total registered entries across all scopes. Checked with a single
    /// relaxed atomic load on the hot path so `scrub` does zero locking and
    /// zero allocation when no vault secrets are active.
    active_count: AtomicUsize,
}

impl Default for SessionMasker {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionMasker {
    pub fn new() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            hydrated: Mutex::new(HashMap::new()),
            active_count: AtomicUsize::new(0),
        }
    }

    /// Process-global masker shared by `vault::inject`, `vault::hydrate`,
    /// `terminal::orchestrate`, `terminal::host::transcripts`, and
    /// `ledger::redact`.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<SessionMasker> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    fn normalize_values<I, S>(values: I) -> Vec<Zeroizing<String>>
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let mut seen = HashSet::new();
        let mut out: Vec<Zeroizing<String>> = Vec::new();
        for raw in values {
            let value: String = raw.into();
            if value.len() < MIN_MASK_LEN || value == REDACTED_PLACEHOLDER {
                continue;
            }
            if seen.insert(value.clone()) {
                out.push(Zeroizing::new(value));
            }
        }
        // Longest first so a shorter secret that is a substring of a longer
        // secret cannot partially mask the longer one and leave a suffix.
        out.sort_by(|a, b| {
            b.len()
                .cmp(&a.len())
                .then_with(|| a.as_str().cmp(b.as_str()))
        });
        out
    }

    fn refresh_count(&self, sessions_len: usize, hydrated_len: usize) {
        self.active_count
            .store(sessions_len.saturating_add(hydrated_len), Ordering::Release);
    }

    /// Registers decrypted literal values injected into `session_id`.
    /// Replaces any prior registration for `session_id`.
    pub fn register_session<I, S>(&self, session_id: &str, values: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if session_id.is_empty() {
            return;
        }
        let filtered = Self::normalize_values(values);
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if filtered.is_empty() {
            sessions.remove(session_id);
        } else {
            sessions.insert(session_id.to_owned(), filtered);
        }
        let s_count: usize = sessions.values().map(Vec::len).sum();
        drop(sessions);
        let h_count: usize = self
            .hydrated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(Vec::len)
            .sum();
        self.refresh_count(s_count, h_count);
    }

    /// Registers decrypted literal values written to disk during worktree
    /// hydration (`scope` is typically the canonicalized worktree path).
    pub fn register_hydrated<I, S>(&self, scope: &str, values: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        if scope.is_empty() {
            return;
        }
        let filtered = Self::normalize_values(values);
        let mut hydrated = self
            .hydrated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if filtered.is_empty() {
            hydrated.remove(scope);
        } else {
            hydrated.insert(scope.to_owned(), filtered);
        }
        let h_count: usize = hydrated.values().map(Vec::len).sum();
        drop(hydrated);
        let s_count: usize = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(Vec::len)
            .sum();
        self.refresh_count(s_count, h_count);
    }

    /// Removes and zeroizes every registered secret literal for `session_id`.
    /// Idempotent.
    pub fn clear_session(&self, session_id: &str) {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(removed) = sessions.remove(session_id) {
            drop(removed);
        }
        let s_count: usize = sessions.values().map(Vec::len).sum();
        drop(sessions);
        let h_count: usize = self
            .hydrated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .map(Vec::len)
            .sum();
        self.refresh_count(s_count, h_count);
    }

    /// Removes and zeroizes all session and hydrated entries (quit path).
    pub fn clear_all(&self) {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.clear();
        drop(sessions);
        let mut hydrated = self
            .hydrated
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        hydrated.clear();
        drop(hydrated);
        self.active_count.store(0, Ordering::Release);
    }

    /// Number of currently active secret literals tracked across all sessions
    /// and hydrated scopes.
    pub fn active_secret_count(&self) -> usize {
        self.active_count.load(Ordering::Acquire)
    }

    /// Replaces every active registered literal in `text` with `<redacted>`.
    /// Returns `text` unchanged with zero locking when no secrets are active.
    pub fn scrub(&self, text: &str) -> String {
        if self.active_count.load(Ordering::Acquire) == 0 || text.len() < MIN_MASK_LEN {
            return text.to_owned();
        }
        let mut secrets: Vec<Zeroizing<String>> = Vec::new();
        {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for list in sessions.values() {
                for s in list {
                    secrets.push(s.clone());
                }
            }
        }
        {
            let hydrated = self
                .hydrated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for list in hydrated.values() {
                for s in list {
                    secrets.push(s.clone());
                }
            }
        }
        apply_mask(text, &mut secrets)
    }

    /// Replaces registered literals for a specific `session_id` (plus any
    /// hydrated worktree literals) in `text` with `<redacted>`.
    pub fn scrub_for_session(&self, session_id: &str, text: &str) -> String {
        if self.active_count.load(Ordering::Acquire) == 0 || text.len() < MIN_MASK_LEN {
            return text.to_owned();
        }
        let mut secrets: Vec<Zeroizing<String>> = Vec::new();
        {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(list) = sessions.get(session_id) {
                for s in list {
                    secrets.push(s.clone());
                }
            }
        }
        {
            let hydrated = self
                .hydrated
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for list in hydrated.values() {
                for s in list {
                    secrets.push(s.clone());
                }
            }
        }
        apply_mask(text, &mut secrets)
    }
}

fn apply_mask(text: &str, secrets: &mut [Zeroizing<String>]) -> String {
    if secrets.is_empty() {
        return text.to_owned();
    }
    secrets.sort_by(|a, b| {
        b.len()
            .cmp(&a.len())
            .then_with(|| a.as_str().cmp(b.as_str()))
    });
    let mut out = text.to_owned();
    for secret in secrets.iter() {
        let needle = secret.as_str();
        if needle.len() >= MIN_MASK_LEN && out.contains(needle) {
            out = out.replace(needle, REDACTED_PLACEHOLDER);
        }
    }
    out
}

/// Convenience helper for redaction seams (`ledger::redact`,
/// `terminal::orchestrate`, `terminal::host::transcripts`).
pub fn scrub_active(text: &str) -> String {
    SessionMasker::global().scrub(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_values_at_or_above_8_bytes_and_ignores_short_values() {
        let masker = SessionMasker::new();
        masker.register_session(
            "sess-1",
            vec![
                "short".to_string(),
                "1234567".to_string(),
                "opaque_token_998877".to_string(),
                "12345678".to_string(),
            ],
        );
        let line = "env short 1234567 val=opaque_token_998877 pin=12345678";
        let scrubbed = masker.scrub(line);
        assert_eq!(scrubbed, "env short 1234567 val=<redacted> pin=<redacted>");
    }

    #[test]
    fn longest_secret_wins_over_prefix_substring() {
        let masker = SessionMasker::new();
        masker.register_session(
            "sess-2",
            vec![
                "abcdefgh".to_string(),
                "abcdefgh_extended_secret".to_string(),
            ],
        );
        let scrubbed = masker.scrub("leaked: abcdefgh_extended_secret!");
        assert_eq!(scrubbed, "leaked: <redacted>!");
    }

    #[test]
    fn clear_session_wipes_entries_and_stops_masking() {
        let masker = SessionMasker::new();
        masker.register_session("sess-a", vec!["session_a_secret_val".to_string()]);
        masker.register_session("sess-b", vec!["session_b_secret_val".to_string()]);
        assert_eq!(masker.active_secret_count(), 2);
        assert_eq!(masker.scrub("session_a_secret_val"), "<redacted>");

        masker.clear_session("sess-a");
        assert_eq!(masker.active_secret_count(), 1);
        assert_eq!(masker.scrub("session_a_secret_val"), "session_a_secret_val");
        assert_eq!(masker.scrub("session_b_secret_val"), "<redacted>");

        masker.clear_session("sess-b");
        assert_eq!(masker.active_secret_count(), 0);
    }

    #[test]
    fn hydrated_values_are_masked_independently_of_sessions() {
        let masker = SessionMasker::new();
        masker.register_hydrated("/repo/wt-1", vec!["hydrated_opaque_val_42".to_string()]);
        assert_eq!(
            masker.scrub("output: hydrated_opaque_val_42"),
            "output: <redacted>"
        );
        masker.clear_all();
        assert_eq!(masker.active_secret_count(), 0);
    }
}
