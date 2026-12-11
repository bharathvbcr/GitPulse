//! In-memory popout descriptor broker and atomic PTY transfer lease coordinator.
//!
//! Keeps detached diff and terminal window metadata strictly in-process (never
//! written to disk), issues opaque UUIDs (`popout_id`) so popout URLs stay tiny,
//! enforces single-use descriptor claims with expiry sweeping, and guards PTY
//! handoffs with short-lived transfer leases so background adoption cannot steal
//! a session mid-transfer.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an unclaimed popout descriptor lives before being swept.
pub const DEFAULT_DESCRIPTOR_TTL: Duration = Duration::from_secs(30);

/// How long a prepared PTY transfer lease waits for the target window to claim it.
pub const DEFAULT_TRANSFER_LEASE_TTL: Duration = Duration::from_secs(5);

/// Typed metadata stored for a detached diff popout window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffPopoutPayload {
    pub repo_path: String,
    pub selection_kind: String,
    pub file_path: Option<String>,
    pub is_staged: bool,
    pub commit_id: Option<String>,
    pub compare_base: Option<String>,
    pub view_mode: String,
    pub follow_main: bool,
}

/// Typed metadata stored for a detached terminal popout window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalPopoutPayload {
    pub repo_path: String,
    pub session_id: String,
    pub launcher: String,
    pub title: Option<String>,
    pub source_window_label: String,
}

/// A typed popout descriptor stored in [`PopoutBroker`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PopoutDescriptor {
    Diff(DiffPopoutPayload),
    Terminal(TerminalPopoutPayload),
}

/// Parameters for reserving an atomic PTY transfer lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferLeaseRequest {
    pub popout_id: String,
    pub session_id: String,
    pub source_window_label: String,
    pub repo_path: String,
    pub launcher: String,
    pub title: Option<String>,
}

/// An active PTY transfer lease bound to one `popout_id` and `session_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferLease {
    pub popout_id: String,
    pub session_id: String,
    pub source_window_label: String,
    pub repo_path: String,
    pub launcher: String,
    pub title: Option<String>,
    pub expires_at: Instant,
}

/// Event payload emitted to the source window when a PTY transfer is prepared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalHandoffReleasedEvent {
    pub session_id: String,
    pub popout_id: String,
}

/// Event payload emitted to the source window when a transfer lease expires unclaimed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalHandoffRevertedEvent {
    pub session_id: String,
    pub popout_id: String,
    pub repo_path: String,
    pub launcher: String,
    pub title: Option<String>,
    pub reason: String,
}

/// Event payload emitted to a target window (e.g. `"main"` on Re-dock) to claim a transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalHandoffIncomingEvent {
    pub session_id: String,
    pub popout_id: String,
    pub repo_path: String,
    pub launcher: String,
    pub title: Option<String>,
}

struct StoredDescriptor {
    descriptor: PopoutDescriptor,
    expires_at: Instant,
}

#[derive(Default)]
struct BrokerState {
    descriptors: HashMap<String, StoredDescriptor>,
    /// Keyed by `popout_id`.
    leases: HashMap<String, TransferLease>,
}

/// Thread-safe in-memory broker managed by Tauri (`app.manage(PopoutBroker::default())`).
#[derive(Clone)]
pub struct PopoutBroker {
    state: Arc<Mutex<BrokerState>>,
    descriptor_ttl: Duration,
    transfer_lease_ttl: Duration,
}

impl Default for PopoutBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl PopoutBroker {
    pub fn new() -> Self {
        Self::with_ttls(DEFAULT_DESCRIPTOR_TTL, DEFAULT_TRANSFER_LEASE_TTL)
    }

