// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Threads a Mavi thread hands work to. The wire types are in
//! [`crate::delegation`]; what Waylode knows about the code comes through
//! [`council`].
//!
//! **Who does what.** One [`Registry`] holds every delegation. A person (the
//! page's commands) or the parent agent ([`execute`]) asks for something; one
//! supervised thread ([`run`]) watches the child and parent threads and decides
//! what is due; each piece of slow work (Git, the code index, starting or
//! stopping an agent) runs on a worker thread of its own, at most one for a
//! delegation at a time ([`Entry::busy`]).
//!
//! **Locks.** The registry's lock is a leaf: nothing here calls a session, Git
//! or the page while holding it. The one place the two meet is the other way
//! round: a session asks, inside its own lock, whether results may still go
//! ([`Session::send_delegation_results`](super::session::Session)).
//!
//! **What is kept.** The registry lives as long as the app. After a restart a
//! delegated thread is an ordinary thread in a worktree of its own.

pub(crate) mod council;
mod text;

#[cfg(all(test, unix))]
mod tests;

use super::session::{Emit, MaviPhase, MaviSummary, MaviTarget, STATUS_EVENT};
use super::{canonical_thread_key, DelegateStart, MaviBackend, MaviState, StartRequest};
use crate::delegation::{
    bounded, check_message, child_mode, permits, person_permits, same_agent, Agent, DelegateAgent,
    DelegateBackend, DelegateOption, DelegateRequest, Delegation, DelegationDelivery,
    DelegationList, DelegationOutcome, DelegationRecordState, DelegationReview, DelegationRole,
    DelegationStatus, DelegationVerdict, ThreadCall, WaitMode, Wanted, MAX_RUNNING, MAX_UNFINISHED,
    MODES,
};
use crate::isolation::policy::{IsolationPolicy, IsolationPosture};
use council::{Council, Ending, GitFacts, Judged, Lane, RunTicket, ScopeAsk, Sibling};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
pub(super) use text::RESULTS_HEADER;
use text::{ReviewSubject, Waiting};

/// Told to the page with a [`Delegation`] whenever one changes.
pub(crate) const EVENT: &str = "mavi-delegation";

/// Places among `MAX_LIVE` that delegated threads leave to the person.
const KEEP_FREE: usize = 2;
/// Messages one delegated thread may have waiting.
const MAX_QUEUED_MESSAGES: usize = 8;
/// Turns results may start in the parent since the person last sent anything.
const MAX_WAKES: u32 = 5;
/// Finished delegations the registry remembers.
const MAX_KEPT: usize = 200;
/// How much result text one answer to a parent agent carries.
const MAX_READ_BYTES: usize = 48_000;
/// How long one whole answer to a parent agent may be as JSON. The mailbox
/// refuses a longer one, and by then its results would count as read.
const MAX_ANSWER_BYTES: usize = 112 * 1024;
/// How much of the task an answer to the parent agent repeats: it wrote it.
const TASK_ECHO_BYTES: usize = 400;
/// How often a waiting call looks whether its asker has gone.
const GONE_POLL: Duration = Duration::from_millis(500);

const NEXT_AFTER_DELEGATE: &str = "It runs on its own. Its result arrives as a new message when it settles; do not poll. End your turn when nothing else is left.";
const NEXT_NEEDS_YOU: &str = "A delegated thread asks something only the person can answer. Tell the person which thread it is, then end your turn; its result arrives as a new message when it settles.";
const NEXT_STILL_RUNNING: &str = "The rest is still running, and nothing is lost by not waiting: each result arrives as a new message when it settles. Do other work or end your turn.";
const CLOSED: &str = "Waylode is closing.";
const BACKGROUND_CUT: &str = "Its background work was still running after 10 minutes and was stopped with it, so this may be incomplete.";
const PARENT_LOWERED: &str = "It was stopped because the mode of the thread that delegated it was lowered, and its agent could not be held to the new mode while it ran. Its worktree and branch stay.";
const AGENT_MESSAGE_DROPPED: &str = "A waiting message from the agent that delegated this was not sent: this thread may now do more than that agent, that agent no longer runs, or delegation by agents was switched off. Send it again if it is still wanted.";
/// How long a running agent has to take a lower mode before it is stopped.
const LOWER_WAIT: Duration = Duration::from_secs(10);
const ACP_REVIEW: &str = "A custom ACP agent cannot review: Waylode cannot keep it from changing files. Choose Claude Code or Codex.";
const NOT_READY: &str = "Waylode is still starting; try again in a moment.";

/// Proof that a delegated start belongs to a delegation this module accepted:
/// judged against its parent's mode, in a worktree of its own. Only this module
/// can make one, so no other caller starts a thread as another thread's child.
pub(crate) struct DelegateConsent(());

#[cfg(test)]
impl DelegateConsent {
    pub(crate) fn for_test() -> Self {
        Self(())
    }
}

/// How long things take. Tests use their own.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Timing {
    /// How often running threads are looked at when no event says to.
    pub tick: Duration,
    /// How long a thread must have been between turns before it counts as
    /// settled, or as free for results: a message the person had waiting goes
    /// first.
    pub grace: Duration,
    /// The same after background work, whose end starts a turn of its own a
    /// moment later.
    pub background_quiet: Duration,
    /// How long background work holds up settling.
    pub background_cap: Duration,
    /// How long a result waits for the other threads of the same parent.
    pub batch_cap: Duration,
    /// Before results that could not be sent are tried again.
    pub retry: Duration,
    /// How long an agent that was told to stop is waited for.
    pub stop_wait: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(1),
            grace: Duration::from_millis(800),
            background_quiet: Duration::from_secs(5),
            background_cap: Duration::from_secs(10 * 60),
            batch_cap: Duration::from_secs(5 * 60),
            retry: Duration::from_secs(5),
            stop_wait: Duration::from_secs(10),
        }
    }
}

/// What the registry works with, fixed when the app (or a test) attaches it.
pub(crate) struct Host {
    pub state: MaviState,
    /// The page.
    pub emit: Emit,
    pub council: Arc<dyn Council>,
    pub timing: Timing,
    /// The program to run instead of the backend's own, and its isolation:
    /// tests only.
    pub program: Option<String>,
    pub policy: Option<IsolationPolicy>,
    /// The test that attached this holds the harness's test lock for its
    /// workers.
    #[cfg(test)]
    pub serial: bool,
}

/// Who asks. A parent agent reaches only its own delegations, and never past
/// what the person gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Asker {
    Person,
    /// The parent's thread key.
    Agent(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StoppedBy {
    Person,
    Agent,
    /// The parent thread ended or was forgotten.
    Parent,
}

/// The work under way on a delegation. While there is any, no other begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Job {
    /// Makes the worktree, starts the agent and sends the first turn; or
    /// starts it again in its worktree for a later message.
    Start,
    /// Sends the waiting messages as one turn.
    Send,
    /// Stops the agent, reads what it did and closes the record.
    Finish,
}

/// What one [`Registry::held_note`] told a parent's agent of, by delegation.
pub(super) struct Told {
    held: Vec<String>,
    withdrawn: Vec<String>,
}

/// The end a thread had reached before it was sent more.
struct Before {
    status: DelegationStatus,
    result: Option<String>,
    truncated: bool,
    /// Where its result stands once it is put back.
    delivery: DelegationDelivery,
}

struct Entry {
    d: Delegation,
    /// What the page was last told.
    told: Option<Delegation>,
    /// The mode asked for. None inherits the parent's, whatever it is when the
    /// child starts.
    asked_mode: Option<String>,
    /// The person started it on the delegation form, so it is judged as theirs
    /// ([`person_permits`]).
    by_person: bool,
    review: Option<ReviewSubject>,
    task_id: Option<String>,
    /// The symbols its task names, where no file is known ([`Judged`]).
    symbols: Vec<String>,
    /// Messages for the next turn.
    queue: Vec<Waiting>,
    /// An undelivered result that a message of the person's took the place of.
    /// It goes to the parent with the next one.
    earlier: Option<String>,
    /// A result that a message took the place of while it was on its way to the
    /// parent, whose agent may still refuse it.
    on_its_way: Option<String>,
    /// How it had finished, kept while what would start it again has yet to
    /// begin its turn, so that a restart given up costs nothing.
    before: Option<Before>,
    /// The parent's agent has been told that its result is held.
    told_held: bool,
    /// A message of the parent's agent was withdrawn and it has not been told.
    untold_withdrawal: bool,
    /// The last turn sent from here in this session. An earlier turn's end is
    /// not this one's.
    sent_turn: Option<u32>,
    busy: Option<Job>,
    /// Since when the child has been between turns.
    idle_since: Option<Instant>,
    /// Since when it has also had no background work.
    quiet_since: Option<Instant>,
    had_background: bool,
    /// What its end is to say besides its status.
    notes: Vec<&'static str>,
    stopped_by: Option<StoppedBy>,
    /// Finished and everything about it is written down.
    settled: bool,
    settled_at: Option<Instant>,
    /// The parent has read the result, or it was sent and arrived.
    read: bool,
    ticket: Option<RunTicket>,
    claimed: bool,
    forgotten: bool,
}

impl Entry {
    fn active(&self) -> bool {
        !self.settled
    }

    /// Whether an agent may be running for it.
    fn holds_place(&self) -> bool {
        self.busy.is_some()
            || matches!(
                self.d.status,
                DelegationStatus::Starting | DelegationStatus::Working | DelegationStatus::NeedsYou
            )
    }

    fn lane(&self) -> Option<Lane> {
        Some(Lane {
            id: self.d.id.clone(),
            worktree: self.d.worktree.clone()?,
            branch: self.d.branch.clone().unwrap_or_default(),
            files: self
                .d
                .scope
                .as_ref()
                .map(|scope| scope.files.clone())
                .unwrap_or_default(),
            symbols: self.symbols.clone(),
        })
    }

    /// What it holds outside this registry, to be let go of by [`Held::let_go`].
    fn held(&mut self) -> Held {
        Held {
            ticket: self.ticket.take(),
            lane: self.lane().filter(|_| std::mem::take(&mut self.claimed)),
            ending: match self.d.status {
                DelegationStatus::Stopped => Ending::Stopped,
                DelegationStatus::Completed => Ending::Completed,
                _ => Ending::Failed,
            },
        }
    }

    /// Writes down that the parent has what this returned.
    fn acknowledge(&mut self) {
        if !self.settled {
            return;
        }
        self.read = true;
        if matches!(
            self.d.delivery,
            DelegationDelivery::Pending | DelegationDelivery::Held
        ) {
            self.d.delivery = DelegationDelivery::Acknowledged;
        }
    }

    /// Puts an undelivered earlier result in front of the one it has now.
    fn join_earlier(&mut self) {
        if let Some(earlier) = self.earlier.take() {
            let (both, cut) = text::with_earlier(&earlier, self.d.result.as_deref());
            self.d.result = Some(both);
            self.d.result_truncated |= cut;
        }
    }

    /// The parent's agent did not take the result it was sent.
    fn not_taken(&mut self) {
        if self.d.delivery == DelegationDelivery::Delivered {
            self.d.delivery = match self.read {
                true => DelegationDelivery::Acknowledged,
                false => DelegationDelivery::Held,
            };
        }
        // It was sent more meanwhile. The parent gets this with the next result.
        let Some(sent) = self.on_its_way.take() else {
            return;
        };
        self.earlier = Some(match self.earlier.take() {
            Some(later) => text::with_earlier(&sent, Some(&later)).0,
            None => sent,
        });
        if self.settled {
            // The next one is there already.
            self.join_earlier();
            if self.d.delivery == DelegationDelivery::Acknowledged {
                self.read = false;
                self.d.delivery = DelegationDelivery::Pending;
            }
        }
    }

    fn close(&mut self, delivery: DelegationDelivery) {
        self.join_earlier();
        self.busy = None;
        self.settled = true;
        self.settled_at = Some(Instant::now());
        self.read = false;
        self.d
            .finished_at_ms
            .get_or_insert(super::session::now_ms());
        self.d.delivery = delivery;
    }
}

/// The file claims and the open run of a delegation that ended.
pub(super) struct Held {
    lane: Option<Lane>,
    ticket: Option<RunTicket>,
    ending: Ending,
}

impl Held {
    /// Slow: not under the registry's lock. Returns why its run could not be closed.
    fn let_go(self, council: &dyn Council) -> Option<String> {
        if let Some(lane) = self.lane {
            council.release(&lane);
        }
        council.record_finish(self.ticket?, self.ending).err()
    }
}

/// What is known about a thread that delegates.
#[derive(Default)]
struct Parent {
    /// Turns results started since the person last sent anything.
    wakes: u32,
    /// The person ended its last turn and has not sent anything since.
    interrupted: bool,
    /// How often the person ended its turn. A call that waits compares it: the
    /// flag may be set already when it begins, or cleared again before it looks.
    interrupts: u64,
    /// Messages of the person's on their way to it.
    sending: u32,
    idle_since: Option<Instant>,
    /// Its turns when `idle_since` was set.
    idle_turns: u32,
    delivering: bool,
    /// Its running threads are being held to the mode the person chose for it.
    lowering: bool,
    retry_at: Option<Instant>,
}

#[derive(Default)]
struct Inner {
    entries: Vec<Entry>,
    parents: HashMap<String, Parent>,
    /// Sessions whose thread was ended by the person: nothing is delegated for
    /// them, however late the call that asks for it arrives.
    ended: HashSet<String>,
    running: bool,
    closed: bool,
}

impl Inner {
    fn find(&mut self, id: &str) -> Option<&mut Entry> {
        self.entries.iter_mut().find(|e| e.d.id == id)
    }

