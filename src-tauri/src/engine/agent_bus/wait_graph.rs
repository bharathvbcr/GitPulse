// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Who waits for whom right now, and the circles in it.
//!
//! An agent in `waylode_agent_wait` does nothing until somebody writes to it. Each agent's server is
//! a process of its own, so a wait that names whom it is for is written to `waits/waits.json`, where
//! the others see it. Agents that wait only for each other get no answer however long they wait:
//! the one that began last is told so and returns, and the others go on waiting for it.
//!
//! - Only a caller that is provably the reader writes a row ([`WaitWatch::begin`]); anyone may peek
//!   at any inbox, and a row planted for somebody else would invent a deadlock.
//! - A wait for anyone, or for a person, is no row: nobody in particular holds it.
//! - The rows are a hint beside the bus. When they cannot be read or written the wait goes on as it
//!   did before there were any, and says `wait_graph: "unavailable"`.
//!
//! The file has a folder and a lock of its own. Every waiter watches `lanes/`, so a row written
//! there would wake them all to read the whole bus.
//!
//! **Lock order:** the lock of `waits/` is never held while the bus lock is taken, nor the other way
//! round. Every function here lets go of one before it asks for the other, or reads the file
//! without a lock, which is safe for one file because every writer replaces it whole.

mod cycles;

use self::cycles::{Cycle, Edge, Graph, Kind, Step};
use super::asks::{one_send, open_asks, send_group};
use super::identity::answers_to_name;
use super::*;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};

const WAITS_DIR: &str = "waits";
const WAITS_FILE: &str = "waits.json";
/// Most rows kept, those that run and those that just ended together.
const MAX_WAIT_ROWS: usize = 256;
/// Most agents one wait may name, each of which could end it. One for more is not tracked.
const MAX_WAIT_TARGETS: usize = 32;
/// How long a wait that timed out is remembered. An agent that waits longer than one call allows
/// calls again, and between two calls it does not wait.
const RECENT_MS: u64 = 60_000;
/// A row that claims to run for longer than this from now is not one a wait of ours wrote.
const MAX_ROW_LIFE_MS: u64 = 60_000;
/// A message that came after a waiter last looked is taken as its release for this long. A waiter
/// looks at least twice a second, so one that still waits afterwards was not waiting for it.
const RELEASE_MS: u64 = 5_000;
/// How long a wait may be held up by its bookkeeping. Taking a row away gets longer: one left
/// behind looks like an agent that still waits.
const LOCK_WAIT: Duration = Duration::from_millis(250);
const REMOVE_LOCK_WAIT: Duration = Duration::from_secs(1);

const MAX_SHOWN_STEPS: usize = 32;
const MAX_SHOWN_WAITS: usize = 64;
const MAX_SHOWN_EDGES: usize = 128;
const MAX_SHOWN_CYCLES: usize = 16;
const MAX_SHOWN_ENDED: usize = 64;
const MAX_SHOWN_GAPS: usize = 64;
const MAX_SHOWN_CLAIMS: usize = 8;

/* ── The rows ─────────────────────────────────────────────────────────────── */

#[derive(Debug, Clone, Serialize, Deserialize)]
struct WaitsState {
    #[serde(default = "default_bus_schema_version")]
    version: u32,
    waits: Vec<WaitRow>,
}

impl Default for WaitsState {
    fn default() -> Self {
        Self {
            version: AGENT_BUS_SCHEMA_VERSION,
            waits: Vec::new(),
        }
    }
}

/// One wait of one agent.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct WaitRow {
    wait_id: String,
    peer_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    /// The names it waits for. Any one of them can end it.
    waits_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from_peer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reply_to: Option<String>,
    /// The newest message on the bus when the waiter looked and found nothing.
    #[serde(default)]
    seen_seq: u64,
    /// Larger than that of every wait already running when it began, whatever the clock does.
    started_at_ms: u64,
    until_ms: u64,
    /// The server that runs the wait, as [`crate::workbench::process_birth::Stamp`] has it.
    pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    start_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity: Option<String>,
    /// Set when it timed out. It is then no wait, only a sign that the agent may wait again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    finished_at_ms: Option<u64>,
    /// The deadlock this wait was part of, left by the agent that was told of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    told: Option<Told>,
}

/// A deadlock as an answer shows it. It starts at the agent that began to wait last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Told {
    cycle: Vec<Step>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    truncated: bool,
}

impl Told {
    fn of(cycle: &Cycle) -> Self {
        let (cycle, truncated) = cut(cycle.steps.clone(), MAX_SHOWN_STEPS);
        Self { cycle, truncated }
    }
}

impl WaitRow {
    fn is_running(&self) -> bool {
        self.finished_at_ms.is_none()
    }

    fn is_current(&self, now_ms: u64) -> bool {
        match self.finished_at_ms {
            Some(at) => now_ms.saturating_sub(at) < RECENT_MS,
            None => {
                now_ms < self.until_ms && self.until_ms.saturating_sub(now_ms) <= MAX_ROW_LIFE_MS
            }
        }
    }

