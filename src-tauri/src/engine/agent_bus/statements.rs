// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Statements: what an agent says is so in a handoff or a result, and who checked it.
//!
//! - Each starts unverified, whoever wrote it and whatever its words are. Only [`review`] by
//!   another, proven session changes that, and no check is made here of whether one is true.
//! - A statement is derived only from ones that are already stored, and its id is given when it is
//!   stored, so it can name neither itself nor a later one. The file can be edited by hand all the
//!   same, so every walk remembers where it was.
//! - A refutation is taken back only by the session that gave it. Anybody else has to verify the
//!   statement with evidence, and who built on it may not do that either.
//! - What rests on a refuted statement is tainted. That is worked out on every look and never
//!   stored: a verdict that changes back clears it.
//! - They have a file of their own, because a handoff's record and its rows are dropped long before
//!   what was built on them is done. A file that cannot be read is never replaced.

use super::identity::{has_unseen_character, peer_named, peer_of_its_own_name};
use super::{
    authority, authorize_handoff_actor, find_peer_for_selector, is_sender, lanes_dir_for_repo,
    now_epoch_ms, post_message_locked, read_json_bounded, with_bus_lock, write_durable_atomic_0600,
    AgentBusMessage, AgentWorkHandoff, HandoffActor, HandoffStatus, HandoffsState, MessageLabels,
    MessageOrigin, PeerRecord, PeersState, DEFAULT_MAX_HOPS, DELIVERY_NOTICE_SENDER, HANDOFFS_FILE,
    PEERS_FILE, STATE_FILE_CAP,
};
use crate::ipc_error::CommandError;
use crate::trace::links::{Link, LinkKind};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

const STATEMENTS_FILE: &str = "statements.json";
/// The version this build writes and the newest it reads.
const STATEMENTS_VERSION: u32 = 1;
/// Most statements the file holds.
const MAX_STATEMENTS: usize = 1024;
/// Most statements one handoff or result carries.
pub const MAX_PER_POST: usize = 16;
pub const MAX_TEXT_BYTES: usize = 512;
pub const MAX_EVIDENCE_BYTES: usize = 512;
/// Most statements one is derived from.
pub const MAX_DERIVED_FROM: usize = 8;
/// Longest id of a statement: a handoff's id, a dot, a letter and a number.
pub const MAX_ID_BYTES: usize = 96;
/// Most peers told of one review, and most entries of a list that names statements or peers.
pub(crate) const MAX_NAMED: usize = 32;
/// Most refuted statements named behind one tainted statement.
const MAX_TAINTED_BY: usize = 16;
/// Most ids a notice names. The list tool has the rest.
const MAX_IDS_IN_NOTICE: usize = 8;

/// Whether somebody checked a statement, and what they found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    Unverified,
    Verified,
    Refuted,
}

impl Verdict {
    pub(crate) const NAMES: [&'static str; 3] = ["unverified", "verified", "refuted"];

    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "unverified" => Some(Self::Unverified),
            "verified" => Some(Self::Verified),
            "refuted" => Some(Self::Refuted),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::Verified => "verified",
            Self::Refuted => "refuted",
        }
    }
}

/// Which end of a handoff made a statement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Side {
    Offer,
    Result,
}

impl Side {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Offer => "offer",
            Self::Result => "result",
        }
    }

    fn letter(self) -> char {
        match self {
            Self::Offer => 'o',
            Self::Result => 'r',
        }
    }
}

/// A statement as an agent gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewStatement {
    pub text: String,
    pub evidence: Option<String>,
    /// Ids of the statements it was derived from.
    pub derived_from: Vec<String>,
}

/// The statements of one post, and what is proven of who makes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewStatements {
    pub list: Vec<NewStatement>,
    /// The provider session the author provably holds.
    pub by_session: Option<String>,
    /// The author's own process: its pid and when it started.
    pub by_process: Option<String>,
}

/// A statement as a handoff or a result carries it to its reader. Its status is the one it had
/// when it was sent; the stored one is what counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvelopeStatement {
    pub id: String,
    pub status: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived_from: Vec<String>,
}

/// A stored statement.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Statement {
    /// `<handoff_id>.o<n>` in an offer, `<handoff_id>.r<n>` in a result.
    pub id: String,
    pub handoff_id: String,
    #[serde(default)]
    pub side: String,
    pub by_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by_process: Option<String>,
    /// Who it was sent to. A handoff's record may be gone when this is asked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_peer: Option<String>,
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evidence: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived_from: Vec<String>,
    /// As it is in the file. [`Statement::verdict`] reads it.
    #[serde(default)]
    status: String,
    /// The last reviewer, also of a verdict that was taken back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed_session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review_evidence: Option<String>,
    #[serde(default)]
    at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reviewed_at_ms: Option<u64>,
    /// Fields of a newer build, written back as they were.
    #[serde(flatten)]
    other: Map<String, Value>,
}

impl Statement {
    /// A word this build does not know is no check it can vouch for.
    pub(crate) fn verdict(&self) -> Verdict {
        Verdict::parse(&self.status).unwrap_or(Verdict::Unverified)
    }
}