    fn unfinished(&self, parent: &str) -> usize {
        self.entries
            .iter()
            .filter(|e| e.d.parent_key == parent && e.active())
            .count()
    }

    /// `id`, if `asker` may touch it.
    fn owned(&mut self, asker: &Asker, id: &str) -> Result<&mut Entry, String> {
        self.entries
            .iter_mut()
            .find(|e| {
                e.d.id == id
                    && !e.forgotten
                    && match asker {
                        Asker::Person => true,
                        Asker::Agent(key) => e.d.parent_key == *key,
                    }
            })
            .ok_or_else(|| format!("There is no delegation {id} of this thread."))
    }

    /// Drops what nobody needs any more.
    fn prune(&mut self) {
        self.entries.retain(|e| !e.forgotten || e.busy.is_some());
        let mut extra = self.entries.len().saturating_sub(MAX_KEPT);
        self.entries.retain(|e| {
            let droppable = extra > 0
                && e.settled
                && e.busy.is_none()
                && !matches!(
                    e.d.delivery,
                    DelegationDelivery::Pending | DelegationDelivery::Held
                );
            extra -= usize::from(droppable);
            !droppable
        });
    }
}

/// Every delegation this app started.
#[derive(Default)]
pub(crate) struct Registry {
    host: OnceLock<Arc<Host>>,
    inner: Mutex<Inner>,
    /// Something in `inner` changed: for calls that wait.
    changed: Condvar,
    /// Held while changes are told, so they are told in order.
    telling: Mutex<()>,
    /// Held while threads are lowered with their parent, so that a second change
    /// finds them where the first one left them.
    lowering: Mutex<()>,
    /// Asks the watching thread to look now.
    due: Mutex<bool>,
    wake: Condvar,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Registry {
    fn host(&self) -> Result<Arc<Host>, String> {
        self.host.get().cloned().ok_or_else(|| NOT_READY.to_owned())
    }

    /// Changes the registry, then tells the page and the calls that wait.
    fn edit<T>(&self, change: impl FnOnce(&mut Inner) -> T) -> T {
        let out = change(&mut lock(&self.inner));
        self.tell();
        out
    }

    /// Tells the page every delegation that differs from what it was last told.
    fn tell(&self) {
        {
            let _in_order = lock(&self.telling);
            let news: Vec<Delegation> = lock(&self.inner)
                .entries
                .iter_mut()
                .filter(|e| !e.forgotten && e.told.as_ref() != Some(&e.d))
                .map(|e| {
                    e.told = Some(e.d.clone());
                    e.d.clone()
                })
                .collect();
            if let Some(host) = self.host.get() {
                for d in news {
                    (host.emit)(EVENT, serde_json::to_value(d).unwrap_or(Value::Null));
                }
            }
        }
        self.changed.notify_all();
    }

    /// Has the watching thread look now.
    pub(super) fn poke(&self) {
        *lock(&self.due) = true;
        self.wake.notify_all();
    }

    /// Refuses everything from here on: the app is closing. What was waiting to
    /// start never does. The agents themselves are stopped by `stop_all`, which
    /// then lets go of what this returns: that is slow, and this is not.
    pub(super) fn close(&self) -> Vec<Held> {
        let held = self.edit(|inner| {
            inner.closed = true;
            let mut held = Vec::new();
            for e in inner.entries.iter_mut().filter(|e| e.active()) {
                e.d.status = DelegationStatus::Stopped;
                e.stopped_by.get_or_insert(StoppedBy::Parent);
                // One with a worker is cleaned up by that.
                if e.busy.is_none() {
                    held.push(e.held());
                    e.close(DelegationDelivery::None);
                }
            }
            held
        });
        self.poke();
        held
    }

    /// Lets go of `held`, and waits no longer than `limit` for it: another
    /// process may hold the board or the claims. What is left then is not lost.
    /// A claim ends with this process, and the board's sweep closes the run.
    pub(super) fn let_go(&self, held: Vec<Held>, limit: Duration) {
        let Ok(host) = self.host() else { return };
        if held.is_empty() {
            return;
        }
        // Closed by the worker's end, however it ends.
        let (working, ended) = std::sync::mpsc::channel::<()>();
        let started = crate::supervisor::spawn_one_of_many(
            "mavi delegate release",
            "mavi delegate work",
            move || {
                let _working = working;
                for held in held {
                    if let Some(why) = held.let_go(host.council.as_ref()) {
                        log::warn!(target: "mavi", "the end of a delegated thread was not recorded: {why}");
                    }
                }
            },
        );
        if let Err(why) = started {
            log::warn!(target: "mavi", "claims of delegated threads were not released: {why}");
        } else if ended.recv_timeout(limit) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
            log::warn!(target: "mavi", "claims of delegated threads were still being released when Waylode closed");
        }
    }

    /// A thread the page starts. When it is one that was delegated, it stays so:
    /// opening it again does not free it of what a delegated thread may not do.
    pub(super) fn reopened(&self, mut request: StartRequest) -> StartRequest {
        if let Some(key) = request.thread_key.as_deref().map(canonical_thread_key) {
            request.parent_key = lock(&self.inner)
                .entries
                .iter()
                .find(|e| e.d.child_key == key)
                .map(|e| e.d.parent_key.clone());
        }
        request
    }

    /// Holds results back while the person's own message is on its way.
    pub(super) fn person_sends(self: &Arc<Self>, thread_key: Option<&str>) -> PersonSends {
        let key = thread_key.map(canonical_thread_key);
        if let Some(key) = &key {
            lock(&self.inner)
                .parents
                .entry(key.clone())
                .or_default()
                .sending += 1;
        }
        PersonSends {
            registry: Arc::clone(self),
            key,
            accepted: false,
        }
    }

    /// What the parent's agent is told with the person's next turn: results it
    /// was told would arrive by themselves and that are held, delegation being
    /// off, and messages of its own that were withdrawn.
    pub(super) fn held_note(&self, thread_key: Option<&str>) -> Option<(String, Told)> {
        let off = !crate::tool_config::agents_may_delegate();
        let key = canonical_thread_key(thread_key?);
        let mut told = Told {
            held: Vec::new(),
            withdrawn: Vec::new(),
        };
        let (mut held, mut withdrawn) = (Vec::new(), Vec::new());
        for e in &lock(&self.inner).entries {
            if e.d.parent_key != key || e.forgotten {
                continue;
            }
            let name = || format!("\"{}\" ({})", e.d.title.replace(['\n', '"'], " "), e.d.id);
            // What the person delegated, the agent was told nothing about.
            if off
                && !e.by_person
                && !e.told_held
                && e.settled
                && matches!(
                    e.d.delivery,
                    DelegationDelivery::Pending | DelegationDelivery::Held
                )
            {
                held.push(name());
                told.held.push(e.d.id.clone());
            }
            if e.untold_withdrawal {
                withdrawn.push(name());
                told.withdrawn.push(e.d.id.clone());
            }
        }
        let mut said = Vec::new();
        if !held.is_empty() {
            said.push(format!(
                "Delegation by agents is switched off, so the result of {} is held and will not \
                 arrive unless the person sends it. Do not wait for it.",
                held.join(", ")
            ));
        }
        if !withdrawn.is_empty() {
            said.push(format!(
                "An earlier message of yours to delegated thread {} was not sent and will not be.",
                withdrawn.join(", ")
            ));
        }
        (!said.is_empty()).then(|| {
            let note = format!("[From Waylode, not from the person: {}]", said.join(" "));
            (note, told)
        })
    }

    pub(super) fn told(&self, told: &Told) {
        self.edit(|inner| {
            for id in &told.held {
                if let Some(e) = inner.find(id) {
                    e.told_held = true;
                }
            }
            for id in &told.withdrawn {
                if let Some(e) = inner.find(id) {
                    e.untold_withdrawal = false;
                }
            }
        });
    }

    pub(super) fn person_interrupted(&self, thread_key: Option<&str>) {
        if let Some(key) = thread_key.map(canonical_thread_key) {
            self.edit(|inner| {
                let parent = inner.parents.entry(key).or_default();
                parent.interrupted = true;
                parent.interrupts += 1;
            });
            self.poke();
        }
    }
}

/// See [`Registry::person_sends`].
pub(super) struct PersonSends {
    registry: Arc<Registry>,
    key: Option<String>,
    accepted: bool,
}

impl PersonSends {
    /// The message went: the person is at this thread again.
    pub(super) fn accepted(mut self) {
        self.accepted = true;
    }
}

impl Drop for PersonSends {
    fn drop(&mut self) {
        let Some(key) = &self.key else { return };
        {
            let mut inner = lock(&self.registry.inner);
            let parent = inner.parents.entry(key.clone()).or_default();
            parent.sending = parent.sending.saturating_sub(1);
            if self.accepted {
                parent.wakes = 0;
                parent.interrupted = false;
                parent.idle_since = None;
            }
        }
        self.registry.poke();
    }
}

/// `page`, and a look at the delegations each time a thread changed.
pub(super) fn watching(state: &MaviState, page: Emit) -> Emit {
    let registry = Arc::clone(&state.delegates);
    Arc::new(move |name, payload| {
        page(name, payload);
        if name == STATUS_EVENT {
            registry.poke();
        }
    })
}

/// Gives the delegations the app they run in. Only the first call counts, so
/// whoever needs them first may make it.
pub(crate) fn attach(app: &tauri::AppHandle, state: &MaviState) {
    use tauri::{Emitter, Manager};
    if state.delegates.host.get().is_some() {
        return;
    }
    let board = app
        .try_state::<crate::workbench::WorkbenchState>()
        .map(|state| state.inner().clone());
    let page = app.clone();
    let told = app.clone();
    attach_with(
        state,
        Host {
            state: state.clone(),
            emit: Arc::new(move |name, payload| {
                let _ = page.emit(name, payload);
            }),
            council: Arc::new(council::DevCouncil::new(
                board,
                Box::new(move |response| crate::workbench::announce(&told, response)),
            )),
            timing: Timing::default(),
            program: None,
            policy: None,
            #[cfg(test)]
            serial: false,
        },
    );
}

pub(crate) fn attach_with(state: &MaviState, host: Host) {
    let _ = state.delegates.host.set(Arc::new(host));
}

// ---------------------------------------------------------------------------
// The parent agent's calls
// ---------------------------------------------------------------------------

/// What the app's mailbox answers a parent agent's calls with.
pub(crate) fn mailbox_sink(
    app: &tauri::AppHandle,
) -> crate::desktop::instance::MaviOrchestrateSink {
    use tauri::Manager;
    let state = app.state::<MaviState>().inner().clone();
    Arc::new(move |repo, call, gone| execute_in(&state, repo, call, gone))
}

/// [`execute_unless_gone`] for a caller that named the repository it means. The
/// thread decides where delegated work starts, so a caller that means another
/// repository is told, instead of getting work done in the wrong one.
fn execute_in(
    state: &MaviState,
    repo: &str,
    call: ThreadCall,
    gone: &dyn Fn() -> bool,
) -> Result<Value, String> {
    let parent = live_parent(state, &canonical_thread_key(call.caller_thread()?))?;
    if let MaviTarget::Local { root } = &parent.target {
        if !crate::terminal::orchestrate::same_repo_family(repo, root) {
            return Err(format!(
                "This thread works in {root}, not in {repo}. Pass that as repo_path; delegated threads start there."
            ));
        }
    }
    execute_unless_gone(state, call, gone)
}

/// Answers one call of a parent agent's `waylode-mcp`. The delegations must have
/// been given their app ([`attach`]).
// Its only callers are unix-only tests.
#[cfg(all(test, unix))]
pub(crate) fn execute(state: &MaviState, call: ThreadCall) -> Result<Value, String> {
    execute_unless_gone(state, call, &|| false)
}

/// [`execute`], giving up a wait whose asker has gone. What it would have
/// returned then still counts as unread.
pub(crate) fn execute_unless_gone(
    state: &MaviState,
    call: ThreadCall,
    gone: &dyn Fn() -> bool,
) -> Result<Value, String> {
    call.validate()?;
    // Asked of the MCP server too, but what arrives here came over the app's
    // socket, which anything running as the person can write to.
    if let Some(refusal) = crate::tool_config::mcp_tool_refusal(call.tool_name()) {
        return Err(refusal);
    }
    let registry = &state.delegates;
    let host = registry.host()?;
    // The key is only a name. It counts because a thread of that name runs here
    // now, started by this app.
    let key = canonical_thread_key(call.caller_thread()?);
    live_parent(state, &key)?;
    let asker = Asker::Agent(key.clone());
    match call {
        ThreadCall::Delegate { request, .. } => {
            let d = delegate(&host, &asker, request.for_parent(key))
                .map_err(CommandError::into_message)?;
            Ok(json!({"delegation": agent_view(&d), "next": NEXT_AFTER_DELEGATE}))
        }
        ThreadCall::Status { delegation_id, .. } => {
            let ids = match delegation_id {
                Some(id) => {
                    registry.edit(|inner| inner.owned(&asker, &id).map(drop))?;
                    vec![id]
                }
                None => lock(&registry.inner)
                    .entries
                    .iter()
                    .filter(|e| e.d.parent_key == key && !e.forgotten)
                    .map(|e| e.d.id.clone())
                    .rev()
                    .collect(),
            };
            Ok(registry.edit(|inner| read(inner, &ids)))
        }
        ThreadCall::Wait {
            delegation_ids,
            mode,
            timeout_ms,
            ..
        } => wait(
            registry,
            &asker,
            &delegation_ids,
            mode,
            Duration::from_millis(timeout_ms),
            gone,
        ),
        ThreadCall::Message {
            delegation_id,
            message: said,
            interrupt,
            ..
        } => {
            let (d, unread) = message(&host, &asker, &delegation_id, &said, interrupt)?;
            let mut answer = json!({"delegation": agent_view(&d), "next": NEXT_AFTER_DELEGATE});
            if let Some(result) = unread {
                // It goes on, so its last result is no longer waiting to be
                // sent: this is where the parent gets it.
                answer["previous_result"] = json!(result);
                answer["note"] = json!(text::RESULTS_NOTE);
            }
            Ok(answer)
        }
        ThreadCall::Stop { delegation_id, .. } => {
            let d = stop(&host, &asker, &delegation_id)?;
            Ok(json!({"delegation": agent_view(&d)}))
        }
    }
}