    fn because(&self) -> String {
        let began = if self.is_running() {
            "waits for"
        } else {
            "waited until a moment ago for"
        };
        let what = match (&self.reply_to, &self.thread_key) {
            (Some(id), _) => format!("a reply to message {id}"),
            (None, Some(thread)) => format!("a message on thread {thread}"),
            (None, None) => "a message".to_string(),
        };
        format!("{began} {what}")
    }
}

/// Leaves out rows whose time is over or whose process is known to be gone. One that cannot be
/// asked about keeps its row until its time is over.
fn current(mut rows: Vec<WaitRow>, now_ms: u64) -> Vec<WaitRow> {
    use crate::workbench::process_birth::{recorded_liveness, running_since, Liveness};
    let mut gone: HashMap<(u32, u64, Option<String>), bool> = HashMap::new();
    rows.retain(|row| {
        row.is_current(now_ms)
            && !row.start_ns.is_some_and(|start| {
                *gone
                    .entry((row.pid, start, row.identity.clone()))
                    .or_insert_with(|| {
                        let identity = row.identity.as_deref();
                        recorded_liveness(row.pid, start, identity, &running_since)
                            == Liveness::Gone
                    })
            })
    });
    rows
}

fn waits_dir_beside(lanes_dir: &Path) -> Result<PathBuf, CommandError> {
    lanes_dir
        .parent()
        .map(|parent| parent.join(WAITS_DIR))
        .ok_or_else(|| CommandError::from("the lanes folder has no parent"))
}

fn read_waits(waits_dir: &Path) -> Result<WaitsState, CommandError> {
    read_json_bounded(&waits_dir.join(WAITS_FILE), STATE_FILE_CAP)
}

/// Whether the file at `path` could be read whole and is no JSON at all.
fn is_not_json(path: &Path) -> bool {
    let mut bytes = Vec::new();
    let read =
        fs::File::open(path).and_then(|file| file.take(STATE_FILE_CAP + 1).read_to_end(&mut bytes));
    read.is_ok()
        && bytes.len() as u64 <= STATE_FILE_CAP
        && serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_err()
}

/// Changes the rows under their own lock, then drops those that are over. A file that is no JSON, as
/// a power loss may leave it, is replaced: nobody can read a row in it. One that cannot be read for
/// another reason, or was written by a newer build, is an error and stays as it is.
fn change_waits<T>(
    waits_dir: &Path,
    wait: Duration,
    change: impl FnOnce(&mut Vec<WaitRow>) -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    waiting_for_bus_until(Instant::now() + wait, || {
        with_bus_lock(waits_dir, true, || {
            let mut state = match read_waits(waits_dir) {
                Err(error) if is_not_json(&waits_dir.join(WAITS_FILE)) => {
                    log::warn!(target: "wait_graph", "starting the waits anew: {}", error.message());
                    WaitsState::default()
                }
                read => read?,
            };
            let out = change(&mut state.waits)?;
            state.waits = current(state.waits, now_epoch_ms());
            let bytes = serde_json::to_vec(&state)
                .map_err(|e| CommandError::from(format!("cannot serialize the waits: {e}")))?;
            if bytes.len() as u64 > STATE_FILE_CAP {
                return Err("the waits do not fit in their file".into());
            }
            write_ephemeral_atomic(&waits_dir.join(WAITS_FILE), &bytes)
                .map_err(|e| CommandError::from(format!("cannot write the waits: {e}")))?;
            Ok(out)
        })
    })
}

/* ── One wait, from its start to its answer ───────────────────────────────── */

/// The wait a caller is about to begin.
pub(crate) struct WaitRequest<'a> {
    pub repo_path: &'a str,
    /// Whether the caller is provably `peer_id`.
    pub proven: bool,
    pub peer_id: &'a str,
    pub session_id: Option<&'a str>,
    pub from_peer: Option<&'a str>,
    pub thread_key: Option<&'a str>,
    pub reply_to: Option<&'a str>,
    /// The newest message on the bus when the caller looked and found nothing for it.
    pub seen_seq: u64,
    /// How long it is going to wait from now.
    pub remaining: Duration,
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitEnd {
    Mail,
    TimedOut,
    /// [`WaitWatch::is_to_end_a_deadlock`] said so.
    Deadlock,
}

/// The bookkeeping of one wait. It never fails the wait. Dropping it takes its row away.
pub(crate) struct WaitWatch {
    row: Option<WaitRowGuard>,
    unavailable: bool,
    /// The deadlock this wait was part of when it last looked.
    seen: Option<Cycle>,
}

impl WaitWatch {
    /// Writes the row of a wait, when the caller is proven and the wait names whom it is for.
    pub(crate) fn begin(request: &WaitRequest<'_>) -> Self {
        let row = if request.proven {
            register(request)
        } else {
            Ok(None)
        };
        Self {
            unavailable: row.is_err(),
            row: row.unwrap_or_else(|error| {
                note("could not be recorded", &error);
                None
            }),
            seen: None,
        }
    }