fn version_one() -> u32 {
    STATEMENTS_VERSION
}

#[derive(Debug, Serialize, Deserialize)]
struct StatementsState {
    #[serde(default = "version_one")]
    version: u32,
    statements: Vec<Statement>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

impl Default for StatementsState {
    fn default() -> Self {
        Self {
            version: STATEMENTS_VERSION,
            statements: Vec::new(),
            other: Map::new(),
        }
    }
}

// ── what is given ────────────────────────────────────────────────────────────────────

fn line(what: &str, raw: &str, max: usize) -> Result<String, String> {
    let text = raw.trim();
    let why = if text.is_empty() {
        "is empty".to_string()
    } else if text.len() > max {
        format!("is longer than {max} bytes")
    } else if has_unseen_character(text) {
        "has a line break, a control character or a hidden one".to_string()
    } else {
        return Ok(text.to_string());
    };
    Err(format!(
        "statement_invalid: the {what} of a statement {why}"
    ))
}

/// `list` in the form it is sent and stored in, with the ids from number `first` on. Everything
/// but whether the sources exist is checked.
pub(crate) fn numbered(
    handoff_id: &str,
    side: Side,
    first: u64,
    list: &[NewStatement],
) -> Result<Vec<EnvelopeStatement>, String> {
    if list.len() > MAX_PER_POST {
        return Err(format!(
            "statement_invalid: a handoff or a result carries at most {MAX_PER_POST} statements"
        ));
    }
    let mut out = Vec::new();
    for (new, n) in list.iter().zip(first..) {
        let mut derived_from: Vec<String> = Vec::new();
        for raw in &new.derived_from {
            let source = Link::new(LinkKind::Statement, raw.trim())
                .ok_or("statement_invalid: an id in derived_from is not one of a statement")?;
            if !derived_from.contains(&source.id) {
                derived_from.push(source.id);
            }
        }
        if derived_from.len() > MAX_DERIVED_FROM {
            return Err(format!(
                "statement_invalid: a statement is derived from at most {MAX_DERIVED_FROM} others"
            ));
        }
        let evidence = new.evidence.as_deref().filter(|e| !e.trim().is_empty());
        out.push(EnvelopeStatement {
            id: format!("{handoff_id}.{}{n}", side.letter()),
            status: Verdict::Unverified.as_str().to_string(),
            text: line("text", &new.text, MAX_TEXT_BYTES)?,
            evidence: evidence
                .map(|e| line("evidence", e, MAX_EVIDENCE_BYTES))
                .transpose()?,
            derived_from,
        });
    }
    Ok(out)
}

// ── the file ─────────────────────────────────────────────────────────────────────────

/// Reads the file without the bus lock too: a writer replaces it whole. One that breaks the limits
/// every write keeps was damaged or changed by hand, and is refused like one that is no JSON.
fn read(lanes_dir: &Path) -> Result<StatementsState, CommandError> {
    let path = lanes_dir.join(STATEMENTS_FILE);
    let state: StatementsState = read_json_bounded(&path, STATE_FILE_CAP)?;
    if state.version > STATEMENTS_VERSION {
        return Err(CommandError::from(format!(
            "the statements in {} were written by a newer Waylode (version {}); update Waylode",
            path.display(),
            state.version
        )));
    }
    let mut ids = HashSet::new();
    let sound = state.statements.len() <= MAX_STATEMENTS
        && state.statements.iter().all(|s| {
            Link::new(LinkKind::Statement, &s.id).is_some()
                && s.derived_from.len() <= MAX_DERIVED_FROM
                && ids.insert(s.id.as_str())
        });
    if !sound {
        return Err(CommandError::from(format!(
            "corrupt statements in {}: an id is there twice or unusable, or a list is longer than Waylode writes it. Move the file away to start a new one",
            path.display()
        )));
    }
    Ok(state)
}

/// Makes `state` fit its bounds and returns its bytes. The oldest statements go first, and only
/// those of a handoff that is not `open` that no other statement was derived from: what rests on a
/// statement must not lose it.
fn fit(state: &mut StatementsState, open: &dyn Fn(&str) -> bool) -> Result<Vec<u8>, CommandError> {
    loop {
        let bytes = serde_json::to_vec(state)
            .map_err(|e| CommandError::from(format!("cannot serialize statements: {e}")))?;
        let mut rows_over = state.statements.len().saturating_sub(MAX_STATEMENTS);
        let mut bytes_over = (bytes.len() as u64).saturating_sub(STATE_FILE_CAP);
        if rows_over == 0 && bytes_over == 0 {
            return Ok(bytes);
        }
        while rows_over > 0 || bytes_over > 0 {
            let sources: HashSet<&str> = state
                .statements
                .iter()
                .flat_map(|s| s.derived_from.iter().map(String::as_str))
                .collect();
            let oldest = state
                .statements
                .iter()
                .enumerate()
                .filter(|(_, s)| !open(&s.handoff_id) && !sources.contains(s.id.as_str()))
                .min_by_key(|(_, s)| s.at_ms)
                .map(|(i, _)| i);
            let Some(i) = oldest else {
                return Err(CommandError::from(format!(
                    "statements_full: there is room for {MAX_STATEMENTS} statements, and each of those there belongs to an open handoff or has others derived from it; end handoffs that are done, or send without statements"
                )));
            };
            let gone = state.statements.remove(i);
            let freed = serde_json::to_vec(&gone).map_or(0, |row| row.len() as u64);
            rows_over = rows_over.saturating_sub(1);
            bytes_over = bytes_over.saturating_sub(freed);
        }
    }
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), CommandError> {
    write_durable_atomic_0600(path, bytes)
        .map_err(|e| CommandError::from(format!("cannot write {}: {e}", path.display())))
}

/// Whether the handoff `id` still goes on, as far as its record says. One without a record has
/// ended, or is a kickoff, which never had one.
fn is_open(handoffs: &HandoffsState, id: &str) -> bool {
    handoffs.has_unread(id)
        || handoffs
            .handoffs
            .iter()
            .any(|h| h.handoff_id == id && h.status.is_open())
}

/// Statements that are ready to be stored. Nothing is written yet.
pub(super) struct Planned {
    path: PathBuf,
    bytes: Vec<u8>,
    added: Vec<Statement>,
    /// What the message that carries them says of them.
    pub(super) sent: Vec<EnvelopeStatement>,
}

/// Works out how the file looks with the statements of one post added. Call it under the bus lock.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan(
    lanes_dir: &Path,
    handoffs: &HandoffsState,
    handoff_id: &str,
    side: Side,
    by_peer: &str,
    to_peer: &str,
    new: &NewStatements,
    now: u64,
) -> Result<Planned, CommandError> {
    let path = lanes_dir.join(STATEMENTS_FILE);
    if new.list.is_empty() {
        return Ok(Planned {
            path,
            bytes: Vec::new(),
            added: Vec::new(),
            sent: Vec::new(),
        });
    }
    let mut state = read(lanes_dir)?;
    // An id stays the one statement's it was given to, also when a handoff reports twice.
    let prefix = format!("{handoff_id}.{}", side.letter());
    let highest = state
        .statements
        .iter()
        .filter_map(|s| s.id.strip_prefix(&prefix)?.parse::<u64>().ok())
        .max()
        .unwrap_or(0);
    let first = highest
        .checked_add(1)
        .filter(|first| first.checked_add(MAX_PER_POST as u64).is_some())
        .ok_or("this handoff has no number left for another statement")?;
    let sent = numbered(handoff_id, side, first, &new.list).map_err(CommandError::from)?;
    let known: HashSet<&str> = state.statements.iter().map(|s| s.id.as_str()).collect();
    if let Some(unknown) = sent
        .iter()
        .flat_map(|s| &s.derived_from)
        .find(|id| !known.contains(id.as_str()))
    {
        return Err(CommandError::from(format!(
            "statement_unknown_source: no statement {unknown} is stored, so none can be derived from it; name ones that were sent before this call"
        )));
    }
    let added: Vec<Statement> = sent
        .iter()
        .map(|s| Statement {
            id: s.id.clone(),
            handoff_id: handoff_id.to_string(),
            side: side.as_str().to_string(),
            by_peer: by_peer.to_string(),
            by_session: new.by_session.clone(),
            by_process: new.by_process.clone(),
            to_peer: Some(to_peer.to_string()),
            text: s.text.clone(),
            evidence: s.evidence.clone(),
            derived_from: s.derived_from.clone(),
            status: s.status.clone(),
            reviewed_by: None,
            reviewed_session: None,
            review_evidence: None,
            at_ms: now,
            reviewed_at_ms: None,
            other: Map::new(),
        })
        .collect();
    state.statements.extend(added.iter().cloned());
    let bytes = fit(&mut state, &|id| id == handoff_id || is_open(handoffs, id))?;
    Ok(Planned {
        path,
        bytes,
        added,
        sent,
    })
}