    pub fn with_ttls(descriptor_ttl: Duration, transfer_lease_ttl: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(BrokerState::default())),
            descriptor_ttl,
            transfer_lease_ttl,
        }
    }

    pub fn lease_ttl(&self) -> Duration {
        self.transfer_lease_ttl
    }

    /// Registers a popout descriptor and returns its opaque UUID `popout_id`.
    pub fn register(&self, descriptor: PopoutDescriptor) -> String {
        self.register_at(descriptor, Instant::now())
    }

    pub fn register_at(&self, descriptor: PopoutDescriptor, now: Instant) -> String {
        let id = new_uuid_v4();
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sweep_descriptors(&mut guard.descriptors, now);
        guard.descriptors.insert(
            id.clone(),
            StoredDescriptor {
                descriptor,
                expires_at: now + self.descriptor_ttl,
            },
        );
        id
    }

    /// Single-use claim of a registered popout descriptor.
    /// Returns `None` if the id does not exist, was already claimed, or has expired.
    pub fn claim(&self, popout_id: &str) -> Option<PopoutDescriptor> {
        self.claim_at(popout_id, Instant::now())
    }

    pub fn claim_at(&self, popout_id: &str, now: Instant) -> Option<PopoutDescriptor> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sweep_descriptors(&mut guard.descriptors, now);
        guard.descriptors.remove(popout_id).map(|s| s.descriptor)
    }

    /// Reserves an exclusive transfer lease for `session_id` bound to `popout_id`.
    /// Rejects if another active lease already holds `session_id` or `popout_id`.
    pub fn prepare_transfer_lease(
        &self,
        req: TransferLeaseRequest,
    ) -> Result<TransferLease, String> {
        self.prepare_transfer_lease_at(req, Instant::now())
    }

    pub fn prepare_transfer_lease_at(
        &self,
        req: TransferLeaseRequest,
        now: Instant,
    ) -> Result<TransferLease, String> {
        if req.popout_id.trim().is_empty() {
            return Err("Transfer lease requires a non-empty popout_id.".into());
        }
        if req.session_id.trim().is_empty() {
            return Err("Transfer lease requires a non-empty session_id.".into());
        }
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = sweep_leases(&mut guard.leases, now);
        if guard.leases.contains_key(&req.popout_id) {
            return Err(format!(
                "Transfer lease already exists for popout '{}'.",
                req.popout_id
            ));
        }
        if guard
            .leases
            .values()
            .any(|lease| lease.session_id == req.session_id)
        {
            return Err(format!(
                "Terminal session '{}' already has an active transfer lease.",
                req.session_id
            ));
        }
        let lease = TransferLease {
            popout_id: req.popout_id.clone(),
            session_id: req.session_id,
            source_window_label: req.source_window_label,
            repo_path: req.repo_path,
            launcher: req.launcher,
            title: req.title,
            expires_at: now + self.transfer_lease_ttl,
        };
        guard.leases.insert(req.popout_id, lease.clone());
        Ok(lease)
    }

    /// Validates that an unexpired lease exists for `(popout_id, session_id)` without consuming it.
    pub fn validate_transfer_lease(
        &self,
        popout_id: &str,
        session_id: &str,
    ) -> Result<TransferLease, String> {
        self.validate_transfer_lease_at(popout_id, session_id, Instant::now())
    }

    pub fn validate_transfer_lease_at(
        &self,
        popout_id: &str,
        session_id: &str,
        now: Instant,
    ) -> Result<TransferLease, String> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = sweep_leases(&mut guard.leases, now);
        let Some(lease) = guard.leases.get(popout_id) else {
            return Err(format!(
                "No active terminal transfer lease found for popout '{popout_id}'."
            ));
        };
        if lease.session_id != session_id {
            return Err(format!(
                "Transfer lease for popout '{popout_id}' does not match session '{session_id}'."
            ));
        }
        Ok(lease.clone())
    }

    /// Consumes a valid transfer lease after PTY attachment succeeds.
    pub fn consume_transfer_lease(
        &self,
        popout_id: &str,
        session_id: &str,
    ) -> Result<TransferLease, String> {
        self.consume_transfer_lease_at(popout_id, session_id, Instant::now())
    }

    pub fn consume_transfer_lease_at(
        &self,
        popout_id: &str,
        session_id: &str,
        now: Instant,
    ) -> Result<TransferLease, String> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = sweep_leases(&mut guard.leases, now);
        let matches = guard
            .leases
            .get(popout_id)
            .is_some_and(|lease| lease.session_id == session_id);
        if !matches {
            return Err(format!(
                "No matching active transfer lease for popout '{popout_id}' and session '{session_id}'."
            ));
        }
        guard
            .leases
            .remove(popout_id)
            .ok_or_else(|| format!("Transfer lease for popout '{popout_id}' was already consumed."))
    }

    /// Cancels a lease immediately (e.g., if `detach_session` failed during prepare).
    pub fn cancel_transfer_lease(&self, popout_id: &str) -> Option<TransferLease> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.leases.remove(popout_id)
    }

    /// Returns `true` if `session_id` currently has an unexpired transfer lease.
    pub fn has_active_lease(&self, session_id: &str) -> bool {
        self.has_active_lease_at(session_id, Instant::now())
    }

    pub fn has_active_lease_at(&self, session_id: &str, now: Instant) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = sweep_leases(&mut guard.leases, now);
        guard
            .leases
            .values()
            .any(|lease| lease.session_id == session_id)
    }

    /// Expires and returns the lease for `popout_id` if it is still present and due at `now`.
    pub fn expire_lease_if_due(&self, popout_id: &str, now: Instant) -> Option<TransferLease> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sweep_descriptors(&mut guard.descriptors, now);
        let due = guard
            .leases
            .get(popout_id)
            .is_some_and(|lease| now >= lease.expires_at);
        if due {
            guard.leases.remove(popout_id)
        } else {
            None
        }
    }

    /// Sweeps all expired descriptors and leases as of `now`, returning expired leases.
    pub fn sweep_expired(&self, now: Instant) -> Vec<TransferLease> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sweep_descriptors(&mut guard.descriptors, now);
        sweep_leases(&mut guard.leases, now)
    }

    #[cfg(test)]
    pub fn pending_descriptor_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .descriptors
            .len()
    }

    #[cfg(test)]
    pub fn active_lease_count(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .leases
            .len()
    }
}

