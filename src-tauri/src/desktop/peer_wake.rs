//! Durable record of peer-inbox wakes aimed at hosted `agy` terminal tabs.
//!
//! `serve_agent_deliver` used to hand the tab one transient `app.emit`. A
//! hibernated window, or a tab that was not mounted, never saw it, and nothing
//! replayed it. The wake is now kept here, keyed by `msg_id`, until the
//! mailbox says the message was claimed or is gone; a tab pulls what is pending
//! for its session when it mounts (or learns its conversation id) through
//! `cmd_peer_inbox_pending`.
//!
//! Peer content stays untrusted: an entry names a message, it never carries
//! the body and it never grants anything. The wake prompt only makes `agy`
//! run its own `PreInvocation` hook, which claims the message under the
//! mailbox's own checks.

use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Most wakes held at once. The mailbox holds at most 7 pending messages per
/// session, so this covers every session the PTY ceiling allows with room over;
/// the oldest wake is evicted first.
pub(crate) const MAX_PENDING_WAKES: usize = 64;

/// How long a wake outlives its arrival when the mailbox cannot be asked about
/// it (an `agy` conversation that has not reported its id yet).
pub(crate) const WAKE_TTL: Duration = Duration::from_secs(60 * 60);

/// One message waiting to wake one `agy` tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerWake {
    pub session_id: Option<String>,
    pub provider_session_id: Option<String>,
    pub peer_id: String,
    pub from_peer: Option<String>,
    pub msg_id: String,
    pub repo: String,
}

impl PeerWake {
    fn targets(&self, session_id: &str, provider_session_id: Option<&str>) -> bool {
        self.session_id.as_deref() == Some(session_id)
            || matches!(
                (self.provider_session_id.as_deref(), provider_session_id),
                (Some(mine), Some(theirs)) if mine.eq_ignore_ascii_case(theirs)
            )
    }
}

struct Held {
    seq: u64,
    wake: PeerWake,
    queued_at: Instant,
}

#[derive(Default)]
struct QueueState {
    next_seq: u64,
    held: VecDeque<Held>,
}

/// Bounded, `msg_id`-keyed store of pending wakes. Lives in `DesktopState`, so
/// it survives the main window's hibernation.
#[derive(Clone, Default)]
pub struct PeerWakeQueue {
    held: Arc<Mutex<QueueState>>,
}

impl PeerWakeQueue {
    /// Records `wake`. A second wake for the same `msg_id` replaces the first
    /// rather than stacking. Returns whether the queue did not already hold it.
    pub fn push(&self, wake: PeerWake) -> bool {
        let Ok(mut state) = self.held.lock() else {
            return false;
        };
        let known = state.held.iter().position(|h| h.wake.msg_id == wake.msg_id);
        let fresh = known.is_none();
        if let Some(index) = known {
            state.held.remove(index);
        }
        while state.held.len() >= MAX_PENDING_WAKES {
            state.held.pop_front();
        }
        let seq = state.next_seq;
        state.next_seq = state.next_seq.wrapping_add(1);
        state.held.push_back(Held {
            seq,
            wake,
            queued_at: Instant::now(),
        });
        fresh
    }

    /// Drops every wake `still_pending` rejects or that outlived [`WAKE_TTL`],
    /// then returns, oldest first, the ones aimed at this session.
    ///
    /// Uses a two-phase snapshot-probe-prune lock scope so `still_pending`
    /// (which scans mailbox directories on disk) never holds `self.held` and
    /// concurrent `push` calls never contend on disk I/O. Pruning matches by
    /// monotonic `seq` so a concurrent re-push for the same `msg_id` survives,
    /// rechecks [`WAKE_TTL`] after probing, and returns only wakes that were
    /// actually probed by `still_pending` (leaving concurrent pushes queued for
    /// the next poll).
    pub fn pending_for(
        &self,
        session_id: &str,
        provider_session_id: Option<&str>,
        still_pending: impl Fn(&PeerWake) -> bool,
    ) -> Vec<PeerWake> {
        self.pending_for_with_ttl(session_id, provider_session_id, WAKE_TTL, still_pending)
    }