impl Planned {
    /// Stores them. They are taken back unless [`Stored::keep`] says that their message is out.
    pub(super) fn write(self) -> Result<Stored, CommandError> {
        let before = match std::fs::read(&self.path) {
            _ if self.added.is_empty() => None,
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(CommandError::from(format!(
                    "cannot read {}: {e}",
                    self.path.display()
                )))
            }
        };
        if !self.added.is_empty() {
            write_file(&self.path, &self.bytes)?;
        }
        Ok(Stored {
            path: self.path,
            before,
            added: self.added,
        })
    }
}

/// Statements that are in the file while their message is not out. Dropped under the lock they
/// were written under, it puts the file back as it was.
pub(super) struct Stored {
    path: PathBuf,
    before: Option<Vec<u8>>,
    added: Vec<Statement>,
}

impl Stored {
    pub(super) fn keep(mut self) -> Vec<Statement> {
        std::mem::take(&mut self.added)
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        if self.added.is_empty() {
            return;
        }
        let undone = match &self.before {
            Some(bytes) => write_durable_atomic_0600(&self.path, bytes),
            None => std::fs::remove_file(&self.path),
        };
        if undone.is_err() {
            log::warn!(
                target: "agent_bus",
                "a handoff was not made, and the statements it was to carry could not be taken back"
            );
        }
    }
}

