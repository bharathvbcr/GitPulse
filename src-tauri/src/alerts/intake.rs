// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The producers' side of the worker's queue.
//!
//! Everything that reaches the notification worker goes through [`Intake`]: a
//! PTY reader's bell, the renderer's answer, a hook report from the socket. It
//! is the one place that decides, without ever blocking the caller, whether the
//! worker will see a notice, and it says which of the outcomes happened
//! ([`Offer`]) so the socket can answer honestly instead of acknowledging a
//! report that was thrown away.
//!
//! Three rules live here and nowhere else:
//!
//! * **Queue classes.** The queue holds [`QUEUE`] notices, split by what a
//!   flood of each would cost:
//!   - *bells* (a bare `BEL`, which restates "something happened") may occupy
//!     [`BELL_SLOTS`] between them, one per session and content;
//!   - *answers* (the renderer's "the user typed", one per keystroke, of which
//!     only the latest per session matters) may occupy [`ANSWER_SLOTS`], one
//!     per session;
//!   - *everything else*, which is hook reports and a PTY's own exit, may use
//!     any slot the other two are not holding, and [`RESERVED_SLOTS`] are
//!     theirs alone: no bell or answer flood can take them.
//!
//!   Bells and answers are coalesced here, at the producer, before they cost a
//!   slot, and the worker releases each as it takes it off the queue
//!   ([`LowGate`]). The bounds add up to the queue exactly (checked below).
//! * **Hook reports are ordered** by a stamp (see [`OrderBook`]), and every
//!   `session_ended` from any producer goes through that one place, so the end
//!   of a session leaves one tombstone however it was reported.
//! * **A hook report is about a session that exists, and arrives at a rate a
//!   session can produce.** A report that names a terminal session the
//!   registry does not hold is refused before it touches the order book, the
//!   twin memory or the queue, so an invented key creates nothing and evicts
//!   nothing. The one exception is order: a report older than the end of a
//!   session the book remembers is `stale`, as it has always been, whether or
//!   not the registry still lists the session. Then a per-session token bucket
//!   ([`super::limits`]) refuses what a session cannot have sent.
//! * **A refusal is counted** in `dropped_queue`, `stale` or (the socket, for
//!   the two above) `bridge_rejected`, so offered and accounted-for still
//!   reconcile.

#[cfg(unix)]
use super::limits::Limits;
#[cfg(unix)]
use super::Origin;
use super::{Counters, Host, Notice, QUEUE};
#[cfg(unix)]
use std::collections::HashMap;
use std::collections::HashSet;
#[cfg(unix)]
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};

/// Queue slots bells may occupy between them.
pub(super) const BELL_SLOTS: usize = 32;

/// Queue slots answers may occupy between them.
pub(super) const ANSWER_SLOTS: usize = 16;

/// Queue slots no bell or answer may take, kept for hook reports.
pub(super) const RESERVED_SLOTS: usize = QUEUE - BELL_SLOTS - ANSWER_SLOTS;

const _: () = assert!(RESERVED_SLOTS >= 16, "the hook reserve shrank");

/// What became of a notice offered to the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Queued for the worker.
    Accepted,
    /// Folded into an identical bell or answer already queued for the session.
    Coalesced,
    /// Older than a report already applied for its session; dropped, counted
    /// as `stale`.
    Stale,
    /// No room in the queue; dropped, counted as `dropped_queue`.
    QueueFull,
    /// There is no worker to take it: none was started, or it is gone.
    NotRunning,
    /// A hook report for a session key the live terminal registry does not
    /// hold ([`Host::knows`]); nothing was recorded for it. The socket counts
    /// it as `bridge_rejected`.
    UnknownSession,
    /// A hook report from a session sending faster than [`super::limits`]
    /// allows; nothing was recorded for it. Counted as `bridge_rejected`.
    RateLimited,
}

