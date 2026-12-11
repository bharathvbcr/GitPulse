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
use std::sync::Mutex;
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
    wake: PeerWake,
    queued_at: Instant,
}

/// Bounded, `msg_id`-keyed store of pending wakes. Lives in `DesktopState`, so
/// it survives the main window's hibernation.
#[derive(Default)]
pub struct PeerWakeQueue {
    held: Mutex<VecDeque<Held>>,
}

impl PeerWakeQueue {
    /// Records `wake`. A second wake for the same `msg_id` replaces the first
    /// rather than stacking. Returns whether the queue did not already hold it.
    pub fn push(&self, wake: PeerWake) -> bool {
        let Ok(mut held) = self.held.lock() else {
            return false;
        };
        let known = held.iter().position(|h| h.wake.msg_id == wake.msg_id);
        let fresh = known.is_none();
        if let Some(index) = known {
            held.remove(index);
        }
        while held.len() >= MAX_PENDING_WAKES {
            held.pop_front();
        }
        held.push_back(Held {
            wake,
            queued_at: Instant::now(),
        });
        fresh
    }

    /// Drops every wake `still_pending` rejects or that outlived [`WAKE_TTL`],
    /// then returns, oldest first, the ones aimed at this session.
    pub fn pending_for(
        &self,
        session_id: &str,
        provider_session_id: Option<&str>,
        still_pending: impl Fn(&PeerWake) -> bool,
    ) -> Vec<PeerWake> {
        let Ok(mut held) = self.held.lock() else {
            return Vec::new();
        };
        held.retain(|h| h.queued_at.elapsed() < WAKE_TTL && still_pending(&h.wake));
        held.iter()
            .filter(|h| h.wake.targets(session_id, provider_session_id))
            .map(|h| h.wake.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.held.lock().map_or(0, |held| held.len())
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
pub(crate) fn banner_delivery_outcome(auto_wake: bool, turn_state: &str) -> &'static str {
    if auto_wake && turn_state == "idle" {
        "wake_scheduled"
    } else {
        "awaiting_banner_confirm"
    }
}

/// The desktop banner for a wake: the heading is fixed by the alert hub, so the
/// sender goes in the detail. Keyed by the terminal session so a click opens it.
/// It names no event, so it is informational: an `agent_needs_input` would
/// stand as a blocking question on the tab, which a pending message is not.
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

fn peer_for_tab(repo: &str, session_id: &str) -> Option<crate::engine::agent_bus::PeerRecord> {
    crate::engine::agent_bus::list_reconciled_peers(repo)
        .ok()?
        .into_iter()
        .map(|peer| peer.record)
        .find(|record| {
            record.provider == "agy" && record.terminal_session_id.as_deref() == Some(session_id)
        })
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

/// Outcome returned by a [`PeerWakeAdapter`] when it handles delivery to a live peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerWakeOutcome {
    pub delivery_outcome: &'static str,
    pub channel: &'static str,
}

/// Context passed to each [`PeerWakeAdapter`] during `serve_agent_deliver`.
pub struct PeerWakeContext<'a, R: tauri::Runtime> {
    pub app: &'a tauri::AppHandle<R>,
    pub repo: &'a str,
    pub msg_id: &'a str,
    pub peer: &'a crate::engine::agent_bus::ReconciledPeer,
    pub message: Option<&'a crate::engine::agent_bus::AgentBusMessage>,
}

/// Runtime-specific peer wake strategy registered in [`PeerWakeAdapterRegistry`].
pub trait PeerWakeAdapter<R: tauri::Runtime>: Send + Sync {
    /// Short identifier of this adapter (`managed`, `mavi`, `acp`, `agy`, `claude`, `codex`, `cursor`).
    fn name(&self) -> &'static str;

    /// Whether this adapter handles `peer`.
    fn matches(&self, peer: &crate::engine::agent_bus::PeerRecord) -> bool;