/// Stores the statements of a result that is about to be posted. `who` is held to the handoff's
/// record again, under the lock. `fits` is given them as they will be sent and refuses what the
/// message cannot hold, before anything is written.
#[allow(clippy::too_many_arguments)]
pub(crate) fn store_for_result(
    repo_path: &str,
    who: &HandoffActor,
    handoff_id: &str,
    to_peer: &str,
    next: HandoffStatus,
    new: &NewStatements,
    fits: impl FnOnce(Vec<EnvelopeStatement>) -> Result<(), String>,
) -> Result<Vec<Statement>, CommandError> {
    if new.list.is_empty() {
        return Ok(Vec::new());
    }
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let (handoffs, peers) = records(&lanes_dir)?;
        if let Some(record) = handoffs
            .handoffs
            .iter()
            .find(|h| h.handoff_id == handoff_id)
        {
            authorize_handoff_actor(record, &peers, who, next)?;
        }
        let planned = plan(
            &lanes_dir,
            &handoffs,
            handoff_id,
            Side::Result,
            &who.peer_id,
            to_peer,
            new,
            now_epoch_ms(),
        )?;
        fits(planned.sent.clone()).map_err(CommandError::from)?;
        Ok(planned.write()?.keep())
    })
}

/// Takes back statements whose result could not be posted. One that somebody used meanwhile stays.
pub(crate) fn forget_unsent(repo_path: &str, unsent: &[Statement]) {
    if unsent.is_empty() {
        return;
    }
    let forgotten = lanes_dir_for_repo(repo_path).and_then(|(_repo, lanes_dir)| {
        with_bus_lock(&lanes_dir, false, || {
            let mut state = read(&lanes_dir)?;
            let sources: HashSet<String> = state
                .statements
                .iter()
                .flat_map(|s| s.derived_from.clone())
                .collect();
            state.statements.retain(|s| {
                sources.contains(&s.id)
                    || s.reviewed_by.is_some()
                    || unsent.iter().all(|gone| gone.id != s.id)
            });
            let bytes = fit(&mut state, &|_| true)?;
            write_file(&lanes_dir.join(STATEMENTS_FILE), &bytes)
        })
    });
    if forgotten.is_err() {
        log::warn!(
            target: "agent_bus",
            "a result was not posted, and the statements it was to carry could not be taken back"
        );
    }
}

fn records(lanes_dir: &Path) -> Result<(HandoffsState, Vec<PeerRecord>), CommandError> {
    let handoffs = read_json_bounded(&lanes_dir.join(HANDOFFS_FILE), STATE_FILE_CAP)?;
    let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
    Ok((handoffs, peers.peers))
}

/// Writes the ledger rows of statements that were sent. Call it after the bus lock is released.
pub(crate) fn record_made(repo_path: &str, made: &[Statement]) {
    if made.is_empty() {
        return;
    }
    // A registry that cannot be read leaves the receiver's session unsaid.
    let peers = lanes_dir_for_repo(repo_path)
        .and_then(|(_repo, lanes_dir)| records(&lanes_dir))
        .map(|(_, peers)| peers)
        .unwrap_or_default();
    for statement in made {
        crate::trace::agent_rows::record_statement(
            repo_path,
            "made",
            &statement.by_peer,
            statement.by_session.as_deref(),
            statement,
            0,
            &peers,
        );
    }
}

// ── what rests on what ───────────────────────────────────────────────────────────────

/// The statements and how they rest on each other.
struct Graph<'a> {
    rows: &'a [Statement],
    at: HashMap<&'a str, usize>,
}

/// What one statement rests on, through any number of steps.
#[derive(Default)]
struct Ground<'a> {
    refuted: Vec<&'a str>,
    /// Sources that are not in the file, so what they say of it is not known.
    missing: Vec<&'a str>,
}

impl<'a> Graph<'a> {
    fn of(rows: &'a [Statement]) -> Self {
        let at = rows.iter().enumerate();
        Self {
            rows,
            at: at.map(|(i, s)| (s.id.as_str(), i)).collect(),
        }
    }