impl Offer {
    /// Whether the worker has, or will have, what was offered. A coalesced bell
    /// counts: an identical one is already on its way.
    pub fn taken(self) -> bool {
        matches!(self, Offer::Accepted | Offer::Coalesced)
    }
}

/// What a low-class notice is coalesced on. A bell is its session, the
/// convention that carried it and what it said (two that differ in any are
/// different requests, and folding one into the other would lose the newer
/// words); an answer is its session alone, because it says nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Low {
    Bell(String, &'static str, Option<String>),
    Answer(String),
}

fn low(notice: &Notice) -> Option<Low> {
    if notice.is_bare_signal() {
        return Some(Low::Bell(
            notice.key.clone(),
            notice.channel,
            notice.detail.clone(),
        ));
    }
    (notice.origin == super::Origin::Reader && notice.event == Some("prompt_submitted"))
        .then(|| Low::Answer(notice.key.clone()))
}

/// The bells and answers currently in the queue, shared by the producers
/// (which add) and the worker (which removes one as it takes it off the
/// queue).
#[derive(Default)]
pub(super) struct LowGate {
    queued: Mutex<HashSet<Low>>,
}

impl LowGate {
    /// The worker has taken `notice` off the queue. A no-op for anything that
    /// was not a bell or an answer.
    pub(super) fn release(&self, notice: &Notice) {
        if let Some(low) = low(notice) {
            self.queued
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&low);
        }
    }
}

/// The newest order stamp admitted per session key, and where each ended
/// session stopped.
///
/// Every report the bridge offers is state-bearing: each event in
/// [`super::bridge::EVENTS`] is a banner (`permission_prompt`, `idle_prompt`,
/// `agent_needs_input`, `agent_completed`, the two elicitation dialogs,
/// `error`), a state (`permission_request`, `turn_finished`) or a resolution
/// (`prompt_submitted`, `tool_finished`, `session_ended`). Bells carry no
/// stamp and never come through here, nor does the renderer's own `answered`.
///
/// Bounded two ways, each by [`ORDER_BOOK_CAP`]: the live map, whose oldest
/// entry makes room for a new session, and the tombstones.
///
/// **Tombstones.** A session's live entry goes when its `session_ended` is
/// admitted, but the stamp it ended at is kept, in its own map with the same
/// cap (the live map's eviction would have been shared with sessions still
/// running, and a tombstone must not push one of those out). A report for an
/// ended session whose stamp is older than the end is dropped as stale and
/// creates no entry: it was sent before the session ended and arrived after,
/// and applying it would bring the session back. A report newer than the end is
/// a new run under a reused key and clears the tombstone. Forgetting a tombstone
/// costs at most one late report for that session.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct OrderBook {
    pub(crate) newest: HashMap<String, u64>,
    pub(crate) ended: HashMap<String, u64>,
    /// The reports last queued per session, for [`OrderBook::is_twin`]: at most
    /// [`RECENT_PER_SESSION`], oldest first.
    recent: HashMap<String, VecDeque<Reported>>,
    /// The state each session's last *reported* lifecycle change left it in
    /// ([`crate::ledger::lifecycle::state_of`]), so only a change is handed to
    /// the host to record. It is remembered when the report is made, not when
    /// the host has written the row: a report the host then could not record
    /// (registry unreadable, session no longer listed, ledger refused) is not
    /// asked for again while the state stays the same, and the timeline keeps
    /// showing the earlier state over that span, not "unknown". Bounded by
    /// [`ORDER_BOOK_CAP`]; a session pushed out costs one repeated row, never
    /// a missing one.
    lifecycle: HashMap<String, &'static str>,
}

/// A report that was queued, and when its hook stamped it.
#[cfg(unix)]
struct Reported {
    stamp: u64,
    notice: Notice,
}