    /// Whether this wait is in a deadlock in which it began last, and so is the one to end. The
    /// caller looks for mail once more before it does: a message always wins.
    pub(crate) fn is_to_end_a_deadlock(&mut self) -> bool {
        let Some(row) = &self.row else {
            return false;
        };
        let found = row.look();
        self.unavailable = found.is_err();
        self.seen = found.unwrap_or_else(|error| {
            note("could not be compared", &error);
            None
        });
        let is_newest = self
            .seen
            .as_ref()
            .is_some_and(|cycle| cycle.newest_wait.as_ref() == Some(&row.row.wait_id));
        #[cfg(test)]
        if is_newest {
            tests::at_verdict();
        }
        is_newest
    }

    /// Ends the wait and adds to its answer what there is to say.
    pub(crate) fn answer(&mut self, mut response: Value, end: WaitEnd) -> Value {
        let (row, seen) = (self.row.take(), self.seen.take());
        match end {
            WaitEnd::Mail => drop(row),
            WaitEnd::Deadlock => {
                if let Some(cycle) = &seen {
                    if let Some(row) = &row {
                        row.tell_the_others(cycle);
                    }
                    let advice = advice_for_the_last(&cycle.steps);
                    response["deadlock"] = told_value(&Told::of(cycle), &advice);
                }
            }
            WaitEnd::TimedOut => {
                let told = row.and_then(WaitRowGuard::time_out);
                if let Some(told) = told.or_else(|| seen.as_ref().map(Told::of)) {
                    let advice = format!(
                        "You and these agents waited only for each other. {} began to wait last, so \
                         it is the one to end this, and nothing this wait was for has come yet. \
                         Before you wait again, answer whoever waits for you.",
                        told.cycle.first().map_or("One of them", |step| step.peer.as_str())
                    );
                    response["deadlock"] = told_value(&told, &advice);
                }
            }
        }
        if self.unavailable {
            response["wait_graph"] = json!("unavailable");
        }
        response
    }
}

fn note(what: &str, error: &CommandError) {
    log::debug!(target: "wait_graph", "a wait {what}: {}", error.message());
}

fn told_value(told: &Told, advice: &str) -> Value {
    let mut value = json!({ "cycle": told.cycle, "advice": advice });
    if told.truncated {
        value["truncated"] = json!(true);
    }
    value
}

/// Waylode's own words, which agents are told to follow: it names the peer and nothing else that
/// another agent chose. The thread or message it waits for is in `cycle`.
fn advice_for_the_last(steps: &[Step]) -> String {
    let (Some(first), Some(last)) = (steps.first(), steps.last()) else {
        return String::new();
    };
    if first.peer == first.waits_on {
        return "This wait is for a message from yourself, which never comes to your own inbox. \
                Name another agent, or go on with your work."
            .to_string();
    }
    format!(
        "These agents wait only for each other, so no answer comes while all of them wait. You \
         began to wait last, so it is yours to end: write to {} now, which waits for a message from \
         you. Send what you have, say that you cannot, or withdraw your own ask and go on without \
         it. Waiting again first ends the same way.",
        last.peer
    )
}

/// The row of a running wait, as it was written.
struct WaitRowGuard {
    row: WaitRow,
    lanes_dir: PathBuf,
    waits_dir: PathBuf,
    /// The row stays, as a recent one.
    keep: bool,
}