    /// Nearest first. A statement is never its own ground, also where the file says so.
    fn ground(&self, row: usize) -> Ground<'a> {
        let mut ground = Ground::default();
        let mut seen = vec![false; self.rows.len()];
        seen[row] = true;
        let mut from = vec![row];
        while !from.is_empty() {
            let mut next = Vec::new();
            for id in from.iter().flat_map(|&i| &self.rows[i].derived_from) {
                match self.at.get(id.as_str()) {
                    Some(&i) if !seen[i] => {
                        seen[i] = true;
                        next.push(i);
                        if self.rows[i].verdict() == Verdict::Refuted {
                            ground.refuted.push(&self.rows[i].id);
                        }
                    }
                    Some(_) => {}
                    None if !ground.missing.contains(&id.as_str()) => ground.missing.push(id),
                    None => {}
                }
            }
            from = next;
        }
        ground
    }

    /// Everything derived from `row`, through any number of steps, in the order of the file.
    fn built_on(&self, row: usize) -> Vec<usize> {
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); self.rows.len()];
        for (child, statement) in self.rows.iter().enumerate() {
            for source in &statement.derived_from {
                if let Some(&source) = self.at.get(source.as_str()) {
                    children[source].push(child);
                }
            }
        }
        let mut found = BTreeSet::new();
        let mut from = vec![row];
        while let Some(i) = from.pop() {
            for &child in &children[i] {
                if child != row && found.insert(child) {
                    from.push(child);
                }
            }
        }
        found.into_iter().collect()
    }

    /// The statement as a reader is shown it.
    fn view(&self, row: usize) -> Value {
        let s = &self.rows[row];
        let ground = self.ground(row);
        let mut view = json!({
            "statement_id": s.id,
            "handoff_id": s.handoff_id,
            "side": s.side,
            "by_peer": s.by_peer,
            "by_session": s.by_session,
            "to_peer": s.to_peer,
            "text": s.text,
            "evidence": s.evidence,
            "derived_from": s.derived_from,
            "status": s.verdict().as_str(),
            "reviewed_by": s.reviewed_by,
            "reviewed_session": s.reviewed_session,
            "review_evidence": s.review_evidence,
            "at_ms": s.at_ms,
            "reviewed_at_ms": s.reviewed_at_ms,
        });
        add_taint(&mut view, &ground);
        view
    }

    /// The statement by its id and verdict alone, when it was refuted or rests on one that was.
    fn warning(&self, row: usize) -> Option<Value> {
        let s = &self.rows[row];
        let ground = self.ground(row);
        if s.verdict() != Verdict::Refuted && ground.refuted.is_empty() {
            return None;
        }
        let mut warning = json!({ "statement_id": s.id, "status": s.verdict().as_str() });
        add_taint(&mut warning, &ground);
        Some(warning)
    }
}

fn add_taint(view: &mut Value, ground: &Ground<'_>) {
    view["tainted"] = json!(!ground.refuted.is_empty());
    let shown = ground.refuted.len().min(MAX_TAINTED_BY);
    view["tainted_by"] = json!(ground.refuted[..shown]);
    if shown < ground.refuted.len() {
        view["tainted_by_total"] = json!(ground.refuted.len());
    }
    if !ground.missing.is_empty() {
        let shown = ground.missing.len().min(MAX_TAINTED_BY);
        view["missing_sources"] = json!(ground.missing[..shown]);
        view["missing_sources_total"] = json!(ground.missing.len());
    }
}

/// Which statements a list shows.
#[derive(Debug, Clone, Default)]
pub(crate) struct StatementFilter {
    pub handoff_id: Option<String>,
    pub status: Option<Verdict>,
    pub tainted_only: bool,
}

/// At most `limit` statements `filter` lets through, newest first, and how many there are.
pub(crate) fn list(
    repo_path: &str,
    filter: &StatementFilter,
    limit: usize,
) -> Result<(Vec<Value>, usize), CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let state = read(&lanes_dir)?;
    let graph = Graph::of(&state.statements);
    let wanted = |&i: &usize| {
        let s = &graph.rows[i];
        filter
            .handoff_id
            .as_ref()
            .is_none_or(|id| *id == s.handoff_id)
            && filter.status.is_none_or(|status| status == s.verdict())
            && (!filter.tainted_only || !graph.ground(i).refuted.is_empty())
    };
    let found: Vec<usize> = (0..graph.rows.len()).rev().filter(wanted).collect();
    let shown = found.iter().take(limit).map(|&i| graph.view(i)).collect();
    Ok((shown, found.len()))
}

/// The refuted and tainted statements behind the offer `handoff_id` that `offerer` just made: the
/// ones its own statements are derived from (`declared`), and the ones it was sent in a handoff it
/// still works on or in a result, which it may have used without saying so. At most
/// [`MAX_NAMED`] of them, and how many there are.
pub(crate) fn tainted_behind_offer(
    repo_path: &str,
    handoff_id: &str,
    offerer: &HandoffActor,
) -> Result<(Vec<Value>, usize), CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let (state, handoffs, peers) = with_bus_lock(&lanes_dir, false, || {
        let (handoffs, peers) = records(&lanes_dir)?;
        Ok((read(&lanes_dir)?, handoffs, peers))
    })?;
    let graph = Graph::of(&state.statements);
    let declared: HashSet<&str> = graph
        .rows
        .iter()
        .filter(|s| s.handoff_id == handoff_id && s.side == Side::Offer.as_str())
        .flat_map(|s| s.derived_from.iter().map(String::as_str))
        .collect();
    // Whether the offerer was sent the offers, and the results, of each handoff on record.
    let received: HashMap<&str, (bool, bool)> = handoffs
        .handoffs
        .iter()
        .map(|h| {
            let works_on_it = h.status.is_open() && authority::is_accepter(h, &peers, offerer);
            let offered_it = is_sender(&peers, &h.from_peer, &offerer.peer_id);
            (h.handoff_id.as_str(), (works_on_it, offered_it))
        })
        .collect();
    let mut found = Vec::new();
    for (i, s) in graph.rows.iter().enumerate() {
        let declares = declared.contains(s.id.as_str());
        let (offers, results) = received
            .get(s.handoff_id.as_str())
            .copied()
            .unwrap_or_default();
        let sent_to_it = match s.side.as_str() {
            "offer" => offers,
            "result" => results,
            _ => false,
        };
        if !declares && !sent_to_it {
            continue;
        }
        if let Some(mut row) = graph.warning(i) {
            row["declared"] = json!(declares);
            found.push(row);
        }
    }
    let total = found.len();
    found.sort_by_key(|row| row["declared"] == false);
    found.truncate(MAX_NAMED);
    Ok((found, total))
}