    fn pending_for_with_ttl(
        &self,
        session_id: &str,
        provider_session_id: Option<&str>,
        ttl: Duration,
        still_pending: impl Fn(&PeerWake) -> bool,
    ) -> Vec<PeerWake> {
        let candidates: Vec<(u64, PeerWake)> = {
            let Ok(mut state) = self.held.lock() else {
                return Vec::new();
            };
            state.held.retain(|h| h.queued_at.elapsed() < ttl);
            state.held.iter().map(|h| (h.seq, h.wake.clone())).collect()
        };
        if candidates.is_empty() {
            return Vec::new();
        }
        let mut live_seqs = Vec::new();
        let mut dead_seqs = Vec::new();
        for (seq, wake) in &candidates {
            if still_pending(wake) {
                live_seqs.push(*seq);
            } else {
                dead_seqs.push(*seq);
            }
        }
        let Ok(mut state) = self.held.lock() else {
            return Vec::new();
        };
        state
            .held
            .retain(|h| h.queued_at.elapsed() < ttl && !dead_seqs.contains(&h.seq));
        state
            .held
            .iter()
            .filter(|h| {
                live_seqs.contains(&h.seq) && h.wake.targets(session_id, provider_session_id)
            })
            .map(|h| h.wake.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.held.lock().map_or(0, |state| state.held.len())
    }
}

/// Whether the mailbox still holds `wake` unclaimed. A wake with no provider
/// session to ask about stays until [`WAKE_TTL`].
pub(crate) fn mailbox_still_pending(wake: &PeerWake) -> bool {
    let Some(session) = wake.provider_session_id.as_deref() else {
        return true;
    };
    match crate::agent_mailbox::Mailbox::at_default() {
        Ok(mailbox) => matches!(
            mailbox.status(session, &wake.msg_id),
            crate::agent_mailbox::Delivery::Pending
        ),
        // A mailbox that cannot be read is not evidence the message is gone.
        Err(_) => true,
    }
}

/// The outcome the banner channel reports. The wake itself happens later and
/// only if the tab is mounted, idle, has no dirty prompt and `agy` is in the
/// foreground, so even an opted-in idle peer is only *scheduled*.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn banner_delivery_outcome(auto_wake: bool, turn_state: &str) -> &'static str {
    if auto_wake && turn_state == "idle" {
        "wake_scheduled"
    } else {
        "awaiting_banner_confirm"
    }
}

/// The macOS banner for a wake: the heading is fixed by the alert hub, so the
/// sender goes in the detail. Keyed by the terminal session so a click opens it.
/// It names no event, so it is informational: an `agent_needs_input` would
/// stand as a blocking question on the tab, which a pending message is not.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn wake_notice(wake: &PeerWake) -> Option<crate::alerts::Notice> {
    let key = wake.session_id.as_deref()?;
    if !crate::alerts::bridge::valid_key(key) {
        return None;
    }
    let from = wake.from_peer.as_deref().unwrap_or("a peer");
    Some(crate::alerts::Notice {
        key: key.to_owned(),
        origin: crate::alerts::Origin::Hook,
        label: "Waylode".to_owned(),
        place: None,
        event: None,
        detail: Some(format!("Message from {from} for your agy session")),
        is_agent: true,
        channel: crate::alerts::bridge::HOOK_CHANNEL,
        subject: None,
        subagent: false,
        agent_id: None,
        fully_idle: None,
        provider_session_id: wake.provider_session_id.clone(),
    })
}

/// What a tab learns when it mounts: the wakes waiting for it, and the `auto_wake`
/// its peer record holds (absent when no record is bound to the tab).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PeerInboxPending {
    pub wakes: Vec<PeerWake>,
    pub auto_wake: Option<bool>,
}

/// Matches an `agy` peer record bound to `session_id`, canonicalizing legacy
/// provider aliases (e.g. `"antigravity"` -> `"agy"`) so the stored fast path
/// selects the exact same first stored record as `list_reconciled_peers`.
fn matches_agy_tab(record: &crate::engine::agent_bus::PeerRecord, session_id: &str) -> bool {
    crate::engine::agent_bus::canonical_provider(&record.provider) == "agy"
        && record.terminal_session_id.as_deref() == Some(session_id)
}