fn register(request: &WaitRequest<'_>) -> Result<Option<WaitRowGuard>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(request.repo_path)?;
    // Other agents are shown these, so they are held to what a name on the bus is held to.
    let shown = |label: &str, value: Option<&str>, max_len: usize| {
        value
            .filter(|s| !s.trim().is_empty())
            .map(|s| identity::identity_token(label, s, max_len))
            .transpose()
    };
    let from_peer = shown("from_peer", request.from_peer, 128)?;
    let thread_key = shown("thread_key", request.thread_key, 80)?;
    let reply_to = shown("reply_to", request.reply_to, 64)?;
    let waits_on = counterparts(&lanes_dir, request)?;
    if waits_on.is_empty() {
        return Ok(None);
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let waits_dir = waits_dir_beside(&lanes_dir)?;
    let pid = std::process::id();
    let now = now_epoch_ms();
    let stamp = crate::workbench::process_birth::stamp(pid);
    let mut row = WaitRow {
        wait_id: format!("{pid}-{now}-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
        peer_id: request.peer_id.to_string(),
        session_id: request
            .session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        waits_on,
        from_peer,
        thread_key,
        reply_to,
        seen_seq: request.seen_seq,
        started_at_ms: now,
        until_ms: now
            .saturating_add(u64::try_from(request.remaining.as_millis()).unwrap_or(u64::MAX)),
        pid,
        start_ns: stamp.as_ref().map(|s| s.start_ns),
        identity: stamp.map(|s| s.identity),
        finished_at_ms: None,
        told: None,
    };
    change_waits(&waits_dir, LOCK_WAIT, |rows| {
        *rows = current(std::mem::take(rows), now_epoch_ms());
        // It waits again, so what it did a moment ago says nothing more.
        rows.retain(|old| old.is_running() || old.peer_id != row.peer_id);
        while rows.len() >= MAX_WAIT_ROWS {
            let oldest_ended = (0..rows.len())
                .filter(|&i| !rows[i].is_running())
                .min_by_key(|&i| rows[i].finished_at_ms);
            let Some(at) = oldest_ended else {
                return Err(format!("{MAX_WAIT_ROWS} waits are already running").into());
            };
            rows.remove(at);
        }
        if let Some(last) = rows.iter().map(|old| old.started_at_ms).max() {
            row.started_at_ms = now.max(last.saturating_add(1));
        }
        rows.push(row.clone());
        Ok(())
    })?;
    Ok(Some(WaitRowGuard {
        row,
        lanes_dir,
        waits_dir,
        keep: false,
    }))
}

impl WaitRowGuard {
    /// The deadlock this wait is in now.
    fn look(&self) -> Result<Option<Cycle>, CommandError> {
        let now = now_epoch_ms();
        let rows = current(read_waits(&self.waits_dir)?.waits, now);
        let Some(own) = rows.iter().find(|row| row.wait_id == self.row.wait_id) else {
            return Ok(None);
        };
        let peers: PeersState =
            read_json_bounded(&self.lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
        let held = |messages: &[AgentBusMessage]| {
            let mut built = Builder::new(&peers.peers, now);
            built.waits(&rows, messages);
            let me = built.peer_id(&own.peer_id);
            let mut found = built.graph.deadlocks();
            found.retain(|cycle| cycle.agents.contains(&me));
            found.pop()
        };
        if held(&[]).is_none() {
            return Ok(None);
        }
        // Read after the rows: whoever wrote to one of them and then began to wait has its message
        // here, even while the waiter has not looked yet.
        let messages = read_messages_readonly(&self.lanes_dir.join(MESSAGES_FILE))?.messages;
        Ok(held(&messages))
    }

    /// Leaves the deadlock on the rows of the other agents in it, for the answers of their waits.
    fn tell_the_others(&self, cycle: &Cycle) {
        let told = Told::of(cycle);
        let done = change_waits(&self.waits_dir, LOCK_WAIT, |rows| {
            for row in rows.iter_mut() {
                if row.wait_id != self.row.wait_id
                    && row.is_running()
                    && cycle.agents.contains(&row.peer_id)
                {
                    row.told = Some(told.clone());
                }
            }
            Ok(())
        });
        if let Err(error) = done {
            note("could not tell the others", &error);
        }
    }

    /// Ends the wait and keeps its row as a recent one. The deadlock it was told of, if any.
    fn time_out(mut self) -> Option<Told> {
        let own = self.row.clone();
        let kept = change_waits(&self.waits_dir, REMOVE_LOCK_WAIT, |rows| {
            let at = rows.iter().position(|row| row.wait_id == own.wait_id);
            // Its time is over, so another wait may have dropped the row already.
            let mut row = at.map_or(own, |at| rows.remove(at));
            let told = row.told.take();
            row.finished_at_ms = Some(now_epoch_ms());
            if rows.len() < MAX_WAIT_ROWS {
                rows.push(row);
            }
            Ok(told)
        });
        self.keep = kept.is_ok();
        kept.unwrap_or_else(|error| {
            note("could not be kept as a recent one", &error);
            None
        })
    }
}

impl Drop for WaitRowGuard {
    fn drop(&mut self) {
        if self.keep {
            return;
        }
        let removed = change_waits(&self.waits_dir, REMOVE_LOCK_WAIT, |rows| {
            rows.retain(|row| row.wait_id != self.row.wait_id);
            Ok(())
        });
        if let Err(error) = removed {
            note("left its row behind until its time is over", &error);
        }
    }
}

/// The names `request` waits for, any one of which can end it. Empty when it is for nobody in
/// particular, or when a person could end it.
///
/// A wait without `from_peer` is for whoever the reader's open ask on that thread went to, or else
/// for the one other agent on the thread. Somebody else may write there too, but nobody else is
/// asked to. A thread on which the reader wrote to everyone is for nobody in particular. A wait for
/// a reply to one message is also for whoever that message went to, or came from.
fn counterparts(lanes_dir: &Path, request: &WaitRequest<'_>) -> Result<Vec<String>, CommandError> {
    let given = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let names = if let Some(from) = given(request.from_peer) {
        vec![from]
    } else {
        let (reply_to, thread) = (given(request.reply_to), given(request.thread_key));
        if reply_to.is_none() && thread.is_none() {
            return Ok(Vec::new());
        }
        let messages = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?.messages;
        let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
        let parent = match &reply_to {
            Some(id) => match message_index_by_id(&messages, id) {
                Some(at) => Some(&messages[at]),
                None => return Ok(Vec::new()),
            },
            None => None,
        };
        let Some(thread) = parent.map(thread_of).or(thread) else {
            return Ok(Vec::new());
        };
        let rows: Vec<&AgentBusMessage> = messages
            .iter()
            .filter(|m| m.kind != DELIVERY_NOTICE_KIND && thread_of(m) == thread)
            .collect();
        let Some(mut names) = on_thread(&rows, &peers.peers, request.peer_id) else {
            return Ok(Vec::new());
        };
        let other = parent.and_then(|m| other_party(m, &peers.peers, request.peer_id));
        if let Some(other) = other {
            if !names.iter().any(|n| known_as(&peers.peers, n) == other) {
                names.push(other);
            }
        }
        names
    };
    let trackable = names.len() <= MAX_WAIT_TARGETS && !names.iter().any(|n| is_no_agent(n));
    Ok(if trackable { names } else { Vec::new() })
}

/// The peer id of whoever `name` is, or the name itself when that is not known.
fn known_as(peers: &[PeerRecord], name: &str) -> String {
    identity::peer_named(peers, name).map_or_else(|| name.trim().to_string(), |p| p.peer_id.clone())
}

/// Whom `message` went to when the reader sent it, or else who sent it. Nobody when that is the
/// reader itself.
fn other_party(message: &AgentBusMessage, peers: &[PeerRecord], reader: &str) -> Option<String> {
    let other = if acts_for(peers, &message.from_agent, reader) {
        message.to_agent.as_deref()?
    } else {
        message.from_agent.as_str()
    };
    let other = known_as(peers, other);
    (other != known_as(peers, reader)).then_some(other)
}

fn on_thread(rows: &[&AgentBusMessage], peers: &[PeerRecord], reader: &str) -> Option<Vec<String>> {
    // Everyone got it, and any of them may still write here, whoever did so already.
    if rows
        .iter()
        .any(|m| m.to_agent.is_none() && acts_for(peers, &m.from_agent, reader))
    {
        return None;
    }
    let asked: Vec<&AgentBusMessage> = open_asks(rows.iter().copied())
        .into_iter()
        .filter(|ask| is_sender(peers, &ask.from_agent, reader))
        .collect();
    if !asked.is_empty() {
        return asked.into_iter().map(|ask| ask.to_agent.clone()).collect();
    }
    let others: BTreeSet<String> = rows
        .iter()
        .flat_map(|m| std::iter::once(&m.from_agent).chain(&m.to_agent))
        .filter(|name| !acts_for(peers, name, reader))
        .map(|name| known_as(peers, name))
        .collect();
    (others.len() == 1).then(|| others.into_iter().collect())
}

/// Whether `name` is a person, the app itself or a group: no agent that could be waiting.
fn is_no_agent(name: &str) -> bool {
    is_reserved_person_name(name)
        || is_reserved_steward_name(name)
        || is_reserved_gitpulse_name(name)
        || is_group_selector(name)
        || split_groups::is_split_selector(name)
}

/* ── From records to a graph ──────────────────────────────────────────────── */

/// Who a name on a record is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Who {
    Peer(String),
    /// Registered, and its session is over.
    Ended(String),
    /// It cannot be said which agent of this clone that is: a word for the kind, and why.
    Unclear(&'static str, String),
    NoAgent,
}

/// Something the graph leaves out.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct Gap {
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    detail: String,
}

/// An agent that needs something of one whose session is over.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct OnEnded {
    peer: String,
    waits_on: String,
    kind: Kind,
    because: String,
}

struct Builder<'a> {
    peers: &'a [PeerRecord],
    now_ms: u64,
    known: HashMap<String, Who>,
    graph: Graph,
    waiting: Vec<Value>,
    on_ended: BTreeSet<OnEnded>,
    gaps: BTreeSet<Gap>,
}