/// The statements `wanted` picks that were refuted or rest on one that was: at most [`MAX_NAMED`],
/// and how many there are. By id only, since the text is another agent's.
pub(crate) fn tainted_among(
    repo_path: &str,
    wanted: impl Fn(&Statement) -> bool,
) -> Result<(Vec<Value>, usize), CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let state = read(&lanes_dir)?;
    let graph = Graph::of(&state.statements);
    let mut found: Vec<Value> = (0..graph.rows.len())
        .filter(|&i| wanted(&graph.rows[i]))
        .filter_map(|i| graph.warning(i))
        .collect();
    let total = found.len();
    found.truncate(MAX_NAMED);
    Ok((found, total))
}

// ── reviews ──────────────────────────────────────────────────────────────────────────

/// What became of a review.
#[derive(Debug)]
pub(crate) struct Reviewed {
    pub statement: Value,
    pub previous: Verdict,
    /// The statements that rest on this one.
    pub built_on: Vec<String>,
    /// The notices of a refutation, or of its end, that are on the bus, each with who it is for.
    pub told: Vec<(String, AgentBusMessage)>,
    /// Who should know and was not told, and why.
    pub untold: Vec<(String, String)>,
}

/// Whether `reviewer` is, or may be, who made `statement`: the same session or process, or the same
/// peer under any of its names. One process cannot show that it is two agents.
fn is_author(
    statement: &Statement,
    reviewer: &HandoffActor,
    process: Option<&str>,
    peers: &[PeerRecord],
) -> bool {
    let same =
        |a: Option<&str>, b: Option<&str>| a.zip(b).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
    let session = reviewer.session_id.as_deref();
    let author = peer_of_its_own_name(peers, &statement.by_peer);
    let own = peer_of_its_own_name(peers, &reviewer.peer_id);
    let one_process = author.zip(own).is_some_and(|(a, b)| {
        a.pid.is_some() && a.pid == b.pid && a.proc_start_ns == b.proc_start_ns
    });
    same(statement.by_session.as_deref(), session)
        || same(statement.by_process.as_deref(), process)
        || same(
            author.and_then(|p| p.provider_session_id.as_deref()),
            session,
        )
        || is_sender(peers, &statement.by_peer, &reviewer.peer_id)
        || one_process
}

/// A peer that has statements a refutation, or its end, concerns.
struct Concerned {
    peer_id: String,
    /// The handoff it knows the first of them from: the notice goes on that thread.
    handoff_id: String,
    /// It was sent the reviewed statement itself.
    sent_it: bool,
    /// It gave the refutation that is over now.
    refuted_it: bool,
    /// The statements it has that rest on the reviewed one.
    built_on: Vec<String>,
}

/// Everybody but `reviewer` who was sent the statement at `root`, or who made or was sent one of
/// `built_on`; and the names that are no registered peer's any more.
fn concerned(
    rows: &[Statement],
    root: usize,
    built_on: &[usize],
    handoffs: &HandoffsState,
    peers: &[PeerRecord],
    reviewer: &HandoffActor,
) -> (Vec<Concerned>, Vec<String>) {
    let records: HashMap<&str, &AgentWorkHandoff> = handoffs
        .handoffs
        .iter()
        .map(|h| (h.handoff_id.as_str(), h))
        .collect();
    let (mut found, mut gone): (Vec<Concerned>, Vec<String>) = Default::default();
    for &i in std::iter::once(&root).chain(built_on) {
        let s = &rows[i];
        let record = records.get(s.handoff_id.as_str());
        let accepted_by = record
            .filter(|_| s.side == Side::Offer.as_str())
            .and_then(|h| h.accepted_by.as_deref());
        let names = [
            (i != root).then_some(s.by_peer.as_str()),
            s.to_peer.as_deref(),
            accepted_by,
        ];
        for name in names.into_iter().flatten() {
            let peer = find_peer_for_selector(peers, name).or_else(|| peer_named(peers, name));
            let Some(peer) = peer else {
                if !gone.iter().any(|known| known == name) {
                    gone.push(name.to_string());
                }
                continue;
            };
            let is_reviewer = peer.peer_id == reviewer.peer_id
                || (peer.provider_session_id.is_some()
                    && peer.provider_session_id == reviewer.session_id);
            if is_reviewer {
                continue;
            }
            let at = match found.iter().position(|c| c.peer_id == peer.peer_id) {
                Some(at) => at,
                None => {
                    found.push(Concerned {
                        peer_id: peer.peer_id.clone(),
                        handoff_id: s.handoff_id.clone(),
                        sent_it: i == root,
                        refuted_it: false,
                        built_on: Vec::new(),
                    });
                    found.len() - 1
                }
            };
            if i != root && !found[at].built_on.contains(&s.id) {
                found[at].built_on.push(s.id.clone());
            }
        }
    }
    (found, gone)
}