/// A delegation as its parent agent is shown it: the task cut short, and
/// without the thread's key, which is what the child's own agent acts as.
fn agent_view(d: &Delegation) -> Value {
    let mut shown = d.clone();
    shown.task = bounded(&d.task, TASK_ECHO_BYTES).0;
    let mut view = serde_json::to_value(shown).unwrap_or(Value::Null);
    if let Some(fields) = view.as_object_mut() {
        fields.remove("child_key");
    }
    view
}

/// What the parent agent reads of `ids`. A result that is returned is
/// acknowledged in the same step, so it is not sent as well; one there was no
/// room for is named and stays unread. A delegation there was no room for at
/// all is counted.
fn read(inner: &mut Inner, ids: &[String]) -> Value {
    let encoded = |view: &Value| view.to_string().len() + 1;
    let mut result_room = MAX_READ_BYTES;
    let mut room = MAX_ANSWER_BYTES;
    let mut shown = Vec::new();
    let mut left_out = Vec::new();
    let mut not_listed = 0;
    for id in ids {
        let Some(e) = inner.find(id) else { continue };
        let size = e.d.result.as_ref().map_or(0, String::len);
        let mut view = agent_view(&e.d);
        // "acknowledged" is the longest word it can become below.
        view["delivery"] = json!(DelegationDelivery::Acknowledged);
        if size <= result_room && encoded(&view) <= room {
            result_room -= size;
            e.acknowledge();
        } else {
            view["result"] = Value::Null;
            if encoded(&view) > room {
                not_listed += 1;
                continue;
            }
            if size > 0 {
                left_out.push(id.clone());
            }
        }
        view["delivery"] = json!(e.d.delivery);
        room -= encoded(&view);
        shown.push(view);
    }
    json!({
        "delegations": shown,
        "results_not_shown": left_out,
        "not_listed": not_listed,
        "note": text::RESULTS_NOTE,
    })
}

fn wait(
    registry: &Registry,
    asker: &Asker,
    ids: &[String],
    mode: WaitMode,
    limit: Duration,
    gone: &dyn Fn() -> bool,
) -> Result<Value, String> {
    let deadline = Instant::now() + limit;
    let interrupts = |inner: &Inner| match asker {
        Asker::Agent(key) => inner.parents.get(key).map_or(0, |p| p.interrupts),
        Asker::Person => 0,
    };
    let before = interrupts(&lock(&registry.inner));
    loop {
        // Asked outside the lock: it reads a socket.
        if gone() {
            return Err("The asker has gone.".into());
        }
        let mut inner = lock(&registry.inner);
        // The turn that asked is over, so nobody would read the answer.
        if interrupts(&inner) != before {
            return Err("The person interrupted this thread.".into());
        }
        let mut settled = 0;
        let mut needs_you = false;
        for id in ids {
            let e = inner.owned(asker, id)?;
            settled += usize::from(e.settled);
            needs_you |= e.d.status == DelegationStatus::NeedsYou;
        }
        let done = match mode {
            WaitMode::Any => settled > 0,
            WaitMode::All => settled == ids.len(),
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if done || needs_you || left.is_zero() || inner.closed {
            let mut answer = read(&mut inner, ids);
            drop(inner);
            registry.tell();
            answer["timed_out"] = json!(!done && !needs_you);
            if needs_you {
                answer["next"] = json!(NEXT_NEEDS_YOU);
            } else if settled < ids.len() {
                answer["next"] = json!(NEXT_STILL_RUNNING);
            }
            return Ok(answer);
        }
        let _ = registry
            .changed
            .wait_timeout(inner, left.min(GONE_POLL))
            .unwrap_or_else(PoisonError::into_inner);
    }
}

// ---------------------------------------------------------------------------
// What a person or a parent agent asks for
// ---------------------------------------------------------------------------

/// The live thread `key`, if it may have delegated threads.
fn live_parent(state: &MaviState, key: &str) -> Result<MaviSummary, String> {
    let parent = state
        .summary_for_thread(key)
        .filter(|s| s.phase != MaviPhase::Ended)
        .ok_or("That Manvi thread's agent is not running. Start or resume the thread first.")?;
    if parent.backend == MaviBackend::Manvi {
        return Err("A Manvi thread cannot delegate.".into());
    }
    if !matches!(parent.target, MaviTarget::Local { .. }) {
        return Err("A thread on another machine cannot delegate: its delegated threads would run here, without its files.".into());
    }
    Ok(parent)
}

/// What a session is now, as far as what it may do goes. An agent delegation
/// does not know is taken for a custom one nobody set up, which may do nothing.
fn agent_of(summary: &MaviSummary) -> Agent<'_> {
    Agent {
        backend: DelegateBackend::try_from(summary.backend).unwrap_or(DelegateBackend::Acp),
        launcher_id: summary.launcher_id.as_deref(),
        mode: &summary.mode,
    }
}

/// The isolation level an agent delegated to now starts under.
fn posture_now(host: &Host) -> Result<IsolationPosture, String> {
    match &host.policy {
        Some(policy) => Ok(policy.posture),
        None => Ok(crate::isolation::effective::effective_isolation_policy()?.posture),
    }
}

/// Refuses a child that starts, or runs, under a weaker isolation level than the
/// thread in session `parent` started with.
fn within_posture(host: &Host, parent: &str, child: IsolationPosture) -> Result<(), String> {
    let parent = host
        .state
        .get(parent)
        .ok()
        .and_then(|session| session.posture())
        .ok_or("The isolation level this thread started under is not known.")?;
    crate::terminal::orchestrate::enforce_child_spawn_posture(parent, child).map_err(|why| {
        format!("{why}. This thread started under a stricter level than is set now; once the person reopens it, it can delegate.")
    })
}

/// Refuses the thread in session `child` if it did start under a weaker
/// isolation level than its parent's, or under one that is not known.
fn started_within_posture(host: &Host, parent: &str, child: &str) -> Result<(), String> {
    let under = host
        .state
        .get(child)
        .ok()
        .and_then(|session| session.posture())
        .ok_or("The isolation level it started under is not known.")?;
    within_posture(host, parent, under)
}

/// Whether the parent's agent may have the running thread `child` work for it
/// ([`permits`]), at the isolation level that one started under.
fn within_parent(host: &Host, parent: &MaviSummary, child: &MaviSummary) -> bool {
    permits(agent_of(parent), agent_of(child))
        && host
            .state
            .get(&child.id)
            .ok()
            .and_then(|session| session.posture())
            .is_some_and(|posture| within_posture(host, &parent.id, posture).is_ok())
}

/// The mode a thread starts in under `parent` as it is now ([`child_mode`]), at
/// the isolation level it would start under.
fn judge_mode(host: &Host, parent: &MaviSummary, wanted: Wanted) -> Result<String, String> {
    within_posture(host, &parent.id, posture_now(host)?)?;
    child_mode(agent_of(parent), wanted)
}

/// What the person may delegate from thread `parent_key`: for each agent the
/// modes the delegation form offers, as [`delegate`] would judge them.
fn options(host: &Host, parent_key: &str, review: bool) -> Result<Vec<DelegateOption>, String> {
    let parent = live_parent(&host.state, &canonical_thread_key(parent_key))?;
    Ok(agents()
        .into_iter()
        .map(|agent| {
            let judge = |asked: Option<&str>| {
                judge_mode(
                    host,
                    &parent,
                    Wanted {
                        backend: agent.backend,
                        launcher_id: agent.launcher_id.as_deref(),
                        asked: if review { Some("inspect") } else { asked },
                        had: None,
                        review,
                        by_person: true,
                    },
                )
            };
            let inherited = if review && agent.backend == DelegateBackend::Acp {
                Err(ACP_REVIEW.to_owned())
            } else {
                judge(None)
            };
            let modes = if review {
                inherited.iter().cloned().collect()
            } else {
                MODES
                    .into_iter()
                    .filter(|mode| judge(Some(mode)).is_ok())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            };
            let reason = match &inherited {
                Err(why) if modes.is_empty() => Some(why.clone()),
                _ => None,
            };
            DelegateOption {
                backend: agent.backend,
                launcher_id: agent.launcher_id,
                modes,
                inherited: inherited.ok(),
                reason,
            }
        })
        .collect())
}

/// Accepts a delegation and queues it. Everything the asker should hear as a
/// refusal is judged here, before anything exists.
fn delegate(
    host: &Arc<Host>,
    asker: &Asker,
    request: DelegateRequest,
) -> Result<Delegation, CommandError> {
    let registry = &host.state.delegates;
    let request = request.checked()?;
    let role = match request.review_of {
        Some(_) => DelegationRole::Review,
        None => request.effective_role(),
    };
    let key = canonical_thread_key(&request.parent_key);
    let parent = live_parent(&host.state, &key)?;
    let child_of_ours = |inner: &Inner| inner.entries.iter().any(|e| e.d.child_key == key);
    if parent.parent_key.is_some() || child_of_ours(&lock(&registry.inner)) {
        return Err("A delegated thread cannot delegate further.".into());
    }
    if request.review_of.is_some() && request.backend == DelegateBackend::Acp {
        return Err(ACP_REVIEW.into());
    }
    // A reviewer reads; whatever was asked for, it is given no more.
    let asked_mode = match request.review_of {
        Some(_) => Some("inspect".to_owned()),
        None => request.mode.clone(),
    };
    let by_person = matches!(asker, Asker::Person);
    let mode = judge_mode(
        host,
        &parent,
        Wanted {
            backend: request.backend,
            launcher_id: request.launcher_id.as_deref(),
            asked: asked_mode.as_deref(),
            had: None,
            review: request.review_of.is_some(),
            by_person,
        },
    )?;
    has_room(&lock(&registry.inner), &key)?;
    if host.program.is_none() {
        match agents()
            .into_iter()
            .find(|a| a.backend == request.backend && a.launcher_id == request.launcher_id)
        {
            Some(agent) if agent.available => {}
            Some(agent) => {
                return Err(agent
                    .reason
                    .unwrap_or_else(|| "That agent is not available.".into())
                    .into())
            }
            None => return Err(no_such_launcher(agents()).into()),
        }
    }
    let MaviTarget::Local { root } = &parent.target else {
        unreachable!("live_parent answers local threads only");
    };
    crate::repository_trust::require(Path::new(root))?;
    let review = match &request.review_of {
        Some(target) => Some(review_subject(registry, &key, target)?),
        None => None,
    };
    let base = match &review {
        Some(of) => of.commit.clone(),
        None => crate::engine::handoff::try_head_oid(Path::new(root)).ok_or(
            "This repository has no commit yet, so a delegated thread would have nothing to start from.",
        )?,
    };
    let title = request.title.clone().unwrap_or_default();
    let branch = branch_name(&title)?;
    let edits = mode != "inspect";
    // In a statement of its own: the lock would be held while the scope is judged.
    let siblings = siblings_of(&lock(&registry.inner), &key);
    let Judged { scope, symbols } = host.council.scope(&ScopeAsk {
        repo_root: root.clone(),
        branch: branch.clone(),
        title: title.clone(),
        task: request.task.clone(),
        files: request.files.clone().unwrap_or_default(),
        edits,
        reviews: review.is_some(),
        force: request.force,
        session: parent.conversation_id.clone(),
        siblings,
    })?;
    let mut d = Delegation {
        id: format!("dlg-{}", hex(8)?),
        parent_key: key.clone(),
        child_key: thread_key()?,
        session_id: None,
        title,
        role,
        backend: request.backend,
        launcher_id: request.launcher_id,
        model: request.model,
        mode,
        status: DelegationStatus::Queued,
        task: request.task,
        repo_root: root.clone(),
        worktree: None,
        branch: Some(branch),
        base_oid: Some(base),
        conversation_id: None,
        result: None,
        result_truncated: false,
        error: None,
        delivery: DelegationDelivery::None,
        created_at_ms: super::session::now_ms(),
        started_at_ms: None,
        finished_at_ms: None,
        turns: 0,
        review_of: request.review_of,
        review: None,
        scope: Some(scope),
        outcome: None,
        record: None,
    };
    watch(host)?;
    registry.edit(|inner| {
        // Judged again in the step that adds it: the parent may have been
        // ended, or its places taken, while the above was read.
        if inner.closed {
            return Err(CLOSED.to_owned());
        }
        if inner.ended.contains(&parent.id) {
            return Err("That Manvi thread was ended.".to_owned());
        }
        has_room(inner, &key)?;
        inner.prune();
        // Another may have been added since the scope was judged.
        if let (Some(scope), None) = (d.scope.as_mut(), &review) {
            council::compare(scope, &symbols, edits, &siblings_of(inner, &key));
        }
        inner.entries.push(Entry {
            d: d.clone(),
            told: None,
            asked_mode,
            by_person,
            review,
            task_id: request.task_id,
            symbols,
            queue: Vec::new(),
            earlier: None,
            on_its_way: None,
            before: None,
            told_held: false,
            untold_withdrawal: false,
            sent_turn: None,
            busy: None,
            idle_since: None,
            quiet_since: None,
            had_background: false,
            notes: Vec::new(),
            stopped_by: None,
            settled: false,
            settled_at: None,
            read: false,
            ticket: None,
            claimed: false,
            forgotten: false,
        });
        Ok(())
    })?;
    registry.poke();
    Ok(d)
}