impl<'a> Builder<'a> {
    fn new(peers: &'a [PeerRecord], now_ms: u64) -> Self {
        Self {
            peers,
            now_ms,
            known: HashMap::new(),
            graph: Graph::default(),
            waiting: Vec::new(),
            on_ended: BTreeSet::new(),
            gaps: BTreeSet::new(),
        }
    }

    /// Who `name` is. A word that several running agents answer to is none of them: a wait for it
    /// ends when any of them writes, and the record does not say which one it was meant for.
    fn who(&mut self, name: &str) -> Who {
        let name = name.trim();
        if let Some(known) = self.known.get(name) {
            return known.clone();
        }
        let who = if is_no_agent(name) {
            Who::NoAgent
        } else if name.to_ascii_lowercase().starts_with(remote::REMOTE_PREFIX) {
            Who::Unclear(
                "remote_peer",
                "an agent of another host; whether it waits is not known here".into(),
            )
        } else {
            let holders: Vec<&PeerRecord> = self
                .peers
                .iter()
                .filter(|p| answers_to_name(p, name) || p.role.as_deref() == Some(name))
                .collect();
            let there: Vec<&PeerRecord> = holders
                .iter()
                .copied()
                .filter(|p| !peer_has_ended(self.peers, p))
                .collect();
            match (there.as_slice(), holders.first()) {
                ([one], _) => Who::Peer(one.peer_id.clone()),
                ([], Some(ended)) => Who::Ended(ended.peer_id.clone()),
                ([], None) => Who::Unclear(
                    "unregistered",
                    "no agent of this clone is registered under this name".into(),
                ),
                (several, _) => Who::Unclear(
                    "ambiguous_role",
                    format!("{} agents answer to this name", several.len()),
                ),
            }
        };
        self.known.insert(name.to_string(), who.clone());
        who
    }