/// Puts the peer whose refutation is over first among those who are told.
fn tell_refuter(
    name: String,
    handoff_id: &str,
    peers: &[PeerRecord],
    to_tell: &mut Vec<Concerned>,
    gone: &mut Vec<String>,
) {
    let Some(peer) = find_peer_for_selector(peers, &name) else {
        if !gone.contains(&name) {
            gone.push(name);
        }
        return;
    };
    let known = to_tell.iter().position(|c| c.peer_id == peer.peer_id);
    let mut refuter = known.map_or_else(
        || Concerned {
            peer_id: peer.peer_id.clone(),
            handoff_id: handoff_id.to_string(),
            sent_it: false,
            refuted_it: true,
            built_on: Vec::new(),
        },
        |at| to_tell.remove(at),
    );
    refuter.refuted_it = true;
    to_tell.insert(0, refuter);
}

/// What a concerned peer is told: who marked which statement, and which ones it has that rest on
/// it. Only ids and names: what the two agents wrote is theirs, and the list tool shows it.
fn notice(reviewed: &Statement, reviewer: &str, to: &Concerned) -> String {
    let verdict = reviewed.verdict();
    let over = if verdict == Verdict::Refuted {
        ""
    } else {
        ", so its refutation no longer stands"
    };
    let mut text = format!(
        "{reviewer} marked statement {} {}{over}. {} made it in handoff {}.",
        reviewed.id,
        verdict.as_str(),
        reviewed.by_peer,
        reviewed.handoff_id
    );
    if to.refuted_it {
        text.push_str(" You had refuted it.");
    }
    if to.sent_it {
        text.push_str(" It was sent to you.");
    }
    if !to.built_on.is_empty() {
        let shown: Vec<&str> = to
            .built_on
            .iter()
            .take(MAX_IDS_IN_NOTICE)
            .map(String::as_str)
            .collect();
        text.push_str(&format!(
            " You made or were sent statements derived from it: {}",
            shown.join(", ")
        ));
        match to.built_on.len() - shown.len() {
            0 => text.push('.'),
            more => text.push_str(&format!(" and {more} more.")),
        }
    }
    text.push_str(
        " This only tells you so and asks for nothing. waylode_statements shows the statements, the evidence and whether the verdict still stands.",
    );
    text
}

/// Why `reviewer` may not give the refuted statement at `at` the verdict `verdict`. What rests on it
/// is tainted until the session that refuted it takes that back or somebody verifies it with
/// evidence. Who made one of those statements has a stake in the answer, so it may not.
fn refuse_to_lift(
    rows: &[Statement],
    at: usize,
    reviewer: &HandoffActor,
    process: Option<&str>,
    peers: &[PeerRecord],
    verdict: Verdict,
) -> Result<(), CommandError> {
    let statement = &rows[at];
    let refuted_by = statement.reviewed_by.as_deref().unwrap_or("another peer");
    let is_refuter = statement
        .reviewed_session
        .as_deref()
        .zip(reviewer.session_id.as_deref())
        .is_some_and(|(refuter, session)| refuter.eq_ignore_ascii_case(session));
    if is_refuter {
        return Ok(());
    }
    if verdict != Verdict::Verified {
        return Err(CommandError::from(format!(
            "statement_refuted_by_another: {refuted_by} refuted this statement, and only the session that did may take that back or state it anew; if it holds after all, verify it with evidence"
        )));
    }
    let mut built_on = Graph::of(rows).built_on(at).into_iter();
    match built_on.find(|&i| is_author(&rows[i], reviewer, process, peers)) {
        Some(i) => Err(CommandError::from(format!(
            "statement_built_on: {refuted_by} refuted this statement, and your own statement {} rests on it, so somebody else has to verify it",
            rows[i].id
        ))),
        None => Ok(()),
    }
}