    /// Attempts to wake or notify `peer`. Returning `None` falls back to
    /// mailbox-queued hook-boundary delivery.
    fn wake(&self, ctx: &PeerWakeContext<'_, R>) -> Option<PeerWakeOutcome>;
}

/// Ordered registry of [`PeerWakeAdapter`] implementations used by
/// `desktop::serve_agent_deliver`.
pub struct PeerWakeAdapterRegistry<R: tauri::Runtime> {
    adapters: Vec<Box<dyn PeerWakeAdapter<R>>>,
}

impl<R: tauri::Runtime> PeerWakeAdapterRegistry<R> {
    /// Builds the default registry with full parity across all supported
    /// coding-agent runtimes: `managed`, `mavi`, `acp`, `agy`, `claude`,
    /// `codex`, and `cursor`.
    pub fn default_for_app() -> Self {
        Self {
            adapters: vec![
                Box::new(ManagedWakeAdapter),
                Box::new(MaviWakeAdapter),
                Box::new(AcpWakeAdapter),
                Box::new(AgyWakeAdapter),
                Box::new(HookWaiterWakeAdapter::new("claude")),
                Box::new(HookWaiterWakeAdapter::new("codex")),
                Box::new(HookWaiterWakeAdapter::new("cursor")),
            ],
        }
    }

    /// Names of all registered adapters in dispatch order.
    pub fn adapter_names(&self) -> Vec<&'static str> {
        self.adapters.iter().map(|a| a.name()).collect()
    }

    /// Dispatches `ctx` to the first matching adapter.
    pub fn dispatch(&self, ctx: &PeerWakeContext<'_, R>) -> Option<PeerWakeOutcome> {
        for adapter in &self.adapters {
            if adapter.matches(&ctx.peer.record) {
                return adapter.wake(ctx);
            }
        }
        None
    }
}

struct ManagedWakeAdapter;

impl<R: tauri::Runtime> PeerWakeAdapter<R> for ManagedWakeAdapter {
    fn name(&self) -> &'static str {
        "managed"
    }

    fn matches(&self, peer: &crate::engine::agent_bus::PeerRecord) -> bool {
        peer.surface == "managed"
    }

    fn wake(&self, ctx: &PeerWakeContext<'_, R>) -> Option<PeerWakeOutcome> {
        use tauri::Manager as _;
        let (Some(run_id), Some(wb), Some(m)) = (
            ctx.peer.record.run_id.clone(),
            ctx.app
                .try_state::<crate::workbench::WorkbenchState>()
                .map(|s| s.inner().clone()),
            ctx.message,
        ) else {
            return None;
        };
        let formatted = super::managed_peer_xml(ctx.msg_id, m, &ctx.peer.record.peer_id);
        let req_id: String = ctx
            .msg_id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .take(64)
            .collect();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let run_id_clone = run_id.clone();
        let _ = crate::supervisor::spawn_one_of_many(
            "agent-deliver-managed",
            "agent-deliver",
            move || {
                let res = crate::workbench::managed_run::deliver_peer_follow_up(
                    &wb,
                    &run_id_clone,
                    &req_id,
                    &formatted,
                );
                let _ = tx.send(res);
            },
        );
        if let Ok(Ok(ans)) = rx.recv_timeout(std::time::Duration::from_millis(2800)) {
            let state = ans["state"].as_str().unwrap_or_default();
            if matches!(state, "delivered" | "queued") {
                let _ = crate::engine::agent_bus::ack_messages(
                    ctx.repo,
                    &ctx.peer.record.peer_id,
                    &[ctx.msg_id.to_owned()],
                );
                if let (Some(sid), Ok(mb)) = (
                    ctx.peer.record.provider_session_id.as_deref(),
                    crate::agent_mailbox::Mailbox::at_default(),
                ) {
                    let _ = mb.mark_claimed_by_id(sid, ctx.msg_id, std::time::SystemTime::now());
                }
                let outcome = if state == "queued" {
                    "queued_for_next_turn"
                } else {
                    "woken_immediately"
                };
                return Some(PeerWakeOutcome {
                    delivery_outcome: outcome,
                    channel: "managed",
                });
            }
        }
        Some(PeerWakeOutcome {
            delivery_outcome: "queued_for_hook_boundary",
            channel: "mailbox",
        })
    }
}

struct MaviWakeAdapter;

impl<R: tauri::Runtime> PeerWakeAdapter<R> for MaviWakeAdapter {
    fn name(&self) -> &'static str {
        "mavi"
    }

    fn matches(&self, peer: &crate::engine::agent_bus::PeerRecord) -> bool {
        peer.surface == "mavi" || peer.provider == "mavi"
    }

    fn wake(&self, ctx: &PeerWakeContext<'_, R>) -> Option<PeerWakeOutcome> {
        use tauri::Manager as _;
        if ctx.peer.record.turn_state == "working" {
            return None;
        }
        let mavi = ctx.app.try_state::<crate::mavi::MaviState>()?;
        match mavi.wake_peer(&ctx.peer.record.peer_id) {
            Ok(Some(_turn)) => Some(PeerWakeOutcome {
                delivery_outcome: "woken_immediately",
                channel: "mavi",
            }),
            Ok(None) | Err(_) => None,
        }
    }
}