    /// The id of an agent that waits. One whose record is gone keeps the id it had.
    fn peer_id(&mut self, name: &str) -> String {
        match self.who(name) {
            Who::Peer(id) | Who::Ended(id) => id,
            Who::Unclear(..) | Who::NoAgent => name.trim().to_string(),
        }
    }

    fn gap(&mut self, kind: &'static str, name: &str, detail: String) {
        self.gaps.insert(Gap {
            kind,
            name: Some(name.trim().to_string()),
            detail,
        });
    }

    /// Adds that `from` needs something of whoever `to` is. Whether that is an agent that is there.
    fn needs(&mut self, from: &str, to: &str, edge: Edge) -> bool {
        match self.who(to) {
            Who::Peer(id) => {
                self.graph.edges.insert(Edge {
                    from: from.to_string(),
                    to: id,
                    ..edge
                });
                return true;
            }
            Who::Ended(id) => {
                self.on_ended.insert(OnEnded {
                    peer: from.to_string(),
                    waits_on: id,
                    kind: edge.kind,
                    because: edge.because,
                });
            }
            Who::Unclear(kind, detail) => self.gap(kind, to, detail),
            Who::NoAgent => {}
        }
        false
    }

    fn waits(&mut self, rows: &[WaitRow], messages: &[AgentBusMessage]) {
        let running: BTreeSet<String> = rows
            .iter()
            .filter(|row| row.is_running())
            .map(|row| self.peer_id(&row.peer_id))
            .collect();
        for row in rows {
            let me = self.peer_id(&row.peer_id);
            if !row.is_running() && running.contains(&me) {
                continue;
            }
            let mut way_out = row.is_running() && self.is_being_released(row, &me, messages);
            for name in &row.waits_on {
                let edge = Edge {
                    from: String::new(),
                    to: String::new(),
                    kind: Kind::Wait,
                    because: row.because(),
                    parked: row.is_running(),
                    any_of: (row.waits_on.len() > 1).then(|| row.wait_id.clone()),
                };
                way_out |= !self.needs(&me, name, edge);
            }
            let node = self.graph.nodes.entry(me.clone()).or_default();
            if row.is_running() {
                let began = Some((row.started_at_ms, row.wait_id.clone()));
                node.parked = node.parked.take().max(began);
                node.way_out |= way_out;
            }
            self.waiting.push(json!({
                "peer": me,
                "waits_on": row.waits_on,
                "because": row.because(),
                "state": if row.is_running() { "waiting" } else { "recent" },
                "started_at_ms": row.started_at_ms,
                "until_ms": row.until_ms,
            }));
        }
    }

    /// Whether a message that may end this wait has come since the waiter last looked.
    fn is_being_released(&mut self, row: &WaitRow, me: &str, messages: &[AgentBusMessage]) -> bool {
        let fresh = |m: &&AgentBusMessage| {
            m.seq > row.seen_seq && self.now_ms.saturating_sub(m.created_at_ms) < RELEASE_MS
        };
        let fresh: Vec<&AgentBusMessage> = messages.iter().filter(fresh).collect();
        fresh.into_iter().any(|m| {
            let to_me = match m.to_agent.as_deref().map(|to| self.who(to)) {
                Some(Who::Peer(id) | Who::Ended(id)) => id == me,
                Some(Who::NoAgent) => false,
                // For everyone, or for a name this agent may be one of.
                Some(Who::Unclear(..)) | None => true,
            };
            let from = self.who(&m.from_agent);
            to_me
                && from != Who::Peer(me.to_string())
                && (row.from_peer.is_none()
                    || row.waits_on.iter().any(|name| self.who(name) == from))
        })
    }