fn peer_for_tab(repo: &str, session_id: &str) -> Option<crate::engine::agent_bus::PeerRecord> {
    if let Ok(stored) = crate::engine::agent_bus::list_stored_peers(repo) {
        if let Some(record) = stored
            .into_iter()
            .filter(|record| matches_agy_tab(record, session_id))
            .min_by(|a, b| a.peer_id.cmp(&b.peer_id))
        {
            return Some(record);
        }
    }
    crate::engine::agent_bus::list_reconciled_peers(repo)
        .ok()?
        .into_iter()
        .map(|peer| peer.record)
        .find(|record| matches_agy_tab(record, session_id))
}

/// The wakes waiting for a tab, pruned against the mailbox, plus its stored
/// `auto_wake`. `repo` is the tab's own working tree.
pub fn inbox_pending(
    queue: &PeerWakeQueue,
    session_id: &str,
    provider_session_id: Option<&str>,
    repo: Option<&str>,
) -> PeerInboxPending {
    PeerInboxPending {
        wakes: queue.pending_for(session_id, provider_session_id, mailbox_still_pending),
        auto_wake: repo
            .and_then(|repo| peer_for_tab(repo, session_id))
            .map(|record| record.auto_wake),
    }
}

/// Persists the pill's Auto-wake choice on the peer record bound to `session_id`.
/// Only a person's click reaches this (the command is the IPC path), so it is a
/// `PeerWriter::Person` write. It updates an existing record and never creates
/// one, so a tab no peer record names is refused rather than registered, and it
/// needs the repository's trust grant like every other peers.json write.
pub fn set_auto_wake(repo: &str, session_id: &str, enabled: bool) -> Result<bool, String> {
    crate::repository_trust::require(std::path::Path::new(repo))
        .map_err(|e| e.message().to_string())?;
    let record = peer_for_tab(repo, session_id)
        .ok_or_else(|| "no agy peer record is bound to this terminal".to_string())?;
    let updated = crate::engine::agent_bus::upsert_peer_as(
        repo,
        crate::engine::agent_bus::PeerUpsert {
            peer_id: Some(record.peer_id),
            provider: record.provider,
            surface: record.surface,
            worktree_path: record.worktree_path,
            auto_wake: Some(enabled),
            ..Default::default()
        },
        crate::engine::agent_bus::PeerWriter::Person,
    )
    .map_err(|e| e.into_command_error().message().to_string())?;
    Ok(updated.auto_wake)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wake(msg: &str, session: &str) -> PeerWake {
        PeerWake {
            session_id: Some(session.into()),
            provider_session_id: None,
            peer_id: "agy:peer".into(),
            from_peer: Some("claude:other".into()),
            msg_id: msg.into(),
            repo: "/r".into(),
        }
    }

    #[test]
    fn an_opted_in_idle_peer_is_scheduled_not_woken() {
        assert_eq!(banner_delivery_outcome(true, "idle"), "wake_scheduled");
        assert_eq!(
            banner_delivery_outcome(false, "idle"),
            "awaiting_banner_confirm"
        );
        assert_eq!(
            banner_delivery_outcome(true, "running"),
            "awaiting_banner_confirm"
        );
    }

    #[test]
    fn push_deduplicates_by_msg_id() {
        let queue = PeerWakeQueue::default();
        assert!(queue.push(wake("m1", "t1")));
        assert!(!queue.push(wake("m1", "t1")));
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn the_queue_is_bounded_and_evicts_the_oldest() {
        let queue = PeerWakeQueue::default();
        for n in 0..(MAX_PENDING_WAKES + 5) {
            queue.push(wake(&format!("m{n}"), "t1"));
        }
        assert_eq!(queue.len(), MAX_PENDING_WAKES);
        let pending = queue.pending_for("t1", None, |_| true);
        assert_eq!(pending.first().map(|w| w.msg_id.as_str()), Some("m5"));
    }

    #[test]
    fn pending_for_drops_what_the_mailbox_no_longer_holds() {
        let queue = PeerWakeQueue::default();
        queue.push(wake("claimed", "t1"));
        queue.push(wake("waiting", "t1"));
        queue.push(wake("other-tab", "t2"));
        let pending = queue.pending_for("t1", None, |w| w.msg_id != "claimed");
        assert_eq!(
            pending
                .iter()
                .map(|w| w.msg_id.as_str())
                .collect::<Vec<_>>(),
            ["waiting"]
        );
        assert_eq!(queue.len(), 2, "the claimed wake is gone for good");
    }

    #[test]
    fn a_wake_is_found_by_conversation_id_when_the_tab_id_is_unknown() {
        let queue = PeerWakeQueue::default();
        let mut by_conversation = wake("m1", "t1");
        by_conversation.provider_session_id = Some("AAAA-1".into());
        queue.push(by_conversation);
        assert_eq!(queue.pending_for("t9", Some("aaaa-1"), |_| true).len(), 1);
        assert!(queue.pending_for("t9", Some("bbbb"), |_| true).is_empty());
    }

    #[test]
    fn the_banner_names_the_sender_and_is_keyed_by_the_tab() {
        let notice = wake_notice(&wake("m1", "term-1")).expect("a valid key");
        assert_eq!(notice.key, "term-1");
        assert!(
            notice.event.is_none(),
            "a pending message must not stand as a blocking question"
        );
        assert!(notice.detail.as_deref().unwrap().contains("claude:other"));
        let mut bad = wake("m1", "bad key!");
        assert!(wake_notice(&bad).is_none());
        bad.session_id = None;
        assert!(wake_notice(&bad).is_none());
    }

    fn registered_agy(repo: &str, auto_wake: bool) {
        crate::engine::agent_bus::upsert_peer(
            repo,
            crate::engine::agent_bus::PeerUpsert {
                peer_id: Some("agy:term-pill".into()),
                provider: "agy".into(),
                surface: "terminal".into(),
                terminal_session_id: Some("term-pill".into()),
                worktree_path: repo.into(),
                auto_wake: Some(auto_wake),
                ..Default::default()
            },
        )
        .unwrap();
    }

    #[test]
    fn the_pills_auto_wake_choice_is_stored_on_the_peer_record() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(repo_dir.path());
        registered_agy(repo, false);
        let queue = PeerWakeQueue::default();
        assert_eq!(
            inbox_pending(&queue, "term-pill", None, Some(repo)).auto_wake,
            Some(false)
        );
        assert_eq!(set_auto_wake(repo, "term-pill", true), Ok(true));
        assert_eq!(
            inbox_pending(&queue, "term-pill", None, Some(repo)).auto_wake,
            Some(true),
            "the Rust side now sees what the toggle shows"
        );
        assert_eq!(set_auto_wake(repo, "term-pill", false), Ok(false));
    }

    #[test]
    fn auto_wake_is_refused_in_a_repository_that_is_not_trusted() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap();
        // The fixture's git init trusts it; withdraw that. The peer record exists,
        // and the write is still refused.
        registered_agy(repo, false);
        crate::repository_trust::revoke(repo).unwrap();
        assert!(set_auto_wake(repo, "term-pill", true).is_err());
        crate::test_support::trust_repo(repo_dir.path());
        let queue = PeerWakeQueue::default();
        assert_eq!(
            inbox_pending(&queue, "term-pill", None, Some(repo)).auto_wake,
            Some(false),
            "the refused write left the record as it was"
        );
    }

    #[test]
    fn a_wake_leaves_the_pending_list_when_the_real_mailbox_claims_it() {
        use crate::agent_mailbox::Mailbox;
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", &home)
            .set("XDG_CONFIG_HOME", home.join(".config"));
        let conversation = "3b1f6a52-84c0-4d9e-b7a1-2c5d9e0f4a68";
        let mailbox = Mailbox::at_default().unwrap();
        // The bus `msg_id` is the mailbox's request id (mcp/a2a.rs deposits it so).
        mailbox
            .deposit(
                conversation,
                "msg-real",
                "hello",
                std::time::SystemTime::now(),
            )
            .unwrap();
        let mut held = wake("msg-real", "term-real");
        held.provider_session_id = Some(conversation.into());
        let queue = PeerWakeQueue::default();
        queue.push(held);
        assert_eq!(
            queue
                .pending_for("term-real", None, mailbox_still_pending)
                .len(),
            1,
            "an unclaimed message keeps its wake"
        );
        assert!(mailbox
            .mark_claimed_by_id(conversation, "msg-real", std::time::SystemTime::now())
            .unwrap());
        assert!(
            queue
                .pending_for("term-real", None, mailbox_still_pending)
                .is_empty(),
            "a claimed message drops its wake"
        );
        assert_eq!(queue.len(), 0);
    }

    #[test]
    fn auto_wake_is_never_written_for_a_tab_with_no_peer_record() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(repo_dir.path());
        assert!(set_auto_wake(repo, "term-nobody", true).is_err());
        let peers = crate::engine::agent_bus::list_reconciled_peers(repo).unwrap();
        assert!(
            peers.is_empty(),
            "a refused write must not register a peer: {peers:?}"
        );
    }

    #[test]
    fn push_does_not_block_while_pending_for_probes_mailbox() {
        use std::sync::mpsc;

        let queue = PeerWakeQueue::default();
        queue.push(wake("initial", "t1"));

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (pushed_tx, pushed_rx) = mpsc::channel::<()>();

        let probe_queue = queue.clone();
        let handle = std::thread::spawn(move || {
            probe_queue.pending_for("t1", None, |_| {
                let _ = entered_tx.send(());
                pushed_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("concurrent push should complete while still_pending is running");
                true
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("pending_for should enter still_pending");

        let start = Instant::now();
        let fresh = queue.push(wake("concurrent", "t1"));
        let push_elapsed = start.elapsed();
        assert!(fresh);
        assert!(
            push_elapsed < Duration::from_secs(1),
            "push should not block on still_pending (took {push_elapsed:?})"
        );

        pushed_tx.send(()).unwrap();
        let pending = handle.join().unwrap();
        // Concurrent push was not part of the probed snapshot, so it stays queued
        // rather than being returned unchecked.
        assert_eq!(
            pending
                .iter()
                .map(|w| w.msg_id.as_str())
                .collect::<Vec<_>>(),
            ["initial"]
        );
        assert_eq!(queue.len(), 2);
        let follow_up = queue.pending_for("t1", None, |_| true);
        assert_eq!(
            follow_up
                .iter()
                .map(|w| w.msg_id.as_str())
                .collect::<Vec<_>>(),
            ["initial", "concurrent"]
        );
    }

    #[test]
    fn concurrent_push_for_same_msg_id_survives_stale_prune() {
        use std::sync::mpsc;

        let queue = PeerWakeQueue::default();
        let mut old_wake = wake("m-aba", "t1");
        old_wake.from_peer = Some("old-sender".into());
        queue.push(old_wake);

        let (entered_tx, entered_rx) = mpsc::channel::<()>();
        let (pushed_tx, pushed_rx) = mpsc::channel::<()>();

        let probe_queue = queue.clone();
        let handle = std::thread::spawn(move || {
            probe_queue.pending_for("t1", None, |_| {
                let _ = entered_tx.send(());
                pushed_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("concurrent re-push should complete while still_pending is running");
                // Report the older snapshot as no longer pending.
                false
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("pending_for should enter still_pending");

        let mut new_wake = wake("m-aba", "t1");
        new_wake.from_peer = Some("new-sender".into());
        assert!(
            !queue.push(new_wake),
            "replacing the existing msg_id reports fresh = false"
        );

        pushed_tx.send(()).unwrap();
        let pending = handle.join().unwrap();
        assert!(
            pending.is_empty(),
            "in-flight call must not return the unprobed replacement"
        );
        assert_eq!(queue.len(), 1, "the newer push must survive stale pruning");

        let follow_up = queue.pending_for("t1", None, |_| true);
        assert_eq!(follow_up.len(), 1);
        assert_eq!(follow_up[0].msg_id, "m-aba");
        assert_eq!(follow_up[0].from_peer.as_deref(), Some("new-sender"));
    }

    #[test]
    fn wake_expiring_during_probe_is_pruned_and_not_returned() {
        let queue = PeerWakeQueue::default();
        queue.push(wake("m-ttl", "t1"));

        let pending = queue.pending_for_with_ttl("t1", None, Duration::from_millis(15), |_| {
            std::thread::sleep(Duration::from_millis(25));
            true
        });
        assert!(
            pending.is_empty(),
            "wake that expired during still_pending must not be returned"
        );
        assert_eq!(queue.len(), 0, "expired wake must be pruned from the queue");
    }

    #[test]
    fn stored_agy_peer_resolves_without_reconciling_worktrees() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(repo_dir.path());
        registered_agy(repo, false);

        let queue = PeerWakeQueue::default();
        let before = crate::engine::agent_bus::peer_listings_started();

        let pending = inbox_pending(&queue, "term-pill", None, Some(repo));
        assert_eq!(pending.auto_wake, Some(false));
        assert_eq!(set_auto_wake(repo, "term-pill", true), Ok(true));
        let pending_after = inbox_pending(&queue, "term-pill", None, Some(repo));
        assert_eq!(pending_after.auto_wake, Some(true));

        let after = crate::engine::agent_bus::peer_listings_started();
        assert_eq!(
            after, before,
            "stored agy peer must resolve via list_stored_peers without spawning git worktree list"
        );
    }

    #[test]
    fn legacy_antigravity_peer_canonicalizes_and_matches_reconciled_order() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(repo_dir.path());

        // Seed two stored rows, then rewrite `peers.json` on disk to simulate
        // a legacy `"antigravity"` row alongside a later `"agy"` row bound to
        // the same `terminal_session_id`.
        crate::engine::agent_bus::upsert_peer(
            repo,
            crate::engine::agent_bus::PeerUpsert {
                peer_id: Some("agy:a-legacy-first".into()),
                provider: "agy".into(),
                surface: "terminal".into(),
                terminal_session_id: Some("term-dup".into()),
                worktree_path: repo.into(),
                auto_wake: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        crate::engine::agent_bus::upsert_peer(
            repo,
            crate::engine::agent_bus::PeerUpsert {
                peer_id: Some("agy:b-later-second".into()),
                provider: "agy".into(),
                surface: "terminal".into(),
                terminal_session_id: Some("term-other".into()),
                worktree_path: repo.into(),
                auto_wake: Some(true),
                ..Default::default()
            },
        )
        .unwrap();

        let peers_path = repo_dir.path().join(".git/gitpulse/lanes/peers.json");
        let raw = std::fs::read_to_string(&peers_path).unwrap();
        let patched = raw
            .replacen("\"provider\": \"agy\"", "\"provider\": \"antigravity\"", 1)
            .replacen(
                "\"terminal_session_id\": \"term-other\"",
                "\"terminal_session_id\": \"term-dup\"",
                1,
            );
        assert_ne!(raw, patched, "expected peers.json fixture to be rewritten");
        std::fs::write(&peers_path, patched).unwrap();

        let reconciled_match = crate::engine::agent_bus::list_reconciled_peers(repo)
            .unwrap()
            .into_iter()
            .map(|p| p.record)
            .find(|r| r.provider == "agy" && r.terminal_session_id.as_deref() == Some("term-dup"))
            .expect("reconciled lookup should find legacy antigravity row");
        let fast_match = peer_for_tab(repo, "term-dup").expect("stored fast path should match");
        assert_eq!(fast_match.peer_id, "agy:a-legacy-first");
        assert_eq!(fast_match.peer_id, reconciled_match.peer_id);

        assert_eq!(set_auto_wake(repo, "term-dup", true), Ok(true));
        let stored_after = crate::engine::agent_bus::list_stored_peers(repo).unwrap();
        let legacy_after = stored_after
            .iter()
            .find(|r| r.peer_id == "agy:a-legacy-first")
            .unwrap();
        assert!(
            legacy_after.auto_wake,
            "set_auto_wake must update the same first peer record"
        );
    }
}