struct AcpWakeAdapter;

impl<R: tauri::Runtime> PeerWakeAdapter<R> for AcpWakeAdapter {
    fn name(&self) -> &'static str {
        "acp"
    }

    fn matches(&self, peer: &crate::engine::agent_bus::PeerRecord) -> bool {
        peer.surface == "acp" || peer.provider == "acp"
    }

    fn wake(&self, ctx: &PeerWakeContext<'_, R>) -> Option<PeerWakeOutcome> {
        if ctx.peer.record.turn_state == "working" {
            return None;
        }
        match crate::acp::wake_registered_peer(&ctx.peer.record.peer_id) {
            Ok(true) => Some(PeerWakeOutcome {
                delivery_outcome: "woken_immediately",
                channel: "acp",
            }),
            Ok(false) | Err(_) => None,
        }
    }
}

struct AgyWakeAdapter;

impl<R: tauri::Runtime> PeerWakeAdapter<R> for AgyWakeAdapter {
    fn name(&self) -> &'static str {
        "agy"
    }

    fn matches(&self, peer: &crate::engine::agent_bus::PeerRecord) -> bool {
        peer.provider == "agy"
    }

    fn wake(&self, ctx: &PeerWakeContext<'_, R>) -> Option<PeerWakeOutcome> {
        use tauri::Manager as _;
        if ctx.peer.record.turn_state == "working" {
            return None;
        }
        let tid = ctx.peer.record.terminal_session_id.as_deref()?;
        let main_live =
            !super::should_queue_for_main(ctx.app) && ctx.app.get_webview_window("main").is_some();
        // The PTY lives in this process, so its foreground is known even
        // while the window is hibernated.
        let agy_foreground = ctx
            .app
            .try_state::<crate::terminal::TerminalSessions>()
            .and_then(|ts| crate::terminal::session_context(ts.inner(), tid).ok())
            .is_some_and(|session_ctx| {
                crate::terminal::is_agy_foreground_process(session_ctx.process.as_deref())
            });
        if !agy_foreground {
            return None;
        }
        let outcome = super::schedule_agy_banner_wake(
            ctx.app,
            &ctx.peer.record,
            ctx.message.map(|m| m.from_agent.as_str()),
            ctx.msg_id,
            ctx.repo,
            main_live,
        );
        Some(PeerWakeOutcome {
            delivery_outcome: outcome,
            channel: "banner",
        })
    }
}

/// Shared wake adapter for hook-driven CLI/IDE peers (`claude`, `codex`, `cursor`).
///
/// 1. If a `waylode-hook deliver` waiter is actively listening on the peer's
///    mailbox session key, reports `woken_immediately` on `channel: "mailbox"`.
/// 2. Otherwise, if the peer is idle in a live hosted Waylode terminal tab and
///    the main window is mounted, emits `PEER_INBOX_EVENT` (`waiter_expired: true`)
///    and reports `awaiting_banner_confirm` on `channel: "banner"`.
struct HookWaiterWakeAdapter {
    provider: &'static str,
}

impl HookWaiterWakeAdapter {
    const fn new(provider: &'static str) -> Self {
        Self { provider }
    }
}