/// The unfinished delegations of `parent` that a new one may meet. A reviewer meets
/// nobody.
fn siblings_of(inner: &Inner, parent: &str) -> Vec<Sibling> {
    inner
        .entries
        .iter()
        .filter(|e| e.d.parent_key == parent && e.active() && e.review.is_none())
        .map(|e| Sibling {
            id: e.d.id.clone(),
            title: e.d.title.clone(),
            files: e
                .d
                .scope
                .as_ref()
                .map(|scope| scope.files.clone())
                .unwrap_or_default(),
            symbols: e.symbols.clone(),
            edits: e.d.mode != "inspect",
        })
        .collect()
}

fn has_room(inner: &Inner, parent: &str) -> Result<(), String> {
    if inner.unfinished(parent) >= MAX_UNFINISHED {
        return Err(format!(
            "This thread already has {MAX_UNFINISHED} unfinished delegated threads. Wait for one, or stop one."
        ));
    }
    Ok(())
}

/// What a reviewer of `target` looks at. Only finished, committed work can be
/// reviewed: a verdict names a commit.
fn review_subject(
    registry: &Registry,
    parent: &str,
    target: &str,
) -> Result<ReviewSubject, String> {
    let (d, settled) = {
        let mut inner = lock(&registry.inner);
        let e = inner.owned(&Asker::Agent(parent.to_owned()), target)?;
        (e.d.clone(), e.settled)
    };
    if !settled {
        return Err(format!(
            "\"{}\" is not finished, so there is nothing to review yet.",
            d.title
        ));
    }
    let (Some(worktree), Some(base)) = (&d.worktree, &d.base_oid) else {
        return Err(format!(
            "\"{}\" never started, so it has no work to review.",
            d.title
        ));
    };
    // Read now: someone may have worked there since it finished.
    let facts = council::git_facts(Path::new(worktree), base)
        .map_err(|why| format!("The work of \"{}\" could not be read: {why}", d.title))?;
    if facts.uncommitted > 0 {
        return Err(format!(
            "\"{}\" has {} uncommitted files in its worktree. A review covers a commit: have it commit them first.",
            d.title, facts.uncommitted
        ));
    }
    if facts.commits == 0 {
        return Err(format!(
            "\"{}\" made no commits, so there is nothing to review.",
            d.title
        ));
    }
    Ok(ReviewSubject {
        delegation_id: d.id,
        commit: facts.head,
        base: base.clone(),
        task: d.task,
    })
}

/// Sends a delegated thread more to do: into its next turn while it works, or
/// by opening it again after it finished. A parent agent is also given the
/// result this takes the place of, when it has not had it.
fn message(
    host: &Arc<Host>,
    asker: &Asker,
    id: &str,
    text: &str,
    interrupt: bool,
) -> Result<(Delegation, Option<String>), String> {
    check_message(text)?;
    let registry = &host.state.delegates;
    let d = {
        let mut inner = lock(&registry.inner);
        inner.owned(asker, id)?.d.clone()
    };
    let (child_key, parent_key, session) = (
        d.child_key.clone(),
        d.parent_key.clone(),
        d.session_id.clone(),
    );
    let parent = live_parent(&host.state, &parent_key);
    // Its mode now, not as last seen: the person may just have changed it.
    let child = host.state.summary_for_thread(&child_key);
    let last_mode = child.as_ref().map(|s| s.mode.clone());
    // A parent's agent may message only what it could start itself: its own
    // agent (any, in bypass), running or to be started again, and while it runs
    // only in no more than the parent may. One started again is held to that by
    // [`start_child`].
    let child = child.filter(|s| s.phase != MaviPhase::Ended);
    if let (Asker::Agent(_), Ok(parent)) = (asker, &parent) {
        let theirs = Agent {
            backend: d.backend,
            launcher_id: d.launcher_id.as_deref(),
            mode: &d.mode,
        };
        if !same_agent(agent_of(parent), theirs) && parent.mode != "bypass" {
            return Err("That thread runs another agent than this one, so only the person can send it messages.".into());
        }
        if let Some(child) = &child {
            if !within_parent(host, parent, child) {
                return Err(format!(
                    "That thread may do more ({}) than this one may now ({}). While that is so, only the person can send it messages.",
                    child.mode, parent.mode
                ));
            }
        }
    }
    let from_agent = matches!(asker, Asker::Agent(_));
    // It would throw the question away and put this in the place of its answer.
    if from_agent
        && interrupt
        && child
            .as_ref()
            .is_some_and(|s| s.phase == MaviPhase::Approval)
    {
        return Err("That thread is waiting for the person, and only they can answer it, so its turn cannot be interrupted. Send the message without interrupt, and tell the person.".into());
    }
    // Read before the registry is locked. Only starting it again needs it.
    let posture = parent
        .as_ref()
        .ok()
        .map(|parent| posture_now(host).and_then(|now| within_posture(host, &parent.id, now)));
    let said = Waiting {
        text: text.trim().to_owned(),
        from_agent,
    };
    let answer = registry.edit(|inner| {
        if inner.closed {
            return Err(CLOSED.to_owned());
        }
        let parent_ended = parent
            .as_ref()
            .is_ok_and(|parent| inner.ended.contains(&parent.id));
        let room = has_room(inner, &parent_key);
        let e = inner.owned(asker, id)?;
        let resumable = can_continue(&e.d);
        if !e.settled {
            if e.d.status == DelegationStatus::Stopped {
                return Err("That thread is still being stopped; try again in a moment.".into());
            }
            if e.busy == Some(Job::Finish) {
                resumable?;
            }
            if e.queue.len() >= MAX_QUEUED_MESSAGES {
                return Err(format!(
                    "{MAX_QUEUED_MESSAGES} messages are already waiting for that thread."
                ));
            }
            e.queue.push(said);
            let unread = e.earlier.take_if(|_| from_agent);
            return Ok((e.d.clone(), unread));
        }
        // Its threads were stopped with it, and nothing would stop this one.
        if parent_ended && (from_agent || child.is_none()) {
            return Err("That Manvi thread was ended.".into());
        }
        if let Some(open) = &child {
            // The person opened it again. It takes the message there.
            e.d.session_id = Some(open.id.clone());
            e.d.status = DelegationStatus::Working;
            e.sent_turn = Some(open.turns);
        } else {
            resumable?;
            let parent = parent.as_ref().map_err(Clone::clone)?;
            if let Some(posture) = &posture {
                posture.clone()?;
            }
            child_mode(
                agent_of(parent),
                Wanted {
                    backend: e.d.backend,
                    launcher_id: e.d.launcher_id.as_deref(),
                    asked: e.asked_mode.as_deref(),
                    had: Some(last_mode.as_deref().unwrap_or(&e.d.mode)),
                    review: e.review.is_some(),
                    by_person: e.by_person,
                },
            )?;
            room?;
            e.before = Some(Before {
                status: e.d.status,
                result: e.d.result.clone(),
                truncated: e.d.result_truncated,
                // An agent is given an unread result with the answer to this.
                delivery: match e.d.delivery {
                    DelegationDelivery::Pending | DelegationDelivery::Held if from_agent => {
                        DelegationDelivery::Acknowledged
                    }
                    delivery => delivery,
                },
            });
            e.d.session_id = None;
            e.d.status = DelegationStatus::Queued;
            e.sent_turn = None;
        }
        e.queue = vec![said];
        e.settled = false;
        e.settled_at = None;
        e.stopped_by = None;
        e.idle_since = None;
        e.quiet_since = None;
        e.had_background = false;
        e.notes.clear();
        e.told_held = false;
        let mut unread = e.d.result.take();
        match e.d.delivery {
            DelegationDelivery::Pending | DelegationDelivery::Held => {}
            // The parent's agent may not have taken it yet.
            DelegationDelivery::Delivered if !e.read => e.on_its_way = unread.take(),
            _ => unread = None,
        }
        e.d.result_truncated = false;
        e.d.error = None;
        e.d.finished_at_ms = None;
        e.d.delivery = DelegationDelivery::None;
        if from_agent {
            return Ok((e.d.clone(), unread));
        }
        // The parent has not had it, and the person's message does not give it.
        e.earlier = unread;
        Ok((e.d.clone(), None))
    })?;
    if interrupt {
        if let Some(session) = session {
            // Between turns there is nothing to end, and the message goes next.
            if let Err(why) = host.state.interrupt(&session) {
                log::debug!(target: "mavi", "no turn to interrupt: {}", why.message());
            }
        }
    }
    registry.poke();
    Ok(answer)
}

/// Whether a finished thread can take another message, or why not.
fn can_continue(d: &Delegation) -> Result<(), String> {
    if d.backend == DelegateBackend::Acp {
        return Err("Waylode cannot continue a custom ACP agent's conversation once it finished. Delegate again instead.".into());
    }
    if d.conversation_id.is_none() {
        return Err(
            "That thread ended before it had a conversation to continue. Delegate again instead."
                .into(),
        );
    }
    match &d.worktree {
        Some(path) if Path::new(path).join(".git").exists() => Ok(()),
        _ => Err("That thread's worktree is gone. Delegate again instead.".into()),
    }
}

/// Stops a delegated thread, wherever it is. Its worktree and what is in it stay.
fn stop(host: &Arc<Host>, asker: &Asker, id: &str) -> Result<Delegation, String> {
    let by = match asker {
        Asker::Person => StoppedBy::Person,
        Asker::Agent(_) => StoppedBy::Agent,
    };
    host.state.delegates.edit(|inner| {
        let e = inner.owned(asker, id)?;
        if e.settled && by == StoppedBy::Agent {
            e.acknowledge();
        }
        Ok::<_, String>(())
    })?;
    stop_where(host, by, None, |e| e.d.id == id);
    let mut inner = lock(&host.state.delegates.inner);
    Ok(inner.owned(asker, id)?.d.clone())
}

/// Stops the unfinished delegations `which` picks, and returns how many. `why`
/// is said with their end.
fn stop_where(
    host: &Arc<Host>,
    by: StoppedBy,
    why: Option<&'static str>,
    which: impl Fn(&Entry) -> bool,
) -> usize {
    let registry = &host.state.delegates;
    let mut sessions = Vec::new();
    let mut finish = Vec::new();
    let stopped = registry.edit(|inner| {
        let mut stopped = 0;
        for e in inner.entries.iter_mut().filter(|e| e.active() && which(e)) {
            if e.d.status == DelegationStatus::Stopped {
                continue;
            }
            stopped += 1;
            e.d.status = DelegationStatus::Stopped;
            e.stopped_by = Some(by);
            e.notes.extend(why);
            e.queue.clear();
            e.d.finished_at_ms = Some(super::session::now_ms());
            sessions.extend(e.d.session_id.clone());
            // Work under way sees the status at its next step and cleans up
            // after itself.
            if e.busy.is_none() {
                e.busy = Some(Job::Finish);
                finish.push(e.d.id.clone());
            }
        }
        stopped
    });
    for session in sessions {
        host.state.stop_session(&session);
    }
    for id in finish {
        spawn(host, &id, Job::Finish);
    }
    stopped
}

/// The person ends the agent of session `id`. A parent takes its delegated
/// threads with it; a delegated thread is stopped as one.
///
/// A delegation that had finished and whose thread the person then opened again
/// is not stopped with the parent: opening it made it their own thread, and they
/// end it as one. It counts as the parent's again once it is sent a message
/// through the delegation.
pub(super) fn person_stops(state: &MaviState, id: &str, thread_key: Option<&str>) {
    let Some(key) = thread_key.map(canonical_thread_key) else {
        return;
    };
    let Ok(host) = state.delegates.host() else {
        return;
    };
    // An older session of a thread that runs in a newer one ends nothing.
    let elsewhere = state
        .summary_for_thread(&key)
        .is_some_and(|s| s.phase != MaviPhase::Ended && s.id != id);
    if elsewhere {
        return;
    }
    lock(&state.delegates.inner).ended.insert(id.to_owned());
    stop_where(&host, StoppedBy::Person, None, |e| {
        e.d.child_key == key && e.d.session_id.as_deref() == Some(id)
    });
    stop_where(&host, StoppedBy::Parent, None, |e| e.d.parent_key == key);
}

/// The person chose a mode for session `parent`: by a change its agent confirmed,
/// if need be late, or by resuming the thread in it. If that is a lower one, the
/// thread's running threads that may do more come down with it; one the person
/// had let do more than its parent already stays as they left it. A Claude Code
/// agent changes its mode while it runs. The others cannot, so they are stopped
/// and say why. What has not started yet is judged when it does ([`start_child`]).
///
/// A mode the agent goes into by itself, as it does to plan, changes nothing
/// here: it comes out of it again, and its threads would not.
pub(super) fn parent_mode_changed(state: &MaviState, parent: &str) {
    let (Ok(host), Ok(session)) = (state.delegates.host(), state.get(parent)) else {
        return;
    };
    let Some(key) = &session.ties.thread_key else {
        return;
    };
    // Whoever else is at this has lowered them all when it lets go.
    let _one_change = lock(&state.delegates.lowering);
    let Some((before, now)) = session.take_lowering() else {
        return;
    };
    let summary = session.summary();
    let before = Agent {
        mode: &before,
        ..agent_of(&summary)
    };
    let now = Agent {
        mode: &now,
        ..agent_of(&summary)
    };
    let children: Vec<(String, String)> = lock(&state.delegates.inner)
        .entries
        .iter()
        .filter(|e| e.active() && e.d.parent_key == *key)
        // Another agent that the person started is theirs ([`person_permits`]).
        .filter(|e| {
            let started = Agent {
                backend: e.d.backend,
                launcher_id: e.d.launcher_id.as_deref(),
                mode: &e.d.mode,
            };
            !e.by_person || same_agent(now, started)
        })
        .filter_map(|e| Some((e.d.id.clone(), e.d.session_id.clone()?)))
        .collect();
    for (id, session) in children {
        let above = state.summary(&session).is_ok_and(|child| {
            let child_now = agent_of(&child);
            child.phase != MaviPhase::Ended
                && !permits(now, child_now)
                && permits(before, child_now)
        });
        if above && !hold_to(state, &session, now) {
            stop_where(&host, StoppedBy::Person, Some(PARENT_LOWERED), |e| {
                e.d.id == id
            });
        }
    }
}