fn sweep_descriptors(descriptors: &mut HashMap<String, StoredDescriptor>, now: Instant) {
    descriptors.retain(|_, stored| now < stored.expires_at);
}

fn sweep_leases(leases: &mut HashMap<String, TransferLease>, now: Instant) -> Vec<TransferLease> {
    let expired_keys: Vec<String> = leases
        .iter()
        .filter(|(_, lease)| now >= lease.expires_at)
        .map(|(k, _)| k.clone())
        .collect();
    let mut expired = Vec::with_capacity(expired_keys.len());
    for key in expired_keys {
        if let Some(lease) = leases.remove(&key) {
            expired.push(lease);
        }
    }
    expired
}

/// Generates an RFC 4122 version 4 UUID using OS randomness (`getrandom`).
fn new_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_diff() -> PopoutDescriptor {
        PopoutDescriptor::Diff(DiffPopoutPayload {
            repo_path: "/repo/app".into(),
            selection_kind: "file".into(),
            file_path: Some("src/main.rs".into()),
            is_staged: true,
            commit_id: None,
            compare_base: None,
            view_mode: "split".into(),
            follow_main: true,
        })
    }

    fn sample_terminal() -> PopoutDescriptor {
        PopoutDescriptor::Terminal(TerminalPopoutPayload {
            repo_path: "/repo/app".into(),
            session_id: "term-42".into(),
            launcher: "claude".into(),
            title: Some("Claude Code".into()),
            source_window_label: "main".into(),
        })
    }

    fn lease_req(popout_id: &str, session_id: &str) -> TransferLeaseRequest {
        TransferLeaseRequest {
            popout_id: popout_id.into(),
            session_id: session_id.into(),
            source_window_label: "main".into(),
            repo_path: "/repo/app".into(),
            launcher: "shell".into(),
            title: Some("zsh".into()),
        }
    }

    #[test]
    fn registers_and_claims_descriptors_single_use() {
        let broker = PopoutBroker::new();
        let now = Instant::now();

        let diff_id = broker.register_at(sample_diff(), now);
        assert_eq!(diff_id.len(), 36);
        assert_eq!(broker.pending_descriptor_count(), 1);

        let claimed = broker.claim_at(&diff_id, now + Duration::from_secs(1));
        assert_eq!(claimed, Some(sample_diff()));
        assert_eq!(broker.pending_descriptor_count(), 0);

        // Single-use: second claim returns None.
        assert_eq!(
            broker.claim_at(&diff_id, now + Duration::from_secs(1)),
            None
        );

        let term_id = broker.register_at(sample_terminal(), now);
        assert_eq!(
            broker.claim_at(&term_id, now + Duration::from_secs(1)),
            Some(sample_terminal())
        );
    }

    #[test]
    fn sweeps_expired_unclaimed_descriptors() {
        let broker = PopoutBroker::with_ttls(Duration::from_secs(10), DEFAULT_TRANSFER_LEASE_TTL);
        let t0 = Instant::now();

        let stale_id = broker.register_at(sample_diff(), t0);
        assert_eq!(broker.pending_descriptor_count(), 1);

        // Registering after TTL sweeps the stale descriptor.
        let fresh_id = broker.register_at(sample_terminal(), t0 + Duration::from_secs(11));
        assert_eq!(broker.pending_descriptor_count(), 1);
        assert_eq!(
            broker.claim_at(&stale_id, t0 + Duration::from_secs(11)),
            None
        );
        assert_eq!(
            broker.claim_at(&fresh_id, t0 + Duration::from_secs(11)),
            Some(sample_terminal())
        );
    }

    #[test]
    fn enforces_transfer_lease_exclusivity_and_matching_claim() {
        let broker = PopoutBroker::new();
        let t0 = Instant::now();

        let lease = broker
            .prepare_transfer_lease_at(lease_req("pop-1", "term-99"), t0)
            .expect("first lease succeeds");
        assert_eq!(lease.session_id, "term-99");
        assert!(broker.has_active_lease_at("term-99", t0 + Duration::from_secs(1)));

        // Second lease for the same session is rejected while first is active.
        let dup = broker.prepare_transfer_lease_at(lease_req("pop-2", "term-99"), t0);
        assert!(dup.is_err());

        // Mismatched popout_id or session_id is rejected.
        assert!(broker
            .validate_transfer_lease_at("pop-wrong", "term-99", t0 + Duration::from_secs(1))
            .is_err());
        assert!(broker
            .validate_transfer_lease_at("pop-1", "term-wrong", t0 + Duration::from_secs(1))
            .is_err());

        // Matching claim validates and consumes the lease.
        assert!(broker
            .validate_transfer_lease_at("pop-1", "term-99", t0 + Duration::from_secs(2))
            .is_ok());
        let consumed = broker
            .consume_transfer_lease_at("pop-1", "term-99", t0 + Duration::from_secs(2))
            .expect("consume succeeds");
        assert_eq!(consumed.popout_id, "pop-1");
        assert!(!broker.has_active_lease_at("term-99", t0 + Duration::from_secs(2)));
        assert_eq!(broker.active_lease_count(), 0);

        // Consuming again fails.
        assert!(broker
            .consume_transfer_lease_at("pop-1", "term-99", t0 + Duration::from_secs(2))
            .is_err());
    }

    #[test]
    fn expires_transfer_lease_after_five_seconds_for_rollback() {
        let broker = PopoutBroker::new();
        assert_eq!(broker.lease_ttl(), Duration::from_secs(5));
        let t0 = Instant::now();

        broker
            .prepare_transfer_lease_at(lease_req("pop-expire", "term-7"), t0)
            .expect("prepare succeeds");

        // Still active at 4.9s; expire_lease_if_due returns None.
        let before = t0 + Duration::from_millis(4900);
        assert!(broker.expire_lease_if_due("pop-expire", before).is_none());
        assert!(broker.has_active_lease_at("term-7", before));

        // At 5.0s, lease expires and returns metadata for source-window revert event.
        let at_expiry = t0 + Duration::from_secs(5);
        let expired = broker
            .expire_lease_if_due("pop-expire", at_expiry)
            .expect("lease should expire at 5s");
        assert_eq!(expired.session_id, "term-7");
        assert_eq!(expired.source_window_label, "main");
        assert!(!broker.has_active_lease_at("term-7", at_expiry));
        assert_eq!(broker.active_lease_count(), 0);

        // Once expired, claiming fails and a fresh lease can be prepared.
        assert!(broker
            .validate_transfer_lease_at("pop-expire", "term-7", at_expiry)
            .is_err());
        assert!(broker
            .prepare_transfer_lease_at(lease_req("pop-retry", "term-7"), at_expiry)
            .is_ok());
    }
}