/// Sets the verdict on the statement `id`. Only a proven session other than its author's may, and
/// it has to say what it saw. A refutation is lifted only as [`refuse_to_lift`] allows. Each call
/// leaves a ledger row. When the statement becomes refuted, or is no longer, whoever has it or
/// something derived from it is told on the bus, at most [`MAX_NAMED`] peers; the verdict stands
/// whether or not they could be.
pub(crate) fn review(
    repo_path: &str,
    reviewer: &HandoffActor,
    process: Option<&str>,
    id: &str,
    verdict: Verdict,
    evidence: Option<&str>,
) -> Result<Reviewed, CommandError> {
    if !reviewer.proven || reviewer.session_id.is_none() {
        return Err(CommandError::from(format!(
            "statement_unproven: a review counts only from a session its own process shows, and this caller's does not show it to be {}; register the session with waylode_agent_register and its provider_session_id first",
            reviewer.peer_id
        )));
    }
    let evidence = evidence
        .filter(|e| !e.trim().is_empty())
        .map(|e| line("review evidence", e, MAX_EVIDENCE_BYTES))
        .transpose()
        .map_err(CommandError::from)?;
    if evidence.is_none() && verdict != Verdict::Unverified {
        return Err(CommandError::from(format!(
            "statement_evidence_missing: say in evidence what shows that the statement is {}",
            verdict.as_str()
        )));
    }
    let id = id.trim();
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let (statement, previous, view, built_on, to_tell, gone, peers) = with_bus_lock(
        &lanes_dir,
        true,
        || {
            let (handoffs, peers) = records(&lanes_dir)?;
            let mut state = read(&lanes_dir)?;
            let Some(at) = state.statements.iter().position(|s| s.id == id) else {
                return Err(CommandError::from(
                    "statement_not_found: no statement with this id is stored; it may have made room for newer ones",
                ));
            };
            if is_author(&state.statements[at], reviewer, process, &peers) {
                return Err(CommandError::from(format!(
                    "statement_own: {} made this statement and cannot review it, under any name; ask an agent in another session",
                    state.statements[at].by_peer
                )));
            }
            let previous = state.statements[at].verdict();
            if previous == Verdict::Refuted {
                refuse_to_lift(&state.statements, at, reviewer, process, &peers, verdict)?;
            }
            let row = &mut state.statements[at];
            let refuted_by = row
                .reviewed_by
                .clone()
                .filter(|_| previous == Verdict::Refuted);
            row.status = verdict.as_str().to_string();
            row.reviewed_by = Some(reviewer.peer_id.clone());
            row.reviewed_session = reviewer.session_id.clone();
            row.review_evidence = evidence;
            row.reviewed_at_ms = Some(now_epoch_ms());
            let statement = row.clone();
            let keep =
                |handoff: &str| handoff == statement.handoff_id || is_open(&handoffs, handoff);
            let bytes = fit(&mut state, &keep)?;
            write_file(&lanes_dir.join(STATEMENTS_FILE), &bytes)?;

            let rows = &state.statements;
            let graph = Graph::of(rows);
            // Where it is now: making room may have moved it.
            let at = graph.at.get(id).copied().unwrap_or(at);
            let built_on = graph.built_on(at);
            let changed = (verdict == Verdict::Refuted) != (previous == Verdict::Refuted);
            let (mut to_tell, mut gone) = if changed {
                concerned(rows, at, &built_on, &handoffs, &peers, reviewer)
            } else {
                Default::default()
            };
            if let Some(name) = refuted_by.filter(|name| changed && *name != reviewer.peer_id) {
                tell_refuter(name, &statement.handoff_id, &peers, &mut to_tell, &mut gone);
            }
            let ids: Vec<String> = built_on.iter().map(|&i| rows[i].id.clone()).collect();
            Ok((
                statement,
                previous,
                graph.view(at),
                ids,
                to_tell,
                gone,
                peers,
            ))
        },
    )?;
    crate::trace::agent_rows::record_statement(
        repo_path,
        "reviewed",
        &reviewer.peer_id,
        reviewer.session_id.as_deref(),
        &statement,
        if verdict == Verdict::Refuted {
            built_on.len()
        } else {
            0
        },
        &peers,
    );

    let (mut told, mut untold) = (Vec::new(), Vec::new());
    for (n, to) in to_tell.into_iter().enumerate() {
        if n >= MAX_NAMED {
            let why = format!("one review tells at most {MAX_NAMED} peers");
            untold.push((to.peer_id, why));
            continue;
        }
        // From the app, as the notice of a handoff the clock closed: no agent wrote these words.
        let posted = post_message_locked(
            repo_path,
            MessageOrigin::Agent,
            DELIVERY_NOTICE_SENDER,
            Some(&to.peer_id),
            Some(&crate::engine::handoff::thread_key(&to.handoff_id)),
            "note",
            &notice(&statement, &reviewer.peer_id, &to),
            None,
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
            false,
            true,
            MessageLabels::default(),
            None,
            None,
        );
        match posted {
            Ok(message) => told.push((to.peer_id, message)),
            Err(error) => untold.push((to.peer_id, error.into_message())),
        }
    }
    let gone = gone.into_iter();
    untold.extend(gone.map(|name| (name, "no registered peer has this name any more".into())));
    Ok(Reviewed {
        statement: view,
        previous,
        built_on,
        told,
        untold,
    })
}

#[cfg(test)]
#[path = "statements_tests.rs"]
mod tests;