    fn asks(&mut self, messages: &[AgentBusMessage]) {
        let mut threads: BTreeMap<String, Vec<&AgentBusMessage>> = BTreeMap::new();
        for message in messages {
            threads.entry(thread_of(message)).or_default().push(message);
        }
        for (thread, rows) in threads {
            let open = open_asks(rows.into_iter());
            for ask in &open {
                let Some(to) = ask.to_agent.as_deref() else {
                    continue;
                };
                let copies = open
                    .iter()
                    .filter(|copy| one_send(copy.send_id.as_deref(), ask.send_id.as_deref()))
                    .count();
                let any_of = ask.send_id.as_deref().filter(|_| copies > 1);
                let any_of = any_of.map(|id| format!("ask:{}", send_group(id)));
                let because = format!("asked on thread {thread} and has no answer");
                self.owed(&ask.from_agent, to, Kind::Ask, because, any_of);
            }
        }
    }

    fn handoffs(&mut self, handoffs: &[AgentWorkHandoff]) {
        for handoff in handoffs {
            if !handoff.status.is_open() || handoff.has_lapsed(self.now_ms) {
                continue;
            }
            let (id, status) = (&handoff.handoff_id, handoff.status.as_str());
            if handoff.status == HandoffStatus::Blocked {
                let because = format!("reported handoff {id} as blocked");
                let (from, to) = (&handoff.to_peer, &handoff.from_peer);
                self.owed(from, to, Kind::Handoff, because, None);
            } else {
                let because = format!("handed over work in handoff {id}, which is {status}");
                let (from, to) = (&handoff.from_peer, &handoff.to_peer);
                self.owed(from, to, Kind::Handoff, because, None);
            }
        }
    }

    /// An open ask or handoff. One of an agent whose session is over holds nobody.
    fn owed(&mut self, from: &str, to: &str, kind: Kind, because: String, any_of: Option<String>) {
        match self.who(from) {
            Who::Peer(id) => {
                let edge = Edge {
                    from: String::new(),
                    to: String::new(),
                    kind,
                    because,
                    parked: false,
                    any_of,
                };
                self.needs(&id, to, edge);
            }
            Who::Unclear(kind, detail) => self.gap(kind, from, detail),
            Who::Ended(_) | Who::NoAgent => {}
        }
    }

    /// Claims of two agents of `cycles` on the same file. They are no reason to wait, since a claim
    /// refuses nobody, but they may be what the agents are waiting to settle.
    fn contended(&mut self, lanes: Vec<AgentLaneClaim>, cycles: &[Cycle]) -> Vec<ClaimConflict> {
        let involved: BTreeSet<&str> = cycles
            .iter()
            .flat_map(|cycle| cycle.agents.iter().map(String::as_str))
            .collect();
        let now = self.now_ms;
        let lanes: Vec<AgentLaneClaim> = lanes
            .into_iter()
            .filter(|lane| lane.expires_at_ms.is_none_or(|at| at > now))
            .filter_map(|mut lane| match self.who(&lane.agent_id) {
                Who::Peer(id) if involved.contains(id.as_str()) => {
                    lane.agent_id = id;
                    Some(lane)
                }
                _ => None,
            })
            .collect();
        compute_claim_conflicts(&lanes)
    }
}

/* ── The whole graph, for a reader ────────────────────────────────────────── */

/// The first `cap` of `list`, and whether that left any out.
fn cut<T>(mut list: Vec<T>, cap: usize) -> (Vec<T>, bool) {
    let more = list.len() > cap;
    list.truncate(cap);
    (list, more)
}

/// [`cut`] that remembers in `truncated` that it left something out.
fn shown<T>(list: Vec<T>, cap: usize, truncated: &mut bool) -> Vec<T> {
    let (list, more) = cut(list, cap);
    *truncated |= more;
    list
}

fn cycle_value(cycle: &Cycle, contended: &[ClaimConflict], truncated: &mut bool) -> Value {
    let claims: Vec<Value> = contended
        .iter()
        .filter(|c| cycle.agents.contains(&c.agent_a) && cycle.agents.contains(&c.agent_b))
        .map(|c| {
            let files = shown(c.overlapping_files.clone(), MAX_SHOWN_CLAIMS, truncated);
            json!({ "agents": [c.agent_a, c.agent_b], "files": files })
        })
        .collect();
    json!({
        "agents": shown(cycle.agents.clone(), MAX_SHOWN_STEPS, truncated),
        "cycle": shown(cycle.steps.clone(), MAX_SHOWN_STEPS, truncated),
        "contended_claims": shown(claims, MAX_SHOWN_CLAIMS, truncated),
    })
}

/// Why a cycle is not a deadlock.
fn why_potential(graph: &Graph, cycle: &Cycle) -> String {
    let parked = |name: &String| graph.nodes.get(name).is_some_and(|n| n.parked.is_some());
    match cycle.agents.iter().find(|name| !parked(name)) {
        Some(name) => format!("{name} is not waiting right now"),
        None => {
            "one of them can still be released by somebody else, or by a message that just came"
                .to_string()
        }
    }
}

/// Who waits for whom in this clone: running waits, open asks and open handoffs, and the circles
/// they make. Reads only. `ok` is false when a file it is built from could not be read, which
/// `gaps` then names.
pub(crate) fn handle_wait_graph(repo_path: &str) -> Result<Value, String> {
    wait_graph(repo_path).map_err(CommandError::into_message)
}