/// How many queued reports a session's twins are looked for among.
///
/// Claude runs tool calls in parallel, so two calls' reports, each said by two
/// hooks, interleave: A, B, A', B'. Remembering only the last report would fold
/// nothing. Eight covers the parallel tool calls of one turn that are in flight
/// within [`DUPLICATE_WINDOW_NS`]; a twin whose original has been pushed out by
/// more than eight newer reports is not folded, which is harmless (see the
/// window's note). The memory is that bound times [`ORDER_BOOK_CAP`] sessions.
#[cfg(unix)]
pub(crate) const RECENT_PER_SESSION: usize = 8;

/// How far apart two reports of one event may be stamped and still be one
/// event said twice.
///
/// A Claude Code session that enables the plugin *and* carries the hooks
/// GitPulse injects (`workbench::claude_hook`) runs both for one event. Claude
/// starts matching handlers together, so the two processes stamp their entry
/// within the time it takes to start a process: milliseconds, tens under
/// load. A payload says nothing that tells the copies apart from two real
/// events: `PermissionRequest`, `Stop` and `SessionEnd` carry no id of their
/// own (only `PostToolUse` has `tool_use_id`, and
/// <https://code.claude.com/docs/en/hooks> lists none for the others). So the
/// key is the whole [`Notice`] (compared with `==`, so a field added later is
/// in the key without anyone remembering to add it) plus closeness of the
/// hook's own entry stamp. Its fields: `key` (the session), `origin`,
/// `channel` and `is_agent` (constant for hook reports), `label` (which agent),
/// `place` (where), `event` (what), `detail` (what the agent said), `subject`
/// (which tool call) and `subagent` (a subagent's report is not its parent's).
/// Half a second is far above
/// process-start jitter and far below the shortest gap between two real
/// repeats of one event for one call, and a copy that falls outside it is
/// still harmless: a state restands what already stands and a resolution
/// resolves nothing twice.
#[cfg(unix)]
pub(crate) const DUPLICATE_WINDOW_NS: u64 = 500_000_000;

/// Most sessions the order book remembers, live and ended alike. The same bound
/// as the notifier's own tracking, which is what a report is about to be
/// tracked against.
#[cfg(unix)]
pub(crate) const ORDER_BOOK_CAP: usize = super::MAX_TRACKED;

#[cfg(unix)]
fn evict_oldest(map: &mut HashMap<String, u64>) {
    let oldest = map
        .iter()
        .min_by_key(|(_, seen)| **seen)
        .map(|(key, _)| key.clone());
    if let Some(oldest) = oldest {
        map.remove(&oldest);
    }
}

#[cfg(unix)]
impl OrderBook {
    /// Whether a report with `stamp` for `key` is older than what the book
    /// already knows of the session, and so would be refused by
    /// [`OrderBook::admit`]. Changes nothing.
    pub(crate) fn is_stale(&self, key: &str, stamp: u64) -> bool {
        self.ended
            .get(key)
            .is_some_and(|ended_at| stamp < *ended_at)
            || self.newest.get(key).is_some_and(|newest| stamp < *newest)
    }

    /// Whether `notice` is a report already queued for its session, said a
    /// second time by another hook ([`DUPLICATE_WINDOW_NS`]).
    pub(crate) fn is_twin(&self, notice: &Notice, stamp: u64) -> bool {
        self.recent.get(&notice.key).is_some_and(|recent| {
            recent.iter().any(|queued| {
                queued.notice == *notice && queued.stamp.abs_diff(stamp) <= DUPLICATE_WINDOW_NS
            })
        })
    }