/// Brings the running agent of `session` within `parent`, and says whether it
/// may do no more than that now.
fn hold_to(state: &MaviState, session: &str, parent: Agent) -> bool {
    let Ok(child) = state.get(session) else {
        return true;
    };
    let found = child.summary();
    let lower = child_mode(
        parent,
        Wanted {
            backend: agent_of(&found).backend,
            launcher_id: found.launcher_id.as_deref(),
            asked: None,
            had: Some(&found.mode),
            review: false,
            by_person: false,
        },
    );
    // Only Claude Code takes a lower mode in the middle of a turn. Codex takes one
    // from its next turn on and an ACP agent's modes are its own, so neither is
    // held by a switch: the caller stops them.
    if let (MaviBackend::Claude, Ok(mode)) = (found.backend, lower) {
        if let Ok(wire) =
            crate::workbench::terminal_command::claude_control_permission_mode(&mode, false)
        {
            if let Err(why) = child.set_mode_with_timeout(mode.clone(), wire, LOWER_WAIT) {
                log::info!(target: "mavi", "a delegated thread did not take {mode}: {why}");
            }
        }
    }
    let found = child.summary();
    found.phase == MaviPhase::Ended || permits(parent, agent_of(&found))
}

/// The page forgot thread `key`: its delegated threads stop and leave the list.
fn forget(host: &Arc<Host>, key: &str) -> usize {
    let key = canonical_thread_key(key);
    let stopped = stop_where(host, StoppedBy::Parent, None, |e| e.d.parent_key == key);
    host.state.delegates.edit(|inner| {
        for e in inner.entries.iter_mut().filter(|e| e.d.parent_key == key) {
            e.forgotten = true;
        }
        inner.parents.remove(&key);
        inner.prune();
    });
    stopped
}

/// The person sends one result now, whatever held it back.
fn deliver(host: &Arc<Host>, id: &str) -> Result<Delegation, String> {
    let registry = &host.state.delegates;
    let d = {
        let mut inner = lock(&registry.inner);
        let e = inner.owned(&Asker::Person, id)?;
        if !e.settled {
            return Err("That thread has not finished, so there is no result to send.".into());
        }
        e.d.clone()
    };
    match d.delivery {
        DelegationDelivery::Pending | DelegationDelivery::Held => {}
        DelegationDelivery::Delivered | DelegationDelivery::Acknowledged => {
            return Err("The agent already has this result.".into())
        }
        DelegationDelivery::None => return Err("There is no result to send.".into()),
    }
    let parent = live_parent(&host.state, &d.parent_key)?;
    let ids = [d.id.clone()];
    send_results(host, &parent.id, &ids, std::slice::from_ref(&d), |_| true)?;
    let mut inner = lock(&registry.inner);
    Ok(inner.owned(&Asker::Person, id)?.d.clone())
}

/// Sends `finished` to session `parent` as one turn. The deliveries are taken
/// in the step that begins the turn, so a result the parent read a moment
/// earlier is not sent, and one that is being sent is not read twice. If the
/// agent does not take the turn, they are held for the person: the attempt is in
/// the thread already, and each further one would add another.
fn send_results(
    host: &Arc<Host>,
    parent: &str,
    ids: &[String],
    finished: &[Delegation],
    allowed: impl Fn(&Parent) -> bool,
) -> Result<(), String> {
    let registry = &host.state.delegates;
    let begun = std::cell::Cell::new(false);
    let proceed = || {
        let mut inner = lock(&registry.inner);
        if inner.closed {
            return false;
        }
        let parent_key = &finished[0].parent_key;
        if !allowed(inner.parents.entry(parent_key.clone()).or_default()) {
            return false;
        }
        let ready = ids.iter().all(|id| {
            inner.find(id).is_some_and(|e| {
                e.settled
                    && !e.forgotten
                    && matches!(
                        e.d.delivery,
                        DelegationDelivery::Pending | DelegationDelivery::Held
                    )
            })
        });
        if !ready {
            return false;
        }
        for id in ids {
            if let Some(e) = inner.find(id) {
                e.d.delivery = DelegationDelivery::Delivered;
                e.on_its_way = None;
            }
        }
        begun.set(true);
        true
    };
    let sent = host
        .state
        .send_delegation_results(parent, &text::results(finished), &proceed)
        .map_err(|e| e.into_message());
    if sent.is_err() && begun.get() {
        let mut inner = lock(&registry.inner);
        for id in ids {
            if let Some(e) = inner.find(id) {
                e.not_taken();
            }
        }
    }
    registry.tell();
    sent.map(drop)
}

/// The agents a thread can delegate to on this computer.
fn agents() -> Vec<DelegateAgent> {
    let installed = |program: &str| match super::resolve(program) {
        Ok(_) => (true, None),
        Err(why) => (false, Some(why)),
    };
    let own = [
        (DelegateBackend::Claude, "claude", "Claude Code"),
        (DelegateBackend::Codex, "codex", "Codex"),
    ]
    .into_iter()
    .map(|(backend, program, label)| {
        let (available, reason) = installed(program);
        DelegateAgent {
            backend,
            launcher_id: None,
            label: label.to_owned(),
            available,
            reason,
            can_resume: true,
        }
    });
    let custom = crate::tool_config::custom_launchers()
        .into_iter()
        .filter(|profile| profile.mode == crate::tool_config::CustomLauncherMode::Acp)
        .map(|profile| {
            let (available, reason) = installed(&profile.binary);
            DelegateAgent {
                backend: DelegateBackend::Acp,
                launcher_id: Some(profile.id),
                label: profile.label,
                available,
                reason,
                can_resume: false,
            }
        });
    own.chain(custom).collect()
}

/// Names the custom agents there are: a parent agent has no other way to learn
/// their ids.
fn no_such_launcher(agents: Vec<DelegateAgent>) -> String {
    let ids: Vec<String> = agents.into_iter().filter_map(|a| a.launcher_id).collect();
    if ids.is_empty() {
        "There is no custom ACP agent with that id, and none is set up.".into()
    } else {
        format!(
            "There is no custom ACP agent with that id. There is: {}.",
            ids.join(", ")
        )
    }
}

fn list(state: &MaviState) -> DelegationList {
    // In a statement of its own: the lock would be held while the agents are
    // looked up on disk.
    let delegations = lock(&state.delegates.inner)
        .entries
        .iter()
        .filter(|e| !e.forgotten)
        .map(|e| e.d.clone())
        .collect();
    DelegationList {
        delegations,
        agents: agents(),
        max_running: MAX_RUNNING,
        max_unfinished: MAX_UNFINISHED,
    }
}