fn wait_graph(repo_path: &str) -> Result<Value, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)?;
    let mut unread: Vec<Gap> = Vec::new();
    let mut missing = |kind: &'static str, error: &CommandError| {
        unread.push(Gap {
            kind,
            name: None,
            detail: error.message().to_string(),
        });
    };
    let now = now_epoch_ms();
    // Before the bus, so that a message that ends one of these waits is seen with it.
    let waits = read_waits(&waits_dir_beside(&lanes_dir)?).unwrap_or_else(|error| {
        missing("waits_unreadable", &error);
        WaitsState::default()
    });
    let rows = current(waits.waits, now);
    // One moment of all four. Each can fail alone.
    let (peers, messages, handoffs, claims) = with_bus_lock(&lanes_dir, false, || {
        Ok((
            read_json_bounded::<PeersState>(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP),
            read_messages_readonly(&lanes_dir.join(MESSAGES_FILE)),
            read_json_bounded::<HandoffsState>(&lanes_dir.join(HANDOFFS_FILE), STATE_FILE_CAP),
            read_json_bounded::<ClaimsState>(&lanes_dir.join(CLAIMS_FILE), STATE_FILE_CAP),
        ))
    })?;
    let messages = messages.unwrap_or_else(|error| {
        missing("messages_unreadable", &error);
        MessagesState::default()
    });
    let handoffs = handoffs.unwrap_or_else(|error| {
        missing("handoffs_unreadable", &error);
        HandoffsState::default()
    });
    let claims = claims.unwrap_or_else(|error| {
        missing("claims_unreadable", &error);
        ClaimsState::default()
    });
    let has_peers = peers.is_ok();
    let peers = peers.unwrap_or_else(|error| {
        missing("peers_unreadable", &error);
        PeersState::default()
    });
    let ok = unread.is_empty();

    let mut built = Builder::new(&peers.peers, now);
    // Without the peers no name is anybody, and every one of them would be called unregistered.
    if has_peers {
        built.waits(&rows, &messages.messages);
        built.asks(&messages.messages);
        built.handoffs(&handoffs.handoffs);
    }
    for id in handoffs.unread.iter().filter_map(unread_handoff_id) {
        let detail = "a handoff another Waylode version wrote and this one cannot read";
        built.gap("handoff_unreadable", id, detail.to_string());
    }
    let deadlocks = built.graph.deadlocks();
    let potential = built.graph.potential(&deadlocks);
    let all: Vec<Cycle> = deadlocks.iter().chain(&potential).cloned().collect();
    let contended = built.contended(claims.lanes, &all);

    let gaps: Vec<Gap> = unread.into_iter().chain(built.gaps).collect();
    let totals = json!({
        "waiting": built.waiting.len(),
        "edges": built.graph.edges.len(),
        "deadlocks": deadlocks.len(),
        "potential": potential.len(),
        "waiting_on_ended": built.on_ended.len(),
        "gaps": gaps.len(),
    });
    let mut truncated = false;
    let deadlocks: Vec<Value> = shown(deadlocks, MAX_SHOWN_CYCLES, &mut truncated)
        .iter()
        .map(|cycle| {
            let mut value = cycle_value(cycle, &contended, &mut truncated);
            value["began_last"] = json!(cycle.steps.first().map(|step| &step.peer));
            value
        })
        .collect();
    let potential: Vec<Value> = shown(potential, MAX_SHOWN_CYCLES, &mut truncated)
        .iter()
        .map(|cycle| {
            let mut value = cycle_value(cycle, &contended, &mut truncated);
            value["why_not_deadlock"] = json!(why_potential(&built.graph, cycle));
            value
        })
        .collect();
    let edges = built.graph.edges.iter().map(|edge| {
        let mut value = json!({
            "from": edge.from,
            "to": edge.to,
            "kind": edge.kind.as_str(),
            "because": edge.because,
            "parked": edge.parked,
        });
        if let Some(group) = &edge.any_of {
            value["any_of"] = json!(group);
        }
        value
    });
    let ended = built.on_ended.iter().map(|on| {
        json!({
            "peer": on.peer,
            "waits_on": on.waits_on,
            "kind": on.kind.as_str(),
            "because": on.because,
        })
    });
    Ok(json!({
        "ok": ok,
        "repo_path": repo_path,
        "waiting": shown(built.waiting, MAX_SHOWN_WAITS, &mut truncated),
        "edges": shown(edges.collect(), MAX_SHOWN_EDGES, &mut truncated),
        "deadlocks": deadlocks,
        "potential": potential,
        "waiting_on_ended": shown(ended.collect(), MAX_SHOWN_ENDED, &mut truncated),
        "gaps": shown(gaps, MAX_SHOWN_GAPS, &mut truncated),
        "totals": totals,
        "truncated": truncated,
    }))
}

#[cfg(test)]
mod tests;