    /// Records a report that was queued as a source of twins. Bounded by
    /// [`RECENT_PER_SESSION`] per session and [`ORDER_BOOK_CAP`] sessions.
    pub(crate) fn remember(&mut self, notice: &Notice, stamp: u64) {
        if !self.recent.contains_key(&notice.key) && self.recent.len() >= ORDER_BOOK_CAP {
            let oldest = self
                .recent
                .iter()
                .min_by_key(|(_, queued)| queued.back().map_or(0, |q| q.stamp))
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.recent.remove(&oldest);
            }
        }
        let slot = self.recent.entry(notice.key.clone()).or_default();
        if slot.len() >= RECENT_PER_SESSION {
            slot.pop_front();
        }
        slot.push_back(Reported {
            stamp,
            notice: notice.clone(),
        });
    }

    /// Whether a session in `state` is a change from the last state reported
    /// for it, and if so remembers it. `ended` is remembered like any state:
    /// the PTY exiting and the hook's `SessionEnd` both report one end, and a
    /// new run under a reused key is a change from it.
    pub(crate) fn lifecycle_changed(&mut self, key: &str, state: &'static str) -> bool {
        if self.lifecycle.get(key) == Some(&state) {
            return false;
        }
        if !self.lifecycle.contains_key(key) && self.lifecycle.len() >= ORDER_BOOK_CAP {
            let any = self.lifecycle.keys().next().cloned();
            if let Some(any) = any {
                self.lifecycle.remove(&any);
            }
        }
        self.lifecycle.insert(key.to_owned(), state);
        true
    }

    /// Whether a report with `stamp` for `key` is current, and if so records it.
    pub(crate) fn admit(&mut self, key: &str, stamp: u64, ends_session: bool) -> bool {
        if let Some(&ended_at) = self.ended.get(key) {
            if stamp < ended_at {
                return false;
            }
            self.ended.remove(key);
        }
        if let Some(newest) = self.newest.get_mut(key) {
            if stamp < *newest {
                return false;
            }
            *newest = stamp;
        } else {
            if self.newest.len() >= ORDER_BOOK_CAP {
                evict_oldest(&mut self.newest);
            }
            self.newest.insert(key.to_owned(), stamp);
        }
        if ends_session {
            let ended_at = self.newest.remove(key).unwrap_or(stamp);
            if self.ended.len() >= ORDER_BOOK_CAP {
                evict_oldest(&mut self.ended);
            }
            self.ended.insert(key.to_owned(), ended_at);
        }
        true
    }
}

/// The lifecycle change a report is, if it is one: a session's first report, or
/// one that leaves it in a state other than the last reported. A subagent's
/// report is about the subagent, not the session the person sees, so it moves
/// nothing here (its work is in the transcript rows, under its own id).
#[cfg(unix)]
fn lifecycle_change(
    book: &mut OrderBook,
    notice: &Notice,
) -> Option<crate::ledger::lifecycle::Change> {
    let event = notice.event?;
    if notice.subagent {
        return None;
    }
    let state = crate::ledger::lifecycle::state_of(event)?;
    // `hook-…` names no terminal session: nothing could say which repository
    // it belongs to, and the host would refuse it.
    if notice.key.starts_with("hook-") || !book.lifecycle_changed(&notice.key, state) {
        return None;
    }
    Some(crate::ledger::lifecycle::Change {
        session: notice.key.clone(),
        event,
        state,
        at_ms: crate::ledger::ids::now_millis(),
        agent: notice.label.clone(),
    })
}

/// The sending half of the worker's queue, with the rules above.
pub(super) struct Intake {
    sender: mpsc::SyncSender<Notice>,
    counters: Arc<Counters>,
    low: Arc<LowGate>,
    /// Held across the check, the high-water update and the hand-off to the
    /// queue, so no report with a lower stamp can slip in between a higher one
    /// being admitted and queued.
    #[cfg(unix)]
    order: Mutex<OrderBook>,
    /// Asked whether a hook report's session exists. `None` (a bare intake,
    /// as most tests build) knows every key.
    host: Option<Arc<dyn Host>>,
    #[cfg(unix)]
    limits: Mutex<Limits>,
}

impl Intake {
    /// A queue of [`QUEUE`] slots, its intake and the worker's receiving half.
    pub(super) fn channel(counters: Arc<Counters>) -> (Self, mpsc::Receiver<Notice>) {
        let (sender, receiver) = mpsc::sync_channel(QUEUE);
        let intake = Self {
            sender,
            counters,
            low: Arc::default(),
            #[cfg(unix)]
            order: Mutex::default(),
            host: None,
            #[cfg(unix)]
            limits: Mutex::default(),
        };
        (intake, receiver)
    }