impl<R: tauri::Runtime> PeerWakeAdapter<R> for HookWaiterWakeAdapter {
    fn name(&self) -> &'static str {
        self.provider
    }

    fn matches(&self, peer: &crate::engine::agent_bus::PeerRecord) -> bool {
        peer.provider == self.provider
    }

    fn wake(&self, ctx: &PeerWakeContext<'_, R>) -> Option<PeerWakeOutcome> {
        use tauri::{Emitter as _, Manager as _};
        let sid = ctx.peer.record.provider_session_id.as_deref()?;
        let listening = crate::agent_mailbox::Mailbox::at_default()
            .ok()
            .is_some_and(|mb| mb.listening(sid, std::time::SystemTime::now()));
        if listening {
            return Some(PeerWakeOutcome {
                delivery_outcome: "woken_immediately",
                channel: "mailbox",
            });
        }
        if ctx.peer.record.turn_state == "working" {
            return None;
        }
        let tid = ctx.peer.record.terminal_session_id.as_deref()?;
        let main_live =
            !super::should_queue_for_main(ctx.app) && ctx.app.get_webview_window("main").is_some();
        let peer_live = main_live
            && ctx
                .app
                .try_state::<crate::terminal::TerminalSessions>()
                .and_then(|ts| crate::terminal::session_context(ts.inner(), tid).ok())
                .is_some_and(|session_ctx| {
                    !matches!(
                        session_ctx.process.as_deref(),
                        None | Some(
                            "zsh"
                                | "bash"
                                | "sh"
                                | "fish"
                                | "dash"
                                | "csh"
                                | "tcsh"
                                | "ksh"
                                | "pwsh"
                                | "powershell"
                                | "cmd"
                        )
                    )
                });
        if !peer_live {
            return None;
        }
        let _ = ctx.app.emit(
            super::PEER_INBOX_EVENT,
            serde_json::json!({
                "session_id": ctx.peer.record.terminal_session_id,
                "provider_session_id": ctx.peer.record.provider_session_id,
                "peer_id": ctx.peer.record.peer_id,
                "from_peer": ctx.message.map(|m| m.from_agent.as_str()),
                "msg_id": ctx.msg_id,
                "repo": ctx.repo,
                "waiter_expired": true,
            }),
        );
        Some(PeerWakeOutcome {
            delivery_outcome: "awaiting_banner_confirm",
            channel: "banner",
        })
    }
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
    fn peer_wake_adapter_registry_covers_all_seven_supported_runtimes() {
        let registry = PeerWakeAdapterRegistry::<tauri::test::MockRuntime>::default_for_app();
        assert_eq!(
            registry.adapter_names(),
            vec!["managed", "mavi", "acp", "agy", "claude", "codex", "cursor"]
        );
    }

    #[test]
    fn hook_waiter_adapters_report_immediate_wake_for_codex_and_cursor_when_listening() {
        use crate::agent_mailbox::Mailbox;
        let serial = crate::test_support::env::env_serial();
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("HOME", &home)
            .set("XDG_CONFIG_HOME", home.join(".config"));

        let app = tauri::test::mock_builder()
            .manage(super::super::DesktopState::default())
            .build(crate::context())
            .unwrap();
        let registry = PeerWakeAdapterRegistry::default_for_app();
        let mailbox = Mailbox::at_default().unwrap();

        for (provider, sid) in [("codex", "codex-thread-42"), ("cursor", "cursor_conv.99")] {
            let sid_owned = sid.to_owned();
            let mb_for_thread = Mailbox::at_default().unwrap();
            let waiter_thread = std::thread::spawn(move || {
                let _ = mb_for_thread.wait(&sid_owned, Duration::from_secs(3));
            });
            let deadline = Instant::now() + Duration::from_secs(2);
            while !mailbox.listening(sid, std::time::SystemTime::now()) && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(15));
            }
            assert!(
                mailbox.listening(sid, std::time::SystemTime::now()),
                "waiter should be active for {sid}"
            );
            let peer = crate::engine::agent_bus::ReconciledPeer {
                record: crate::engine::agent_bus::PeerRecord {
                    peer_id: format!("{provider}:peer-1"),
                    provider: provider.into(),
                    surface: "terminal".into(),
                    provider_session_id: Some(sid.into()),
                    terminal_session_id: None,
                    run_id: None,
                    worktree_path: "/tmp/repo".into(),
                    branch: Some("main".into()),
                    role: None,
                    turn_state: "idle".into(),
                    auto_wake: true,
                    pid: None,
                    proc_identity: None,
                    proc_start_ns: None,
                    transcript_path: None,
                    updated_at_ms: 0,
                    model: None,
                    skills: Vec::new(),
                    status_note: None,
                    capabilities: None,
                    availability: None,
                    current_task_id: None,
                    current_task_summary: None,
                    workspace_paths: Vec::new(),
                    artifact_dir: None,
                },
                liveness: "live".into(),
                liveness_reason: None,
            };
            let ctx = PeerWakeContext {
                app: app.handle(),
                repo: "/tmp/repo",
                msg_id: "msg-1",
                peer: &peer,
                message: None,
            };
            let outcome = registry.dispatch(&ctx).expect("adapter should match");
            assert_eq!(
                outcome,
                PeerWakeOutcome {
                    delivery_outcome: "woken_immediately",
                    channel: "mailbox",
                },
                "provider {provider} with active waiter must wake immediately"
            );
            // Release waiter thread promptly by depositing a dummy envelope.
            let _ = mailbox.deposit(sid, "wake-done", "done", std::time::SystemTime::now());
            let _ = waiter_thread.join();
        }
    }
}
