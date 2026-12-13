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
    /// Releases the internal mutex before calling `still_pending` so mailbox
    /// disk scans do not block concurrent `push` calls. Pruned entries are
    /// matched by their monotonic `seq` so a concurrent `push` with the same
    /// `msg_id` is never dropped by a stale probe.
    pub fn pending_for(
        &self,
        session_id: &str,
        provider_session_id: Option<&str>,
        still_pending: impl Fn(&PeerWake) -> bool,
    ) -> Vec<PeerWake> {
        let snapshot: Vec<(u64, PeerWake)> = {
            let Ok(mut state) = self.held.lock() else {
                return Vec::new();
            };
            state.held.retain(|h| h.queued_at.elapsed() < WAKE_TTL);
            state.held.iter().map(|h| (h.seq, h.wake.clone())).collect()
        };

        let rejected_seqs: Vec<u64> = snapshot
            .iter()
            .filter_map(|(seq, wake)| (!still_pending(wake)).then_some(*seq))
            .collect();

        let Ok(mut state) = self.held.lock() else {
            return Vec::new();
        };
        state
            .held
            .retain(|h| h.queued_at.elapsed() < WAKE_TTL && !rejected_seqs.contains(&h.seq));
        state
            .held
            .iter()
            .filter(|h| h.wake.targets(session_id, provider_session_id))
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

fn is_agy_for_tab(record: &crate::engine::agent_bus::PeerRecord, session_id: &str) -> bool {
    record.provider == "agy" && record.terminal_session_id.as_deref() == Some(session_id)
}

fn peer_for_tab(repo: &str, session_id: &str) -> Option<crate::engine::agent_bus::PeerRecord> {
    if let Ok(stored) = crate::engine::agent_bus::list_stored_peers(repo) {
        if let Some(record) = stored
            .into_iter()
            .find(|record| is_agy_for_tab(record, session_id))
        {
            return Some(record);
        }
    }
    crate::engine::agent_bus::list_reconciled_peers(repo)
        .ok()?
        .into_iter()
        .map(|peer| peer.record)
        .find(|record| is_agy_for_tab(record, session_id))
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
    fn push_completes_while_pending_for_is_probing_mailbox() {
        let queue = PeerWakeQueue::default();
        queue.push(wake("m1", "t1"));

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let q_probe = queue.clone();

        let probe_thread = std::thread::spawn(move || {
            q_probe.pending_for("t1", None, move |w| {
                if w.msg_id == "m1" {
                    entered_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                true
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("pending_for should enter still_pending callback");

        // Must complete without waiting for pending_for to finish probing.
        assert!(queue.push(wake("m2", "t1")));

        release_tx.send(()).unwrap();
        let pending = probe_thread.join().unwrap();
        assert_eq!(
            pending
                .iter()
                .map(|w| w.msg_id.as_str())
                .collect::<Vec<_>>(),
            ["m1", "m2"]
        );
        assert_eq!(queue.len(), 2);
    }

    #[test]
    fn pending_for_does_not_prune_a_re_pushed_wake_with_the_same_msg_id() {
        let queue = PeerWakeQueue::default();
        let mut first = wake("m-aba", "t1");
        first.from_peer = Some("claude:first".into());
        queue.push(first);

        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let q_probe = queue.clone();

        let probe_thread = std::thread::spawn(move || {
            q_probe.pending_for("t1", None, move |w| {
                if w.msg_id == "m-aba" {
                    entered_tx.send(()).unwrap();
                    release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    return false;
                }
                true
            })
        });

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("pending_for should enter still_pending callback");

        let mut replacement = wake("m-aba", "t1");
        replacement.from_peer = Some("claude:replacement".into());
        assert!(!queue.push(replacement));

        release_tx.send(()).unwrap();
        let pending = probe_thread.join().unwrap();
        assert_eq!(
            pending.len(),
            1,
            "re-pushed wake must survive stale pruning"
        );
        assert_eq!(pending[0].msg_id, "m-aba");
        assert_eq!(
            pending[0].from_peer.as_deref(),
            Some("claude:replacement"),
            "the newer wake instance must be preserved"
        );
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn stored_agy_peer_skips_worktree_reconciliation_while_missing_peer_falls_back() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(repo_dir.path());
        registered_agy(repo, false);

        let queue = PeerWakeQueue::default();
        let before = crate::engine::agent_bus::peer_listings_started();

        assert_eq!(
            inbox_pending(&queue, "term-pill", None, Some(repo)).auto_wake,
            Some(false)
        );
        assert_eq!(
            crate::engine::agent_bus::peer_listings_started(),
            before,
            "inbox_pending must resolve stored agy peers without git worktree list"
        );

        assert_eq!(set_auto_wake(repo, "term-pill", true), Ok(true));
        assert_eq!(
            crate::engine::agent_bus::peer_listings_started(),
            before,
            "set_auto_wake must resolve stored agy peers without git worktree list"
        );

        assert_eq!(
            inbox_pending(&queue, "term-unregistered", None, Some(repo)).auto_wake,
            None
        );
        assert!(
            crate::engine::agent_bus::peer_listings_started() > before,
            "missing stored peer must still fall back to list_reconciled_peers"
        );
    }

    #[test]
    fn peer_inbox_commands_do_not_block_current_thread_tokio_runtime() {
        use tauri::Manager;

        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_str().unwrap().to_string();
        crate::test_support::trust_repo(repo_dir.path());
        registered_agy(&repo, false);

        let app = tauri::test::mock_builder()
            .manage(crate::terminal::TerminalSessions::default())
            .manage(crate::desktop::DesktopState::default())
            .build(crate::context())
            .unwrap();

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        // Hold the PeerWakeQueue lock on a helper thread and release it only from a concurrent
        // async timer task on the single-threaded runtime. If cmd_peer_inbox_pending ran on the
        // Tokio worker thread instead of the terminal control pool, acquiring the mutex would deadlock the
        // runtime and prevent the timer task from ever firing.
        rt.block_on(async {
            let held_arc = Arc::clone(&app.state::<crate::desktop::DesktopState>().peer_wakes.held);
            let (locked_tx, locked_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let holder = std::thread::spawn(move || {
                let _guard = held_arc.lock().unwrap();
                locked_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            });
            locked_rx.recv_timeout(Duration::from_secs(5)).unwrap();

            let releaser = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let _ = release_tx.send(());
            });

            let pending = tokio::time::timeout(
                Duration::from_secs(5),
                crate::cmd_peer_inbox_pending(
                    app.state::<crate::terminal::TerminalSessions>(),
                    app.state::<crate::desktop::DesktopState>(),
                    "term-pill".into(),
                    None,
                    Some(repo.clone()),
                ),
            )
            .await
            .expect("cmd_peer_inbox_pending must not block the current_thread Tokio runtime")
            .expect("cmd_peer_inbox_pending should succeed");
            releaser.await.unwrap();
            holder.join().unwrap();
            assert_eq!(pending.auto_wake, Some(false));
        });

        // Verify cmd_peer_set_auto_wake also runs off the current_thread Tokio worker so a
        // concurrent async timer task can run while set_auto_wake executes (including fallback
        // reconciliation on an unregistered tab).
        rt.block_on(async {
            let (timer_done_tx, timer_done_rx) = tokio::sync::oneshot::channel();
            let timer = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(5)).await;
                let _ = timer_done_tx.send(Instant::now());
            });

            let set_res = crate::cmd_peer_set_auto_wake(
                app.state::<crate::terminal::TerminalSessions>(),
                repo.clone(),
                "term-pill".into(),
                true,
            )
            .await
            .expect("cmd_peer_set_auto_wake should persist true");
            assert!(set_res);

            let unregistered = crate::cmd_peer_set_auto_wake(
                app.state::<crate::terminal::TerminalSessions>(),
                repo.clone(),
                "term-unregistered".into(),
                true,
            )
            .await;
            assert!(unregistered.is_err());

            timer.await.unwrap();
            assert!(timer_done_rx.await.is_ok());
        });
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
            push_elapsed < crate::test_support::coverage_relaxed(Duration::from_secs(1)),
            "push should not block on still_pending (took {push_elapsed:?})"
        );

        pushed_tx.send(()).unwrap();
        let pending = handle.join().unwrap();
        assert_eq!(
            pending
                .iter()
                .map(|w| w.msg_id.as_str())
                .collect::<Vec<_>>(),
            ["initial", "concurrent"]
        );
        assert_eq!(queue.len(), 2);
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
        assert_eq!(
            pending.len(),
            1,
            "the newer push must survive stale pruning"
        );
        assert_eq!(pending[0].msg_id, "m-aba");
        assert_eq!(pending[0].from_peer.as_deref(), Some("new-sender"));
        assert_eq!(queue.len(), 1);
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
}