    /// Has hook reports checked against `host`'s [`Host::knows`].
    pub(super) fn guarded_by(mut self, host: Arc<dyn Host>) -> Self {
        self.host = Some(host);
        self
    }

    /// What the worker calls as it takes a bell off the queue.
    pub(super) fn bells(&self) -> Arc<LowGate> {
        self.low.clone()
    }

    /// Offers a notice without ever blocking the caller.
    pub(super) fn offer(&self, notice: Notice) -> Offer {
        // The end of a session, from whoever reports it (the hook, or the PTY
        // exiting), is ordered by the one book, stamped now when it carries no
        // stamp of its own: any report from before it is then stale.
        #[cfg(unix)]
        if notice.event == Some("session_ended") {
            return self.offer_stamped(notice, super::bridge::order_stamp_ns());
        }
        match low(&notice) {
            Some(low) => self.offer_low(low, notice),
            None => self.enqueue(notice),
        }
    }

    fn enqueue(&self, notice: Notice) -> Offer {
        match self.sender.try_send(notice) {
            Ok(()) => Offer::Accepted,
            Err(refused) => {
                self.counters.dropped_queue.fetch_add(1, Ordering::Relaxed);
                match refused {
                    mpsc::TrySendError::Full(_) => Offer::QueueFull,
                    mpsc::TrySendError::Disconnected(_) => Offer::NotRunning,
                }
            }
        }
    }

    fn offer_low(&self, low: Low, notice: Notice) -> Offer {
        let (is_bell, cap) = match low {
            Low::Bell(..) => (true, BELL_SLOTS),
            Low::Answer(_) => (false, ANSWER_SLOTS),
        };
        let mut queued = self
            .low
            .queued
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if queued.contains(&low) {
            // A bell has an outcome of its own (a banner, or a count), so a
            // folded one is counted. An answer, like any resolution, has none
            // unless it is refused, so a folded one is not.
            if is_bell {
                self.counters.coalesced.fetch_add(1, Ordering::Relaxed);
            }
            return Offer::Coalesced;
        }
        let held = queued
            .iter()
            .filter(|other| matches!(other, Low::Bell(..)) == is_bell)
            .count();
        if held >= cap {
            self.counters.dropped_queue.fetch_add(1, Ordering::Relaxed);
            return Offer::QueueFull;
        }
        // Recorded before the send, under the lock the worker's `release` also
        // takes, so a worker that dequeues it at once finds it recorded.
        queued.insert(low.clone());
        let offer = self.enqueue(notice);
        if offer != Offer::Accepted {
            queued.remove(&low);
        }
        offer
    }

    /// Offers a hook report with the stamp that orders it among its session's.
    ///
    /// The bridge reads connections in parallel, so two reports from one
    /// session that arrive back to back can reach here in either order, and a
    /// late `tool_finished` erases the "Finished" a `turn_finished` just set. A
    /// report older than the newest already seen for its session is dropped and
    /// counted as `stale`, never applied late and never waited for.
    #[cfg(unix)]
    pub(super) fn offer_stamped(&self, notice: Notice, stamp: u64) -> Offer {
        self.offer_stamped_at(notice, stamp, std::time::Instant::now())
    }