fn hex(bytes: usize) -> Result<String, String> {
    let mut raw = vec![0u8; bytes];
    getrandom::fill(&mut raw).map_err(|e| format!("No random numbers: {e}"))?;
    Ok(raw.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// A thread key as the page makes them: a random UUID.
fn thread_key() -> Result<String, String> {
    let raw = hex(16)?;
    Ok(format!(
        "{}-{}-4{}-8{}-{}",
        &raw[..8],
        &raw[8..12],
        &raw[13..16],
        &raw[17..20],
        &raw[20..]
    ))
}

fn branch_name(title: &str) -> Result<String, String> {
    let slug = crate::tasks::file_tasks::slugify(title);
    let slug: String = slug.chars().take(40).collect();
    Ok(format!("mavi/{}-{}", slug.trim_end_matches('-'), hex(3)?))
}

// ---------------------------------------------------------------------------
// The watching thread
// ---------------------------------------------------------------------------

/// Starts the thread that looks after the delegations, once there is one.
fn watch(host: &Arc<Host>) -> Result<(), String> {
    let registry = &host.state.delegates;
    let mut inner = lock(&registry.inner);
    if inner.running || inner.closed {
        return Ok(());
    }
    let host = Arc::clone(host);
    crate::supervisor::spawn_service("mavi delegates", move || run(&host))
        .map_err(|e| format!("Delegated threads cannot be looked after: {e}"))?;
    inner.running = true;
    Ok(())
}

fn run(host: &Arc<Host>) {
    let registry = &host.state.delegates;
    loop {
        *lock(&registry.due) = false;
        if lock(&registry.inner).closed {
            return;
        }
        let pause = look(host);
        let due = lock(&registry.due);
        if !*due {
            let _ = registry
                .wake
                .wait_timeout_while(due, pause, |due| !*due)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// One thread as it was found: its summary, and whether its agent is in a turn
/// of its own.
type Seen = (MaviSummary, bool);

/// The threads that matter, as one look found them. `None` is one that is no
/// longer remembered. One that is not here was not looked at.
struct Glance {
    /// By session.
    children: HashMap<String, Option<Seen>>,
    /// By thread.
    parents: HashMap<String, Option<Seen>>,
    /// The parents for which the person chose a mode, and their sessions.
    chosen: Vec<(String, String)>,
}

/// Looks at every thread that matters once, and starts what is due. Returns how
/// long nothing more is expected, unless an event says otherwise.
fn look(host: &Arc<Host>) -> Duration {
    act_on(host, glance(host))
}

fn glance(host: &Arc<Host>) -> Glance {
    let registry = &host.state.delegates;
    let (children, parents, delegating) = {
        let inner = lock(&registry.inner);
        let children: Vec<String> = inner
            .entries
            .iter()
            .filter(|e| e.active())
            .filter_map(|e| e.d.session_id.clone())
            .collect();
        let parents: HashSet<String> = inner
            .entries
            .iter()
            .filter(|e| e.settled && e.d.delivery == DelegationDelivery::Pending)
            .map(|e| e.d.parent_key.clone())
            .collect();
        // Every parent, and whether a thread of it is at work.
        let mut delegating: HashMap<String, bool> = HashMap::new();
        for e in &inner.entries {
            *delegating.entry(e.d.parent_key.clone()).or_default() |= e.active();
        }
        (children, parents, delegating)
    };
    let chosen: Vec<(String, String)> = delegating
        .into_iter()
        .filter_map(|(key, at_work)| {
            let (summary, session) = host.state.session_for_thread(&key)?;
            if !session.mode_chosen() {
                return None;
            }
            if !at_work {
                // Nothing to lower. Kept, it would be held against a thread the
                // person opens again later in a wider mode.
                session.take_lowering();
                return None;
            }
            Some((key, summary.id))
        })
        .collect();
    let seen = |summary: MaviSummary| -> Seen {
        let own_turn = host.state.in_own_turn(&summary.id);
        (summary, own_turn)
    };
    let children = children
        .into_iter()
        .map(|id| {
            let found = host.state.summary(&id).ok().map(seen);
            (id, found)
        })
        .collect();
    let parents = parents
        .into_iter()
        .map(|key| {
            let found = host.state.summary_for_thread(&key).map(seen);
            (key, found)
        })
        .collect();
    Glance {
        children,
        parents,
        chosen,
    }
}

fn act_on(host: &Arc<Host>, glance: Glance) -> Duration {
    let registry = &host.state.delegates;
    let Glance {
        children,
        parents,
        mut chosen,
    } = glance;
    let free = host.state.available_slots();
    // Read before the registry is locked.
    let may_wake = crate::tool_config::agents_may_delegate();
    let (jobs, wakes, pause) = registry.edit(|inner| {
        chosen.retain(|(key, _)| {
            let parent = inner.parents.entry(key.clone()).or_default();
            !std::mem::replace(&mut parent.lowering, true)
        });
        let mut soon = false;
        let mut jobs = Vec::new();
        for e in inner.entries.iter_mut().filter(|e| e.active()) {
            let Some(session) = e.d.session_id.clone() else {
                continue;
            };
            let Some(seen) = children.get(&session) else {
                // It came to this session after the look, as one the person
                // opened again does when it is sent a message. It has not ended.
                soon = true;
                continue;
            };
            if let Some(job) = follow(e, seen.as_ref(), &host.timing, &mut soon) {
                e.busy = Some(job);
                jobs.push((e.d.id.clone(), job));
            }
        }
        jobs.extend(admit(inner, free));
        let wakes = due_results(inner, &parents, may_wake, &host.timing, &mut soon);
        let pause =
            if soon {
                (host.timing.grace / 4)
                    .max(Duration::from_millis(5))
                    .min(host.timing.tick)
            } else if inner.entries.iter().any(|e| {
                e.active() || (e.d.delivery == DelegationDelivery::Pending && !e.forgotten)
            }) {
                host.timing.tick
            } else {
                Duration::from_secs(60)
            };
        (jobs, wakes, pause)
    });
    for (id, job) in jobs {
        spawn(host, &id, job);
    }
    for wake in wakes {
        spawn_wake(host, wake);
    }
    for (key, session) in chosen {
        spawn_lowering(host, key, session);
    }
    pause
}

/// Holds the running threads of `key` to the mode the person chose for it, on a
/// worker: an agent may take its time to change.
fn spawn_lowering(host: &Arc<Host>, key: String, session: String) {
    /// Lets the next change be seen however this ends, a panic included.
    struct Lowering {
        host: Arc<Host>,
        key: String,
        ran: bool,
    }
    impl Drop for Lowering {
        fn drop(&mut self) {
            let registry = &self.host.state.delegates;
            if let Some(parent) = lock(&registry.inner).parents.get_mut(&self.key) {
                parent.lowering = false;
            }
            // Without a thread to run on, the next look tries again. Asking for
            // one now would try without a pause.
            if self.ran {
                registry.poke();
            }
        }
    }
    let mut lowering = Lowering {
        host: Arc::clone(host),
        key,
        ran: false,
    };
    let started = crate::supervisor::spawn_one_of_many(
        "mavi delegate modes",
        "mavi delegate work",
        move || {
            lowering.ran = true;
            parent_mode_changed(&lowering.host.state, &session);
        },
    );
    if let Err(e) = started {
        log::warn!(target: "mavi", "delegated threads could not be held to a lower mode: {e}");
    }
}

/// Follows a child through what its session says, and answers with what is due.
fn follow(e: &mut Entry, seen: Option<&Seen>, timing: &Timing, soon: &mut bool) -> Option<Job> {
    if e.d.status == DelegationStatus::Stopped {
        return None;
    }
    let Some((summary, own_turn)) = seen else {
        // Its session is no longer remembered, so its agent has ended.
        return e.busy.is_none().then_some(Job::Finish);
    };
    if e.d.turns != summary.turns {
        // A whole turn went by between two looks.
        e.idle_since = None;
        e.quiet_since = None;
    }
    e.d.turns = summary.turns;
    e.d.mode.clone_from(&summary.mode);
    if summary.conversation_id.is_some() {
        e.d.conversation_id.clone_from(&summary.conversation_id);
    }
    // The first turn has not been sent, or a worker is reading the end of the
    // last one.
    let sent_turn = e.sent_turn.filter(|_| e.busy != Some(Job::Finish))?;
    e.d.status = match summary.phase {
        MaviPhase::Approval => DelegationStatus::NeedsYou,
        _ => DelegationStatus::Working,
    };
    if e.busy.is_some() {
        return None;
    }
    match summary.phase {
        MaviPhase::Ended => return Some(Job::Finish),
        MaviPhase::Working | MaviPhase::Approval | MaviPhase::Disconnected => {
            e.idle_since = None;
            e.quiet_since = None;
            e.had_background = false;
            return None;
        }
        MaviPhase::Ready | MaviPhase::Idle => {}
    }
    if summary.turns < sent_turn {
        return None;
    }
    if *own_turn {
        // A turn like any other: what is timed below begins when it ends.
        e.idle_since = None;
        e.quiet_since = None;
        e.had_background = true;
        return None;
    }
    let now = Instant::now();
    let idle = now - *e.idle_since.get_or_insert(now);
    if summary.background_tasks > 0 {
        e.quiet_since = None;
        e.had_background = true;
        if !e.queue.is_empty() && idle >= timing.grace {
            return Some(Job::Send);
        }
        if idle >= timing.background_cap {
            e.notes.push(BACKGROUND_CUT);
            return Some(Job::Finish);
        }
        *soon |= !e.queue.is_empty();
        return None;
    }
    // A waiting message waits for this too: sent in the moment before the agent
    // starts a turn of its own, it would be taken for answered by that one.
    let quiet = now - *e.quiet_since.get_or_insert(now);
    let needed = match e.had_background {
        true => timing.background_quiet,
        false => timing.grace,
    };
    if quiet >= needed {
        return Some(match e.queue.is_empty() {
            true => Job::Finish,
            false => Job::Send,
        });
    }
    *soon = true;
    None
}

/// Starts what is waiting, oldest first, where there is a place for it: at most
/// [`MAX_RUNNING`] of one parent, and never the last places of the app.
fn admit(inner: &mut Inner, free: usize) -> Vec<(String, Job)> {
    // Starts under way that hold no place yet.
    let mut coming = inner
        .entries
        .iter()
        .filter(|e| e.busy == Some(Job::Start) && e.d.session_id.is_none())
        .count();
    let mut running: HashMap<String, usize> = HashMap::new();
    for e in inner
        .entries
        .iter()
        .filter(|e| e.active() && e.holds_place())
    {
        *running.entry(e.d.parent_key.clone()).or_default() += 1;
    }
    let mut jobs = Vec::new();
    for e in &mut inner.entries {
        if e.d.status != DelegationStatus::Queued || e.busy.is_some() {
            continue;
        }
        let running = running.entry(e.d.parent_key.clone()).or_default();
        if *running >= MAX_RUNNING || free <= KEEP_FREE + coming {
            continue;
        }
        *running += 1;
        coming += 1;
        e.busy = Some(Job::Start);
        e.d.status = DelegationStatus::Starting;
        jobs.push((e.d.id.clone(), Job::Start));
    }
    jobs
}

/// Results on their way to a parent.
struct Wake {
    parent_key: String,
    session: String,
    ids: Vec<String>,
    finished: Vec<Delegation>,
}

/// Which results go to which parent now. The rest wait, or are held for the
/// person.
fn due_results(
    inner: &mut Inner,
    parents: &HashMap<String, Option<Seen>>,
    // Whether a result may start a turn in the parent by itself.
    may_wake: bool,
    timing: &Timing,
    soon: &mut bool,
) -> Vec<Wake> {
    let now = Instant::now();
    let mut wakes = Vec::new();
    for (key, parent) in &mut inner.parents {
        if !parents.contains_key(key) {
            // Not looked at: nothing is known about it since.
            parent.idle_since = None;
        }
    }
    for (key, seen) in parents {
        let parent = inner.parents.entry(key.clone()).or_default();
        if parent.delivering {
            continue;
        }
        let waiting = |e: &Entry| {
            e.d.parent_key == *key
                && e.settled
                && !e.forgotten
                && e.d.delivery == DelegationDelivery::Pending
        };
        let live = seen
            .as_ref()
            .filter(|(summary, _)| summary.phase != MaviPhase::Ended);
        let (Some((summary, own_turn)), false, true) = (
            live,
            parent.interrupted,
            may_wake && parent.wakes < MAX_WAKES,
        ) else {
            // Nobody to tell, the person ended its turn, the threads have kept
            // each other busy long enough without the person, or delegation by
            // agents is off.
            for e in inner.entries.iter_mut().filter(|e| waiting(e)) {
                e.d.delivery = DelegationDelivery::Held;
            }
            continue;
        };
        if !matches!(summary.phase, MaviPhase::Idle | MaviPhase::Ready) || *own_turn {
            parent.idle_since = None;
            continue;
        }
        if parent.idle_turns != summary.turns {
            parent.idle_turns = summary.turns;
            parent.idle_since = None;
        }
        let idle = now - *parent.idle_since.get_or_insert(now);
        if idle < timing.grace {
            *soon = true;
            continue;
        }
        if parent.sending > 0 || parent.retry_at.is_some_and(|at| at > now) {
            continue;
        }
        let ready: Vec<&Entry> = inner.entries.iter().filter(|e| waiting(e)).collect();
        let oldest = ready.iter().filter_map(|e| e.settled_at).min();
        let others_run = inner.entries.iter().any(|e| {
            e.d.parent_key == *key && e.active() && e.d.status != DelegationStatus::NeedsYou
        });
        if others_run && oldest.is_some_and(|at| now - at < timing.batch_cap) {
            continue;
        }
        if ready.is_empty() {
            continue;
        }
        wakes.push(Wake {
            parent_key: key.clone(),
            session: summary.id.clone(),
            ids: ready.iter().map(|e| e.d.id.clone()).collect(),
            finished: ready.iter().map(|e| e.d.clone()).collect(),
        });
        inner
            .parents
            .get_mut(key)
            .expect("looked up above")
            .delivering = true;
    }
    wakes
}

fn spawn_wake(host: &Arc<Host>, wake: Wake) {
    /// Lets results go again however the attempt ends, a panic included.
    struct Delivering {
        host: Arc<Host>,
        key: String,
        sent: bool,
    }
    impl Drop for Delivering {
        fn drop(&mut self) {
            let registry = &self.host.state.delegates;
            {
                let mut inner = lock(&registry.inner);
                let parent = inner.parents.entry(self.key.clone()).or_default();
                parent.delivering = false;
                parent.idle_since = None;
                if self.sent {
                    parent.wakes += 1;
                    parent.retry_at = None;
                } else {
                    parent.retry_at = Some(Instant::now() + self.host.timing.retry);
                }
            }
            registry.poke();
        }
    }
    let delivering = Delivering {
        host: Arc::clone(host),
        key: wake.parent_key,
        sent: false,
    };
    let started = crate::supervisor::spawn_one_of_many(
        "mavi delegate results",
        "mavi delegate work",
        move || {
            let mut delivering = delivering;
            let host = Arc::clone(&delivering.host);
            // The person's own message goes first, and one that ended the turn
            // meanwhile keeps the results back.
            let sent = send_results(&host, &wake.session, &wake.ids, &wake.finished, |parent| {
                parent.sending == 0 && !parent.interrupted
            });
            match sent {
                Ok(()) => delivering.sent = true,
                Err(why) => log::info!(target: "mavi", "results of delegated threads wait: {why}"),
            }
        },
    );
    if let Err(e) = started {
        log::warn!(target: "mavi", "results of delegated threads could not be sent: {e}");
    }
}

// ---------------------------------------------------------------------------
// Workers
// ---------------------------------------------------------------------------

/// Runs `job` for delegation `id`, whose `busy` already says so.
fn spawn(host: &Arc<Host>, id: &str, job: Job) {
    /// A worker that panics must not leave its delegation busy for ever, nor
    /// its agent running.
    struct Unwound(Arc<Host>, String);
    impl Drop for Unwound {
        fn drop(&mut self) {
            if std::thread::panicking() {
                fail(&self.0, &self.1, "Waylode hit an internal error.");
            }
        }
    }
    let unwound = Unwound(Arc::clone(host), id.to_owned());
    let started =
        crate::supervisor::spawn_one_of_many("mavi delegate", "mavi delegate work", move || {
            let Unwound(host, id) = &unwound;
            #[cfg(test)]
            let _serial = crate::harness::sidecar::lend_test_serial(host.serial);
            work(host, id, job);
        });
    if let Err(e) = started {
        fail(host, id, &format!("Its work could not be started: {e}"));
    }
}

/// Ends a delegation that went wrong in the host, without reading any further.
fn fail(host: &Arc<Host>, id: &str, why: &str) {
    let left = host.state.delegates.edit(|inner| {
        let e = inner.find(id)?;
        let session = e.d.session_id.clone();
        let mut held = None;
        if e.active() {
            if e.d.status != DelegationStatus::Stopped {
                e.d.status = DelegationStatus::Failed;
            }
            e.d.error = Some(crate::ledger::redact::text(why));
            held = Some(e.held());
            let delivery = delivery_for(e);
            e.close(delivery);
        }
        Some((session, held))
    });
    let (session, held) = left.unwrap_or_default();
    if let Some(session) = session {
        host.state.stop_session(&session);
    }
    if let Some(why) = held.and_then(|held| held.let_go(host.council.as_ref())) {
        log::warn!(target: "mavi", "the end of a delegated thread was not recorded: {why}");
    }
    host.state.delegates.poke();
}

fn delivery_for(e: &Entry) -> DelegationDelivery {
    match e.stopped_by {
        None | Some(StoppedBy::Person) => DelegationDelivery::Pending,
        // Nor does it know the earlier result that comes with this.
        Some(StoppedBy::Agent) if e.earlier.is_some() => DelegationDelivery::Pending,
        // It knows: it asked for this.
        Some(StoppedBy::Agent) => DelegationDelivery::Acknowledged,
        Some(StoppedBy::Parent) => DelegationDelivery::None,
    }
}

/// Why a start did not go through.
enum NoStart {
    /// The app is full again; it waits for a place.
    NoPlace,
    /// It was stopped meanwhile.
    Stopped,
    Failed(String),
    /// A finished thread is not started again after all; with the session
    /// launched for it, if one was.
    Withdrawn(Option<String>),
}

/// Puts a finished thread back as it was: what would have started it again is
/// not to be sent.
fn withdraw(host: &Arc<Host>, id: &str, session: Option<String>) {
    if let Some(session) = session {
        host.state.stop_session(&session);
    }
    let held = host.state.delegates.edit(|inner| {
        let e = inner.find(id)?;
        if e.d.status == DelegationStatus::Stopped {
            return None;
        }
        // Only what an agent sent is ever withdrawn.
        e.untold_withdrawal = true;
        let waiting = e.queue.len();
        e.queue.retain(|message| !message.from_agent);
        if e.queue.len() < waiting {
            e.notes.push(AGENT_MESSAGE_DROPPED);
        }
        e.d.session_id = None;
        // The person wrote meanwhile: it starts again for that.
        if !e.queue.is_empty() {
            e.d.status = DelegationStatus::Queued;
            return None;
        }
        let before = e.before.take().unwrap_or_else(|| Before {
            status: DelegationStatus::Failed,
            result: e.d.result.clone(),
            truncated: e.d.result_truncated,
            delivery: DelegationDelivery::Held,
        });
        e.d.status = before.status;
        e.d.result = before.result;
        e.d.result_truncated = before.truncated;
        let said = std::mem::take(&mut e.notes);
        e.d.error = (!said.is_empty()).then(|| said.join(" "));
        let held = e.held();
        e.close(before.delivery);
        e.read = before.delivery == DelegationDelivery::Acknowledged;
        Some(held)
    });
    if let Some(why) = held.and_then(|held| held.let_go(host.council.as_ref())) {
        log::warn!(target: "mavi", "the end of a delegated thread was not recorded: {why}");
    }
}

fn work(host: &Arc<Host>, id: &str, job: Job) {
    let registry = &host.state.delegates;
    match job {
        Job::Start => match start_child(host, id) {
            Ok(()) => {}
            Err(NoStart::NoPlace) => {
                registry.edit(|inner| {
                    if let Some(e) = inner.find(id) {
                        if e.d.status == DelegationStatus::Starting {
                            e.d.status = DelegationStatus::Queued;
                        }
                    }
                });
            }
            Err(NoStart::Stopped) => {}
            Err(NoStart::Withdrawn(session)) => withdraw(host, id, session),
            Err(NoStart::Failed(why)) => {
                registry.edit(|inner| {
                    if let Some(e) = inner.find(id) {
                        if e.d.status != DelegationStatus::Stopped {
                            e.d.status = DelegationStatus::Failed;
                            e.d.error = Some(crate::ledger::redact::text(&why));
                        }
                    }
                });
                return finish(host, id);
            }
        },
        Job::Send => send_waiting(host, id),
        Job::Finish => return finish(host, id),
    }
    // Stopped while this ran: whatever it left is cleaned up here, by the one
    // worker there is.
    let stopped = registry.edit(|inner| {
        let e = inner.find(id)?;
        if e.d.status == DelegationStatus::Stopped && !e.settled {
            e.busy = Some(Job::Finish);
            return Some(());
        }
        e.busy = None;
        None
    });
    if stopped.is_some() {
        finish(host, id);
    }
    registry.poke();
}

/// Applies `change` to a delegation that is still starting.
fn still_starting<T>(
    host: &Host,
    id: &str,
    change: impl FnOnce(&mut Entry) -> T,
) -> Result<T, NoStart> {
    host.state.delegates.edit(|inner| {
        if inner.closed {
            return Err(NoStart::Stopped);
        }
        match inner.find(id) {
            Some(e) if e.d.status == DelegationStatus::Starting => Ok(change(e)),
            _ => Err(NoStart::Stopped),
        }
    })
}

fn start_child(host: &Arc<Host>, id: &str) -> Result<(), NoStart> {
    let failed = |why: String| NoStart::Failed(why);
    let (d, asked, review, by_person) = still_starting(host, id, |e| {
        e.d.started_at_ms.get_or_insert(super::session::now_ms());
        (
            e.d.clone(),
            e.asked_mode.clone(),
            e.review.clone(),
            e.by_person,
        )
    })?;
    // The parent's mode now, not when it asked: the person may have lowered it
    // while this waited. One that goes on also stays as low as it was, and the
    // person may have opened it in another mode since it finished.
    let judged = || -> Result<_, NoStart> {
        // Asked each time: making a worktree takes long, and the person may
        // have switched delegation off, or written to it, since.
        if let Some(refusal) = crate::tool_config::mcp_tool_refusal("waylode_thread_delegate") {
            let for_person = still_starting(host, id, |e| {
                e.queue.iter().any(|message| !message.from_agent)
            })?;
            // What an agent asked for and has not started does not start, and
            // nothing an agent sent starts a finished thread again.
            if !for_person && d.conversation_id.is_some() {
                return Err(NoStart::Withdrawn(None));
            }
            if !for_person && !by_person {
                return Err(failed(refusal));
            }
        }
        let last = d.conversation_id.is_some().then(|| {
            host.state
                .summary_for_thread(&d.child_key)
                .map_or_else(|| d.mode.clone(), |s| s.mode)
        });
        live_parent(&host.state, &d.parent_key)
            .and_then(|parent| {
                judge_mode(
                    host,
                    &parent,
                    Wanted {
                        backend: d.backend,
                        launcher_id: d.launcher_id.as_deref(),
                        asked: asked.as_deref(),
                        had: last.as_deref(),
                        review: review.is_some(),
                        by_person,
                    },
                )
            })
            .map_err(failed)
    };
    judged()?;
    let resume = d.conversation_id.clone().filter(|_| d.worktree.is_some());
    let worktree = match &d.worktree {
        Some(path) => path.clone(),
        None => {
            let (path, warning) = make_worktree(&d, by_person).map_err(failed)?;
            // Written down even when it was stopped: the worktree is there.
            host.state.delegates.edit(|inner| {
                if let Some(e) = inner.find(id) {
                    e.d.worktree = Some(path.clone());
                    if let (Some(warning), Some(scope)) = (warning, e.d.scope.as_mut()) {
                        scope.warnings.push(warning);
                    }
                }
            });
            path
        }
    };
    still_starting(host, id, |_| ())?;
    let brief = if resume.is_none() {
        host.council.brief(Path::new(&worktree), &d.task)
    } else {
        String::new()
    };
    claim(host, id, &d.mode);
    let mode = judged()?;
    still_starting(host, id, |e| e.d.mode.clone_from(&mode))?;
    let started = host.state.start_with_options(
        StartRequest::for_delegate(
            DelegateStart {
                path: worktree,
                backend: MaviBackend::from(d.backend),
                launcher_id: d.launcher_id.clone(),
                model: d.model.clone(),
                mode: mode.clone(),
                child_key: d.child_key.clone(),
                parent_key: d.parent_key.clone(),
                resume: resume.clone(),
            },
            &DelegateConsent(()),
        ),
        watching(&host.state, Arc::clone(&host.emit)),
        host.program.clone(),
        host.policy.as_ref(),
    );
    let session = match started {
        Ok(summary) => summary.id,
        Err(_) if host.state.available_slots() == 0 => return Err(NoStart::NoPlace),
        Err(why) => return Err(failed(why.into_message())),
    };
    let queued = still_starting(host, id, |e| {
        e.d.session_id = Some(session.clone());
        std::mem::take(&mut e.queue)
    });
    let queued = match queued {
        Ok(queued) => queued,
        Err(stopped) => {
            // Stopped before it was known which session to stop.
            host.state.stop_session(&session);
            host.state.delegates.edit(|inner| {
                if let Some(e) = inner.find(id) {
                    e.d.session_id = Some(session);
                }
            });
            return Err(stopped);
        }
    };
    // The parent may have been lowered since the mode was judged. From here on
    // `parent_mode_changed` finds the session itself.
    let parent = live_parent(&host.state, &d.parent_key).map_err(failed)?;
    let held = host.state.summary(&session).is_ok_and(|child| {
        if by_person {
            person_permits(agent_of(&parent), agent_of(&child))
        } else {
            permits(agent_of(&parent), agent_of(&child))
        }
    }) || hold_to(&host.state, &session, agent_of(&parent));
    if !held {
        return Err(failed(PARENT_LOWERED.to_owned()));
    }
    // And, whatever its mode, at the level it did start under.
    started_within_posture(host, &parent.id, &session).map_err(failed)?;
    let mut queued = queued;
    drop_beyond_parent(host, id, &d.parent_key, &session, &mut queued);
    // Started again only for what has just been taken out.
    if resume.is_some() && queued.is_empty() {
        return Err(NoStart::Withdrawn(Some(session)));
    }
    let queued = text::as_sent(&queued);
    let first = match resume {
        Some(_) => queued.join("\n\n"),
        None => text::child_prompt(&d, &brief, review.as_ref(), &queued),
    };
    let turn = host
        .state
        .send_prompt(&session, &first)
        .map_err(|why| failed(why.into_message()))?;
    still_starting(host, id, |e| {
        e.sent_turn = u32::try_from(turn).ok();
        e.d.status = DelegationStatus::Working;
        e.before = None;
    })?;
    record(host, id, session);
    Ok(())
}

/// Claims what a delegation works on, unless it has or only reads.
fn claim(host: &Host, id: &str, mode: &str) {
    let lane = lock(&host.state.delegates.inner)
        .find(id)
        .filter(|e| !e.claimed && mode != "inspect")
        .and_then(|e| e.lane())
        .filter(|lane| !lane.files.is_empty() || !lane.symbols.is_empty());
    let Some(lane) = lane else { return };
    let claimed = host.council.claim(&lane);
    host.state.delegates.edit(|inner| {
        if let Some(e) = inner.find(id) {
            e.claimed = true;
            if let (Err(why), Some(scope)) = (claimed, e.d.scope.as_mut()) {
                let warning = format!("Its files could not be claimed: {why}");
                if !scope.warnings.contains(&warning) {
                    scope.warnings.push(warning);
                }
            }
        }
    });
}

/// Puts a delegation whose agent works in `session` on the board, unless it is there.
/// Last of all: the board says an agent runs, and one does now. Whatever it answers,
/// the delegation stands.
fn record(host: &Host, id: &str, session: String) {
    if lock(&host.state.delegates.inner)
        .find(id)
        .is_none_or(|e| e.ticket.is_some())
    {
        return;
    }
    let process_id = agent_process(host, &session);
    // In a statement of its own: the lock would be held while the board is written.
    let known = lock(&host.state.delegates.inner)
        .find(id)
        .map(|e| (e.d.clone(), e.task_id.clone()));
    let Some((delegation, task_id)) = known else {
        return;
    };
    let (record, ticket) = host.council.record_start(&council::RunAsk {
        delegation,
        task_id,
        session,
        process_id,
    });
    host.state.delegates.edit(|inner| {
        if let Some(e) = inner.find(id) {
            e.d.record = Some(record);
            e.ticket = ticket;
        }
    });
}

/// The agent's process id. Codex and ACP agents are started a moment after
/// their session.
fn agent_process(host: &Host, session: &str) -> Option<u32> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Some(pid) = host.state.process_id(session) {
            return Some(pid);
        }
        let ended = host
            .state
            .summary(session)
            .map_or(true, |s| s.phase == MaviPhase::Ended);
        if ended || Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Makes the child's worktree at the commit the delegation names, the way every
/// worktree of Waylode's is made. Returns its path and what the person should
/// know about it.
fn make_worktree(d: &Delegation, by_person: bool) -> Result<(String, Option<String>), String> {
    use crate::engine::worktree_hooks::HookCaller;
    use crate::engine::worktree_tool::{create_worktree, Contents, NewWorktree};
    let (Some(branch), Some(base)) = (d.branch.as_deref(), d.base_oid.as_deref()) else {
        return Err("The delegation names no branch or commit to start from.".into());
    };
    let made = create_worktree(&NewWorktree {
        repo: &d.repo_root,
        branch,
        base: Some(base),
        target: None,
        contents: Contents::Delegated {
            devmap: crate::engine::worktree::DevmapMode::Stacked,
        },
        caller: if by_person {
            HookCaller::Person
        } else {
            HookCaller::Agent
        },
    })
    .map_err(|why| format!("Its worktree could not be made: {}", why.into_message()))?;
    let at = crate::engine::handoff::try_head_oid(Path::new(&made.path));
    if at.as_deref() != Some(base) {
        // Left where it is: a hook may have put something there.
        return Err(format!(
            "Its new worktree {} is not at commit {base}, so it was not started there.",
            made.path
        ));
    }
    Ok((
        made.path,
        made.hook_error
            .map(|why| format!("A hook failed while its worktree was made: {why}"))
            .or(made.hook_notice),
    ))
}

/// Takes out of `waiting` what the parent's agent sent, unless it may still
/// have the thread in `session` work for it: the person may have let the thread
/// do more since. Dropped, not kept: it would hold up the end for ever.
fn drop_beyond_parent(
    host: &Host,
    id: &str,
    parent_key: &str,
    session: &str,
    waiting: &mut Vec<Waiting>,
) {
    if !waiting.iter().any(|message| message.from_agent) {
        return;
    }
    let may = crate::tool_config::agents_may_delegate()
        && live_parent(&host.state, parent_key).is_ok_and(|parent| {
            host.state
                .summary(session)
                .is_ok_and(|child| within_parent(host, &parent, &child))
        });
    if !may {
        waiting.retain(|message| !message.from_agent);
        host.state.delegates.edit(|inner| {
            if let Some(e) = inner.find(id) {
                e.notes.push(AGENT_MESSAGE_DROPPED);
            }
        });
    }
}

/// Sends the waiting messages as one turn.
fn send_waiting(host: &Arc<Host>, id: &str) {
    let registry = &host.state.delegates;
    let taken = registry.edit(|inner| {
        let e = inner.find(id)?;
        let session = e.d.session_id.clone()?;
        let parent = e.d.parent_key.clone();
        Some((session, parent, std::mem::take(&mut e.queue)))
    });
    let Some((session, parent, mut waiting)) = taken else {
        return;
    };
    drop_beyond_parent(host, id, &parent, &session, &mut waiting);
    if waiting.is_empty() {
        return;
    }
    // One the person opened again after it finished holds neither its files nor a run any
    // more. A run the board refused before is not asked for with every message.
    if let Ok(child) = host.state.summary(&session) {
        claim(host, id, &child.mode);
    }
    let sent = host
        .state
        .send_between_turns(&session, &text::as_sent(&waiting).join("\n\n"));
    let unrecorded = registry.edit(|inner| {
        let Some(e) = inner.find(id) else {
            return false;
        };
        let went = sent.is_ok();
        match sent {
            Ok(turn) => e.sent_turn = u32::try_from(turn).ok(),
            // The person was faster, the agent began a turn of its own, or it
            // ended: they wait for the next look, which tells these apart.
            Err(_) => {
                if e.d.status != DelegationStatus::Stopped {
                    e.queue.splice(0..0, waiting);
                }
            }
        }
        e.idle_since = None;
        e.quiet_since = None;
        went && e
            .d
            .record
            .as_ref()
            .is_none_or(|record| record.state == DelegationRecordState::Recorded)
    });
    if unrecorded {
        record(host, id, session);
    }
}

/// Ends the work: stops the agent, reads what it said and did, closes the
/// record. Runs for a turn that ended, an agent that died, a start that failed
/// and a stop alike; only the first may find that there is more to come.
fn finish(host: &Arc<Host>, id: &str) {
    let registry = &host.state.delegates;
    let Some((d, sent_turn, review, closed)) = registry.edit(|inner| {
        let closed = inner.closed;
        let e = inner.find(id)?;
        Some((e.d.clone(), e.sent_turn, e.review.clone(), closed))
    }) else {
        return;
    };
    let mut result = None;
    let mut ended_as = DelegationStatus::Failed;
    let mut error = d.error.clone();
    let mut problem = None;
    if let Some(session) = &d.session_id {
        let last = host.state.summary(session).ok();
        let decided = matches!(
            d.status,
            DelegationStatus::Stopped | DelegationStatus::Failed
        );
        if let (Some(last), false) = (&last, decided) {
            // The person sent it something in the last moment, or it went on by
            // itself.
            let works = match last.phase {
                MaviPhase::Working | MaviPhase::Approval | MaviPhase::Disconnected => true,
                MaviPhase::Ended => false,
                MaviPhase::Ready | MaviPhase::Idle => host.state.in_own_turn(session),
            };
            if works {
                let goes_on = registry.edit(|inner| {
                    let e = inner.find(id)?;
                    if inner_stopped(e) {
                        // Stopped meanwhile, which counts on this to clean up.
                        return None;
                    }
                    e.busy = None;
                    e.idle_since = None;
                    e.quiet_since = None;
                    e.notes.retain(|note| *note != BACKGROUND_CUT);
                    Some(())
                });
                if goes_on.is_some() {
                    return registry.poke();
                }
            }
            ended_as = match last.last_turn.as_deref() {
                Some("ok") => DelegationStatus::Completed,
                Some("interrupted") => DelegationStatus::Interrupted,
                _ => DelegationStatus::Failed,
            };
            if ended_as == DelegationStatus::Failed {
                error = Some(match &last.exit {
                    Some(exit) => format!("Its agent ended: {exit}"),
                    None => "Its last turn failed.".to_owned(),
                });
            }
        } else if last.is_none() {
            error.get_or_insert("Its agent ended.".to_owned());
        }
        let watch = host.state.end_watch(session).ok();
        host.state.stop_session(session);
        if let Some(Err(why)) = watch.map(|watch| watch.wait(host.timing.stop_wait)) {
            problem = Some(format!(
                "Its agent was stopped, but something it started may still run: {why}."
            ));
        }
        result = host.state.last_reply(session).ok().flatten();
        if let Ok(last) = host.state.summary(session) {
            registry.edit(|inner| {
                if let Some(e) = inner.find(id) {
                    e.d.turns = last.turns;
                    if last.conversation_id.is_some() {
                        e.d.conversation_id = last.conversation_id;
                    }
                }
            });
        }
    }
    let outcome = match (&d.worktree, &d.base_oid) {
        // Nothing to read at exit, and nobody to tell.
        (Some(worktree), Some(base)) if !closed => {
            Some(host.council.outcome(Path::new(worktree), base))
        }
        _ => None,
    };
    let verdict = review.map(|of| {
        let verdict = judge_review(
            &of,
            id,
            ended_as == DelegationStatus::Completed && sent_turn.is_some(),
            result.as_ref(),
            outcome.as_ref(),
        );
        (of, verdict)
    });
    // Nobody is left to tell at exit.
    let verdict = verdict
        .filter(|_| !closed)
        .map(|(of, verdict)| (reviewed_now(host, &of.delegation_id), of, verdict));
    // Read before the registry is locked.
    let may_send = crate::tool_config::agents_may_delegate();
    let held = registry.edit(|inner| inner.find(id).map(Entry::held));
    let unrecorded = held.and_then(|held| {
        let ending = match d.status {
            DelegationStatus::Stopped => Ending::Stopped,
            _ if ended_as == DelegationStatus::Completed => Ending::Completed,
            _ => Ending::Failed,
        };
        Held { ending, ..held }.let_go(host.council.as_ref())
    });
    registry.edit(|inner| {
        if let Some(((now, moved), of, verdict)) = verdict {
            if let Some(target) = inner.find(&of.delegation_id) {
                // While it works its outcome is read when it finishes.
                if let (Some(outcome), true) = (moved, target.settled) {
                    target.d.outcome = Some(outcome);
                }
                note_review(&mut target.d, now.as_ref(), verdict);
            }
        }
        let Some(e) = inner.find(id) else { return };
        if let Some(outcome) = outcome {
            let moved = |review: &DelegationReview| {
                outcome.head_oid.as_ref() != Some(&review.commit) || outcome.uncommitted > 0
            };
            // A verdict is about a commit. This is no longer that one.
            if e.d.review.as_ref().is_some_and(moved) {
                e.d.review = None;
            }
            e.d.outcome = Some(outcome);
        }
        if let (Some(why), Some(record)) = (unrecorded, e.d.record.as_mut()) {
            record.reason = Some(format!("Its end could not be written to the board: {why}"));
        }
        // A restart queued at the end of a turn and stopped before it began:
        // that turn's result is still the thread's. One a message asked for
        // keeps its result in `earlier`, or the agent was given it.
        if let Some(before) = e.before.take() {
            if result.is_none()
                && e.d.result.is_none()
                && e.earlier != before.result
                && before.delivery == DelegationDelivery::Pending
            {
                e.d.result = before.result;
                e.d.result_truncated = before.truncated;
            }
        }
        if let Some(reply) = result {
            e.d.result = Some(reply.text);
            e.d.result_truncated = reply.truncated;
        }
        // Taken out before it is asked whether there is more: what an agent
        // may no longer send must not cost the result.
        if !may_send {
            let waiting = e.queue.len();
            e.queue.retain(|message| !message.from_agent);
            if e.queue.len() < waiting {
                e.notes.push(AGENT_MESSAGE_DROPPED);
            }
        }
        // Said to it after its last turn ended: it goes on with that, and what
        // it answers then is the result.
        let more = !e.queue.is_empty()
            && !inner_stopped(e)
            && ended_as == DelegationStatus::Completed
            && can_continue(&e.d).is_ok();
        if more {
            e.notes.retain(|note| *note != BACKGROUND_CUT);
            e.busy = None;
            e.d.session_id = None;
            e.before = Some(Before {
                status: ended_as,
                result: e.d.result.take(),
                truncated: e.d.result_truncated,
                delivery: DelegationDelivery::Pending,
            });
            e.d.result_truncated = false;
            e.sent_turn = None;
            e.idle_since = None;
            e.quiet_since = None;
            e.d.status = DelegationStatus::Queued;
            return;
        }
        if !e.queue.is_empty() {
            e.queue.clear();
            problem = Some("A message sent to it after its last turn was not taken.".to_owned());
        }
        if !inner_stopped(e) {
            e.d.status = ended_as;
        }
        let said: Vec<String> = error
            .into_iter()
            .chain(e.notes.drain(..).map(str::to_owned))
            .chain(problem)
            .collect();
        e.d.error = (!said.is_empty()).then(|| crate::ledger::redact::text(&said.join(" ")));
        let delivery = delivery_for(e);
        e.close(delivery);
    });
    registry.edit(Inner::prune);
    registry.poke();
}

/// The work of delegation `id` as it is when its review ends: someone may have committed
/// there since it finished. Also its new outcome, if the one it has is no longer true.
fn reviewed_now(host: &Host, id: &str) -> (Result<GitFacts, String>, Option<DelegationOutcome>) {
    let known = lock(&host.state.delegates.inner)
        .find(id)
        .map(|e| e.d.clone());
    let Some(Delegation {
        worktree: Some(worktree),
        base_oid: Some(base),
        outcome,
        ..
    }) = known
    else {
        return (Err("it is no longer listed.".to_owned()), None);
    };
    let worktree = Path::new(&worktree);
    let now = council::git_facts(worktree, &base);
    let moved = now.as_ref().is_ok_and(|now| {
        outcome.is_none_or(|old| {
            old.head_oid.as_ref() != Some(&now.head) || old.uncommitted != now.uncommitted
        })
    });
    let outcome = moved.then(|| host.council.outcome(worktree, &base));
    (now, outcome)
}

/// Writes a review's verdict on the work it was about, which is at `now`.
fn note_review(
    target: &mut Delegation,
    now: Result<&GitFacts, &String>,
    mut verdict: DelegationReview,
) {
    let changed = match now {
        Ok(now) if now.head == verdict.commit => None,
        Ok(_) => Some(format!(
            "The work changed after commit {} was reviewed.",
            verdict.commit.get(..12).unwrap_or(&verdict.commit)
        )),
        Err(why) => Some(format!(
            "The work could not be read when its review ended: {why}"
        )),
    };
    if let Some(changed) = changed {
        verdict.detail = crate::ledger::redact::text(&changed);
        verdict.verdict = DelegationVerdict::Inconclusive;
    }
    let now = now.ok().map(|now| &now.head);
    // A reviewer that came to nothing does not undo one that did not.
    let kept = verdict.verdict == DelegationVerdict::Inconclusive
        && target.review.as_ref().is_some_and(|old| {
            old.verdict != DelegationVerdict::Inconclusive && Some(&old.commit) == now
        });
    if !kept {
        target.review = Some(verdict);
    }
}

fn inner_stopped(e: &Entry) -> bool {
    e.d.status == DelegationStatus::Stopped
}

/// The verdict a review ended with. Only one readable verdict, in the reviewer's
/// last line, about the very commit it was given, counts; anything else is no
/// verdict, never a pass.
fn judge_review(
    of: &ReviewSubject,
    reviewer: &str,
    completed: bool,
    reply: Option<&super::session::LastReply>,
    outcome: Option<&crate::delegation::DelegationOutcome>,
) -> DelegationReview {
    use crate::campaigns::runner::check_verdict;
    let answer = |verdict, detail: &str| DelegationReview {
        verdict,
        reviewer_id: reviewer.to_owned(),
        commit: of.commit.clone(),
        detail: detail.to_owned(),
    };
    let none = |detail| answer(DelegationVerdict::Inconclusive, detail);
    if !completed {
        return none("The reviewer did not finish.");
    }
    let Some(reply) = reply else {
        return none("The reviewer said nothing.");
    };
    if reply.truncated {
        return none("The review was too long to be read whole.");
    }
    let there = outcome.is_some_and(|seen| {
        seen.head_oid.as_deref() == Some(of.commit.as_str()) && seen.uncommitted == 0
    });
    if !there {
        return none(
            "The reviewer's worktree is not as it was given, so what it looked at is not certain.",
        );
    }
    if check_verdict(&reply.text, &of.commit).is_ok() {
        return answer(
            DelegationVerdict::Passed,
            "The reviewer passed this commit.",
        );
    }
    // The same rules for the other word: one verdict, last, about this commit.
    let failed = format!("VERDICT: FAIL {}", of.commit);
    let as_pass = reply
        .text
        .replace(&failed, &format!("VERDICT: PASS {}", of.commit));
    if as_pass != reply.text && check_verdict(&as_pass, &of.commit).is_ok() {
        return answer(
            DelegationVerdict::Failed,
            "The reviewer rejected this commit.",
        );
    }
    none("The review does not end with one readable verdict about this commit.")
}

// ---------------------------------------------------------------------------
// The page's commands
// ---------------------------------------------------------------------------

use crate::commands::off_thread;
use crate::ipc_error::{CommandError, IpcError};

/// The attached host, for a command.
fn host_for(app: &tauri::AppHandle, state: &MaviState) -> Result<Arc<Host>, CommandError> {
    attach(app, state);
    state.delegates.host().map_err(CommandError::plain)
}

/// Hands work to a new thread of its own.
#[tauri::command(async)]
pub async fn cmd_mavi_delegate(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    request: DelegateRequest,
) -> Result<Delegation, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let host = host_for(&app, &state)?;
        delegate(&host, &Asker::Person, request)
    })
    .await
}

/// What the person may delegate from a thread, for the delegation form.
#[tauri::command(async)]
pub async fn cmd_mavi_delegate_options(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    parent_key: String,
    review: bool,
) -> Result<Vec<DelegateOption>, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let host = host_for(&app, &state)?;
        options(&host, &parent_key, review).map_err(CommandError::plain)
    })
    .await
}

/// Every delegation, and who can be delegated to.
#[tauri::command(async)]
pub async fn cmd_mavi_delegations(
    state: tauri::State<'_, MaviState>,
) -> Result<DelegationList, IpcError> {
    let state = state.inner().clone();
    off_thread(move || Ok(list(&state))).await
}

/// The person sends a delegated thread a message.
#[tauri::command(async)]
pub async fn cmd_mavi_delegation_message(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    id: String,
    text: String,
    interrupt: bool,
) -> Result<Delegation, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let host = host_for(&app, &state)?;
        message(&host, &Asker::Person, &id, &text, interrupt)
            .map(|(d, _)| d)
            .map_err(CommandError::plain)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_mavi_delegation_stop(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<Delegation, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let host = host_for(&app, &state)?;
        stop(&host, &Asker::Person, &id).map_err(CommandError::plain)
    })
    .await
}

/// "Send result to agent".
#[tauri::command(async)]
pub async fn cmd_mavi_delegation_deliver(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    id: String,
) -> Result<Delegation, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let host = host_for(&app, &state)?;
        deliver(&host, &id).map_err(CommandError::plain)
    })
    .await
}

/// Stops what thread `parent_key` delegated and forgets it. Returns how many
/// were stopped.
#[tauri::command(async)]
pub async fn cmd_mavi_delegations_forget(
    app: tauri::AppHandle,
    state: tauri::State<'_, MaviState>,
    parent_key: String,
) -> Result<usize, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let host = host_for(&app, &state)?;
        Ok(forget(&host, &parent_key))
    })
    .await
}