    /// [`Intake::offer_stamped`] at a stated time, which the rate limit reads.
    #[cfg(unix)]
    pub(super) fn offer_stamped_at(
        &self,
        notice: Notice,
        stamp: u64,
        now: std::time::Instant,
    ) -> Offer {
        if notice.origin == Origin::Hook {
            if let Some(refused) = self.screen(&notice, stamp, now) {
                return refused;
            }
        }
        let mut book = self
            .order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ends = notice.event == Some("session_ended");
        // Order first: a report older than the session's newest is stale
        // whether or not it is also a copy.
        if book.is_stale(&notice.key, stamp) {
            self.counters.stale.fetch_add(1, Ordering::Relaxed);
            return Offer::Stale;
        }
        // One event, said by two hooks: the second is not a second report.
        // Folded before it can restate a standing question or announce again,
        // and answered as taken, because it was. A copy is of something
        // already admitted, so it moves nothing: not the session's high-water
        // mark (a late copy must not turn a real report between the two copies
        // stale), not the twin memory. Counted as the notices it folds into
        // are: a banner has an outcome of its own, so a folded one is; a state
        // or a resolution has none unless it is refused, so a folded one is
        // not (the offered-and-accounted-for total holds).
        if notice.event.is_some() && book.is_twin(&notice, stamp) {
            if notice.role() == super::bridge::Role::Banner {
                self.counters.coalesced.fetch_add(1, Ordering::Relaxed);
            }
            return Offer::Coalesced;
        }
        if !book.admit(&notice.key, stamp, ends) {
            self.counters.stale.fetch_add(1, Ordering::Relaxed);
            return Offer::Stale;
        }
        // Only a report the worker will see is a source of twins: the twin of
        // one the queue refused must try the queue itself, and is not answered
        // as taken for a report that was dropped.
        let remembered = notice.event.is_some().then(|| notice.clone());
        let ended_key = ends.then(|| notice.key.clone());
        let offer = self.enqueue(notice);
        let mut change = None;
        if let (Offer::Accepted, Some(notice)) = (offer, remembered) {
            change = lifecycle_change(&mut book, &notice);
            book.remember(&notice, stamp);
        }
        if let Some(key) = ended_key {
            self.limits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .forget(&key);
        }
        drop(book);
        // After every lock, and only for a report the worker will see: what the
        // host does with a change is its own, and never waited for here.
        if let (Some(change), Some(host)) = (change, &self.host) {
            host.lifecycle(change);
        }
        offer
    }

    /// Spends every token of the bucket that session-less reports share, holds
    /// its refill off until [`Intake::release_outside_bucket`], and says whether
    /// it ended empty. Reads and writes that bucket and nothing else: no queue
    /// slot, order book entry, twin memory or counter, so a test that empties it
    /// cannot disturb another test's reports. Held, it is empty for as long as
    /// the test runs, not for the quarter second the bucket would take to regain
    /// a token.
    #[cfg(all(test, unix))]
    pub(super) fn exhaust_outside_bucket(&self) -> bool {
        let mut limits = self
            .limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        limits.hold_outside_refill(true);
        let now = std::time::Instant::now();
        (0..super::limits::OUTSIDE_BURST as usize + 1)
            .any(|_| !limits.admit("hook-exhaust", true, now))
    }

    /// Lets the outside bucket refill again, from now.
    #[cfg(all(test, unix))]
    pub(super) fn release_outside_bucket(&self) {
        self.limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .hold_outside_refill(false);
    }

    /// The checks a peer's report meets before it can leave a trace: order
    /// (only to keep a late report from a finished session `stale`, as ever),
    /// then whether the session exists, then the rate. Changes nothing when it
    /// refuses for the second or third reason.
    ///
    /// A key `hook-…` names no terminal: it is what the bridge makes of a report
    /// from outside one, and a peer may also choose it. It is not asked of the
    /// registry, and draws on the shared bucket of such reports instead.
    #[cfg(unix)]
    fn screen(&self, notice: &Notice, stamp: u64, now: std::time::Instant) -> Option<Offer> {
        let stale = self
            .order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_stale(&notice.key, stamp);
        if stale {
            self.counters.stale.fetch_add(1, Ordering::Relaxed);
            return Some(Offer::Stale);
        }
        let outside = notice.key.starts_with("hook-");
        if !outside
            && self
                .host
                .as_ref()
                .is_some_and(|host| !host.knows(&notice.key))
        {
            return Some(Offer::UnknownSession);
        }
        let admitted = self
            .limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .admit(&notice.key, outside, now);
        (!admitted).then_some(Offer::RateLimited)
    }
}
