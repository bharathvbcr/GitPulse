// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reads the steps behind a failure. Nothing here writes, and a repository without a ledger stays
//! without one.
//!
//! The walk starts at the failure and goes back: to the earlier steps of its session, to the
//! handoffs, statements and messages that session received, to the sessions those came from, and
//! along `caused_by` links and campaign dependencies. Every read is bounded, and every cut, every
//! row that can't be read and everything that wasn't recorded is a gap of the trace.

use super::analyze::{self, ErrorClass, Outcome, Standing, Step, Trace};
use super::inputs::{InForce, InputKind, InputSet, ShownBy};
use super::links::{self, Link, LinkKind};
use super::trials::{self, Trial};
use crate::campaigns::dag::{
    load_supervisor, CampaignDagSupervisor, CampaignNode, NodeRole, NodeStatus,
};
use crate::campaigns::evidence::STEP_ACTION;
use crate::campaigns::{FailureStage, NodeEvidence, NodeToolCall, ToolCallOutcome};
use crate::engine::agent_bus::identity::peer_of_its_own_name;
use crate::engine::agent_bus::{list_stored_peers, PeerRecord};
use crate::engine::handoff::{opens, RESULT_KIND};
use crate::ingest::transcript;
use crate::ledger::{self, EventQuery, LedgerEvent};
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Rows in one page of the ledger.
const PAGE_ROWS: u32 = 1000;
/// Most pages one question reads, and all of them together.
const PAGES_PER_READ: usize = 8;
const PAGES_IN_ALL: usize = 192;
/// Most rows of one action that are kept for one session.
const ROWS_PER_ACTION: usize = 1000;
/// Most sessions whose steps are read.
const MAX_SESSIONS: usize = 16;
/// Most links that are looked up.
const MAX_LOOKUPS: usize = 512;
/// Longest label, in bytes.
const MAX_LABEL_BYTES: usize = 200;

const CONTEXT: &str = "session.context";
const TOOL_ERROR: &str = "session.tool_error";
const TURN_ERROR: &str = "session.turn_error";
const COMMAND: &str = "session.command";
const EDIT: &str = "session.edit";
const USAGE: &str = "session.usage";
const STATE: &str = "session.state";
const MESSAGE: &str = "agent.message";
const HANDOFF: &str = "agent.handoff";
const STATEMENT: &str = "agent.statement";
/// The actions that are a session's own steps. Tool errors are read after the calls they belong to.
const SESSION_ACTIONS: [&str; 6] = [CONTEXT, COMMAND, EDIT, USAGE, STATE, TURN_ERROR];

/// The steps that can be named, for a text that names none.
const STEP_FORMS: &str = "event:<ulid>, handoff:<id> or campaign:<campaign>/<step>";

/// Which failure is meant. At most one may be given; none is the newest failure. Each may also be a
/// step as an analysis names it, such as `event:<ulid>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selectors {
    pub event_ulid: Option<String>,
    /// A session's id, or a name of the registered peer that runs it.
    pub session_id: Option<String>,
    /// Needs `session_id`, which alone means any agent of the session.
    pub subagent_id: Option<String>,
    pub handoff_id: Option<String>,
    pub campaign_id: Option<String>,
    /// Needs `campaign_id`, which alone means the campaign's first failed step.
    pub node_id: Option<String>,
}

/// [`Selectors`], checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    Newest,
    Event(String),
    /// A session, or one subagent of it.
    Session(String, Option<String>),
    /// The work that was handed over: what its receiver failed at, or else the handoff.
    Handoff(String),
    /// The handoff itself.
    HandoffStep(String),
    Campaign(String, Option<String>),
}

impl Target {
    pub(crate) fn of(selectors: Selectors) -> Result<Self, String> {
        let Selectors {
            event_ulid,
            session_id,
            subagent_id,
            handoff_id,
            campaign_id,
            node_id,
        } = selectors;
        if node_id.is_some() && campaign_id.is_none() {
            return Err("node_id needs campaign_id".into());
        }
        if subagent_id.is_some() && session_id.is_none() {
            return Err("subagent_id needs session_id".into());
        }
        match (event_ulid, session_id, handoff_id, campaign_id) {
            (None, None, None, None) => Ok(Self::Newest),
            (Some(text), None, None, None) => Ok(Self::Event(
                linked("event_ulid", LinkKind::Event, &text)?.unwrap_or(text),
            )),
            (None, Some(text), None, None) => Ok(Self::Session(session_of(text)?, subagent_id)),
            (None, None, Some(text), None) => {
                Ok(match linked("handoff_id", LinkKind::Handoff, &text)? {
                    // The handoff itself, as an analysis of it named it.
                    Some(id) => Self::HandoffStep(id),
                    None => Self::Handoff(text),
                })
            }
            (None, None, None, Some(text)) => Self::campaign(&text, node_id),
            _ => Err("give one of event_ulid, session_id, handoff_id or campaign_id".into()),
        }
    }

    /// A campaign, or its step `node`, which `text` may name too: `<campaign>/<step>`.
    fn campaign(text: &str, node: Option<String>) -> Result<Self, String> {
        let id = linked("campaign_id", LinkKind::CampaignNode, text)?;
        let id = id.unwrap_or_else(|| text.to_string());
        let Some((campaign, step)) = id.split_once('/') else {
            return Ok(Self::Campaign(id, node));
        };
        match node {
            Some(node) if node != step => Err(format!(
                "campaign_id names the step {step:?} and node_id {node:?}: give one"
            )),
            _ => Ok(Self::Campaign(campaign.into(), Some(step.into()))),
        }
    }

    /// The failure that `text` names: a link, as `failure.step` of an analysis gives it, or the
    /// ulid of a ledger event.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let link = match text.contains(':') {
            true => Link::parse(text),
            false => Link::new(LinkKind::Event, text),
        };
        match link {
            Some(Link {
                kind: LinkKind::Event,
                id,
            }) => Ok(Self::Event(id)),
            Some(Link {
                kind: LinkKind::Handoff,
                id,
            }) => Ok(Self::HandoffStep(id)),
            Some(Link {
                kind: LinkKind::CampaignNode,
                id,
            }) if id.contains('/') => {
                let (campaign, node) = id.split_once('/').unwrap_or((&id, ""));
                Ok(Self::Campaign(campaign.into(), Some(node.into())))
            }
            _ => Err(format!(
                "{text:?} names no failure: give a ledger event's ulid, {STEP_FORMS}"
            )),
        }
    }
}

/// The id in `text` when it is a link of `kind`, which is what the selector `argument` takes, and
/// `None` when it is no link. One of another kind is refused with the selector it belongs to.
fn linked(argument: &str, kind: LinkKind, text: &str) -> Result<Option<String>, String> {
    let text = text.trim();
    if !text.contains(':') {
        return Ok(None);
    }
    match Link::parse(text) {
        Some(link) if link.kind == kind => Ok(Some(link.id)),
        Some(link) => Err(misplaced(&link)),
        None => Err(format!(
            "{text:?} is no {argument}: give the id alone, or a step as an analysis names it ({STEP_FORMS})"
        )),
    }
}

/// Why `link`, given to a selector of another kind, was refused.
fn misplaced(link: &Link) -> String {
    let (what, argument) = match link.kind {
        LinkKind::Event => ("a ledger event", "event_ulid"),
        LinkKind::Handoff => ("a handoff", "handoff_id"),
        LinkKind::CampaignNode => ("a campaign step", "campaign_id"),
        LinkKind::Session => ("a session", "session_id"),
        LinkKind::Message | LinkKind::Statement | LinkKind::Prompt | LinkKind::ToolCall => {
            return format!("{link} is no step that can be examined; one is {STEP_FORMS}")
        }
    };
    format!("{link} is {what}: give it as {argument}")
}

/// The session `text` names: what follows `session:`, or else `text`. The id of a peer has a colon
/// too, so only a link that another selector takes is refused.
fn session_of(text: String) -> Result<String, String> {
    match Link::parse(text.trim()) {
        Some(link) if link.kind == LinkKind::Session => Ok(link.id),
        Some(link)
            if matches!(
                link.kind,
                LinkKind::Event | LinkKind::Handoff | LinkKind::CampaignNode
            ) =>
        {
            Err(misplaced(&link))
        }
        _ => Ok(text),
    }
}

/// What was read for a target.
pub(crate) enum Collected {
    /// No failure to examine. `available` is false when there is no ledger to look in.
    Nothing { available: bool, note: String },
    Failure {
        trace: Trace,
        trials: Vec<Trial>,
        /// Whether older replays were not read.
        trials_cut: bool,
        /// Whether a read was cut.
        cut: bool,
        /// How many later commands and edits of the same agent passed; `None` when that was not
        /// counted.
        passed_since: Option<u64>,
    },
}

/// Reads the steps behind the failure that `target` means. The caller has checked that the
/// repository may be read.
pub(crate) fn collect(repo: &str, target: Target) -> Result<Collected, String> {
    let mut reader = Reader::open(repo)?;
    let found = reader.find(target)?;
    let failure = match found {
        Ok(failure) => failure,
        Err(note) => {
            return Ok(Collected::Nothing {
                available: reader.anchor.is_some(),
                note,
            })
        }
    };
    let passed_since = match &failure {
        Failure::Row(row) => reader.passed_since(row)?,
        Failure::Step(_) => None,
    };
    let mut trace = reader.trace(failure)?;
    let (trials, all_trials) = reader.trials(&trace)?;
    if reader.dated_after > 0 {
        reader.gaps.insert(format!(
            "{} steps of this agent were recorded before the failure and are dated after it, so they were not examined: they ran at the same time, or its clock was set back",
            reader.dated_after
        ));
    }
    trace.gaps = reader.gaps.into_iter().collect();
    Ok(Collected::Failure {
        trace,
        trials,
        trials_cut: !all_trials,
        cut: reader.cut,
        passed_since,
    })
}

/// One ledger row, with its detail read.
#[derive(Debug, Clone)]
struct Row {
    event: LedgerEvent,
    /// Its `detail_json`, or null when that is no object.
    detail: Value,
    at_ms: u64,
}

impl Row {
    fn read(event: LedgerEvent) -> Self {
        let detail = event
            .detail_json
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .filter(Value::is_object)
            .unwrap_or(Value::Null);
        let at_ms = detail
            .get("occurred_at")
            .and_then(Value::as_str)
            .and_then(ledger::ids::parse_event_time)
            .or_else(|| ledger::ids::parse_event_time(&event.ts_utc))
            .unwrap_or(0);
        Self {
            event,
            detail,
            at_ms,
        }
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.detail
            .get(key)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
    }

    fn order(&self) -> (u64, i64) {
        (self.at_ms, self.event.id)
    }

    fn link(&self) -> Option<Link> {
        Link::new(LinkKind::Event, &self.event.ulid)
    }

    /// Whether it records a failure. The ledger has no word for a campaign step that a person
    /// cancelled, so such a row has the outcome of a failed one.
    fn failed(&self) -> bool {
        self.event.outcome == "failed"
            && !(self.event.action == STEP_ACTION
                && self.text("failure_stage") == Some(FailureStage::Cancelled.as_str()))
    }
}

/// The step to examine, once it is known.
enum Failure {
    /// A ledger row, and the session it is a step of, if any.
    Row(Box<Row>),
    /// A step that is no session's: a handoff or a campaign step.
    Step(Box<Step>),
}

struct Reader {
    repo: String,
    /// Where the ledger is; `None` when there is none.
    anchor: Option<String>,
    pages: usize,
    /// How many of the pages are kept for the reads that come after the walk.
    reserved: usize,
    cut: bool,
    gaps: BTreeSet<String>,
    /// The agents the bus knows; `None` when their list could not be read.
    peers: Option<Vec<PeerRecord>>,
    /// For a terminal's session id, the id its agent's own rows are filed under.
    sessions: HashMap<String, String>,
    /// Every `agent.*` row that was read.
    agent_rows: Vec<Row>,
    /// Steps of a session that were recorded before the failure and are dated after it.
    dated_after: usize,
    campaigns: BTreeMap<String, Option<CampaignDagSupervisor>>,
}

impl Reader {
    fn open(repo: &str) -> Result<Self, String> {
        let (address, caveat) =
            ledger::bindings::repository_read_target(repo).map_err(|e| e.to_string())?;
        let mut reader = Self {
            repo: repo.to_string(),
            anchor: ledger::is_initialised(&address.anchor).then_some(address.anchor),
            pages: 0,
            reserved: 2 * PAGES_PER_READ,
            cut: false,
            gaps: caveat.map(str::to_string).into_iter().collect(),
            peers: None,
            sessions: HashMap::new(),
            agent_rows: Vec::new(),
            dated_after: 0,
            campaigns: BTreeMap::new(),
        };
        if reader.anchor.is_none() {
            return Ok(reader);
        }
        reader.sessions = reader.session_names();
        for action in [HANDOFF, STATEMENT, MESSAGE] {
            let rows = reader.rows(&action_query(action), 2 * ROWS_PER_ACTION, action, |_| true)?;
            reader.agent_rows.extend(rows);
        }
        Ok(reader)
    }

    /// Hooks and the bus know a session by its terminal, its transcript by the agent's own id. The
    /// bus keeps both of each agent it lists.
    fn session_names(&mut self) -> HashMap<String, String> {
        self.peers = list_stored_peers(&self.repo).ok();
        if self.peers.is_none() {
            self.gaps.insert(
                "the list of agents could not be read, so a terminal's session and its agent's may be shown apart"
                    .into(),
            );
        }
        let mut names: HashMap<String, BTreeSet<String>> = HashMap::new();
        for peer in self.peers.iter().flatten() {
            if let (Some(terminal), Some(own)) =
                (&peer.terminal_session_id, &peer.provider_session_id)
            {
                names
                    .entry(terminal.clone())
                    .or_default()
                    .insert(own.clone());
            }
        }
        names
            .into_iter()
            // A terminal that ran several agents one after the other names none of them.
            .filter(|(_, own)| own.len() == 1)
            .filter_map(|(terminal, own)| Some((terminal, own.into_iter().next()?)))
            .collect()
    }

    fn session(&self, name: &str) -> String {
        self.sessions
            .get(name)
            .map_or_else(|| name.to_string(), Clone::clone)
    }

    /// The session a caller means by `name`: a session's id, or what a registered peer is called. A
    /// role that several peers hold names none of them.
    fn session_named(&self, name: &str) -> String {
        let peers = self.peers.as_deref().unwrap_or_default();
        // An id stays what it is: one terminal can have run several agents.
        let is_id = peers.iter().any(|peer| {
            [&peer.provider_session_id, &peer.terminal_session_id]
                .into_iter()
                .any(|id| id.as_deref() == Some(name))
        });
        if is_id {
            return self.session(name);
        }
        let peer = peer_of_its_own_name(peers, name).or_else(|| {
            let role = Some(name.trim());
            let mut holders = peers.iter().filter(|peer| peer.role.as_deref() == role);
            holders.next().filter(|_| holders.next().is_none())
        });
        let id = peer.and_then(|peer| {
            let own = peer.provider_session_id.as_deref();
            own.or(peer.terminal_session_id.as_deref())
        });
        self.session(id.unwrap_or(name))
    }

    /// The newest rows that `query` selects and `keep` wants, newest first and at most `most`. Rows
    /// that were left out are a gap, which names them as `what`.
    fn rows(
        &mut self,
        query: &EventQuery,
        most: usize,
        what: &str,
        keep: impl Fn(&Row) -> bool,
    ) -> Result<Vec<Row>, String> {
        Ok(self.newest(query, most, what, keep)?.0)
    }

    /// [`Self::rows`], and whether those are all.
    fn newest(
        &mut self,
        query: &EventQuery,
        most: usize,
        what: &str,
        keep: impl Fn(&Row) -> bool,
    ) -> Result<(Vec<Row>, bool), String> {
        let (mut kept, all) = self.scan(query, most, keep)?;
        let all = all && kept.len() <= most;
        if !all {
            kept.truncate(most);
            self.cut = true;
            self.gaps
                .insert(format!("older rows were not read: {what}"));
        }
        Ok((kept, all))
    }

    /// Pages back through what `query` selects until `enough` rows are wanted, and whether that
    /// was everything.
    fn scan(
        &mut self,
        query: &EventQuery,
        enough: usize,
        keep: impl Fn(&Row) -> bool,
    ) -> Result<(Vec<Row>, bool), String> {
        let mut kept = Vec::new();
        let Some(anchor) = self.anchor.clone() else {
            return Ok((kept, true));
        };
        let mut query = EventQuery {
            limit: PAGE_ROWS,
            descending: true,
            ..query.clone()
        };
        for _ in 0..PAGES_PER_READ {
            if self.pages + self.reserved >= PAGES_IN_ALL {
                break;
            }
            self.pages += 1;
            let page = match ledger::query_readonly_page(&anchor, &query, ledger::PAGE_MAX_BYTES) {
                Ok(Some(page)) => page,
                Ok(None) => return Ok((kept, true)),
                // Its first writer is still making it.
                Err(e) if e.code == "not_initialised" => return Ok((kept, true)),
                Err(e) => return Err(e.to_string()),
            };
            let more = page.more || page.byte_capped;
            query.before = page.events.last().map(|event| event.id);
            for event in page.events {
                let row = Row::read(event);
                if keep(&row) {
                    self.note_detail(&row);
                    kept.push(row);
                }
            }
            if !more || query.before.is_none() {
                return Ok((kept, true));
            }
            if kept.len() >= enough {
                break;
            }
        }
        Ok((kept, false))
    }

    /// Names a detail that can't be read, or that the page cut.
    fn note_detail(&mut self, row: &Row) {
        let ulid = &row.event.ulid;
        if row.event.detail_json.is_some() && row.detail.is_null() {
            self.gaps
                .insert(format!("the detail of event:{ulid} can't be read"));
        } else if row.detail.get("gitpulse_truncated").is_some() {
            self.cut = true;
            self.gaps
                .insert(format!("the detail of event:{ulid} was cut"));
        }
    }

    fn event(&mut self, ulid: &str) -> Result<Option<Row>, String> {
        let query = EventQuery {
            ulid: Some(ulid.to_string()),
            ..EventQuery::default()
        };
        Ok(self.rows(&query, 1, "one event", |_| true)?.pop())
    }

    /// The failure that is meant, or why there is none to examine.
    fn find(&mut self, target: Target) -> Result<Result<Failure, String>, String> {
        if let Target::Campaign(campaign, node) = target {
            return self.find_campaign(&campaign, node.as_deref());
        }
        if self.anchor.is_none() {
            return no_failure("this repository has no ledger, so there is nothing to look in");
        }
        match target {
            Target::Event(ulid) => match self.event(&ulid)? {
                Some(row) => self.failure_of(row).map(Ok),
                None => Err(format!(
                    "the ledger has no event {ulid}; old events are pruned"
                )),
            },
            Target::Session(name, subagent) => {
                let session = self.session_named(&name);
                let subagent = subagent.as_deref();
                match self.newest_failure(&session, subagent, 0, u64::MAX)? {
                    Some(row) => Ok(Ok(Failure::Row(Box::new(row)))),
                    None => Ok(Err(self.nothing_failed(&session, subagent)?)),
                }
            }
            Target::Handoff(id) => self.find_handoff(&id),
            Target::HandoffStep(id) => {
                let handoff = self.recorded_handoff(&id)?.ok_or_else(|| no_record(&id))?;
                Ok(Ok(Failure::Step(Box::new(handoff))))
            }
            Target::Newest => {
                // The newest page that holds one. An old transcript that was read late has high
                // row ids, so the choice within the page is by time.
                let (rows, all) = self.scan(&EventQuery::default(), 1, |row| {
                    row.failed() && row.event.action != trials::ACTION
                })?;
                match rows.into_iter().max_by_key(Row::order) {
                    Some(row) => self.failure_of(row).map(Ok),
                    None if all => no_failure("no failed event is recorded"),
                    None => no_failure(
                        "no failed event is among the newest ones; older ones were not searched",
                    ),
                }
            }
            Target::Campaign(..) => no_failure("no campaign was given"),
        }
    }

    /// The failure a row stands for: itself, or the handoff, statement, message or campaign step it
    /// is about.
    fn failure_of(&mut self, row: Row) -> Result<Failure, String> {
        if row.event.action == STEP_ACTION {
            if let Some(step) = self.campaign_row(&row) {
                return Ok(Failure::Step(Box::new(step)));
            }
        }
        if row.event.action.starts_with("agent.") {
            if let Some(link) = row.link() {
                let steps = self.agents(row.at_ms);
                if let Some(step) = steps.into_values().find(|step| step.is(&link)) {
                    return Ok(Failure::Step(Box::new(step)));
                }
            }
        }
        Ok(Failure::Row(Box::new(row)))
    }

    /// Why there is no failure of `session`, or of its subagent, to examine: none of its steps
    /// failed, or none was read, which says nothing of whether one did.
    fn nothing_failed(&mut self, session: &str, subagent: Option<&str>) -> Result<String, String> {
        let mut read = false;
        for id in self.ids_of(session) {
            let query = EventQuery {
                session_id: Some(id),
                ..EventQuery::default()
            };
            // A message or a state is no step: the bus and the hooks write those themselves.
            let (rows, all) = self.scan(&query, 1, |row| {
                transcript::ACTIONS.contains(&row.event.action.as_str()) && is_of(row, subagent)
            })?;
            // Where older rows were not read, it is not known that there is none.
            read |= !rows.is_empty() || !all;
        }
        let (whose, wrong) = match subagent {
            None => (
                "this session",
                "this names no session. Give the session_id of a waylode_ledger_events row, or a registered peer's peer_id, callsign or role",
            ),
            Some(_) => (
                "this subagent of the session",
                "subagent_id or session_id names another one",
            ),
        };
        if read {
            return Ok(format!(
                "no step of {whose} is recorded as failed; if its agent went quiet, waylode_wait_graph shows who waits for whom and waylode_watchdog_status shows stalls and loops"
            ));
        }
        let unknown_peers = match self.peers {
            Some(_) => "",
            None => {
                "; the list of agents could not be read, so a peer's name could not be looked up"
            }
        };
        Ok(format!(
            "the ledger has no step of {whose}, so whether one failed is not known: its transcript may not have been read yet, or {wrong}{unknown_peers}"
        ))
    }

    /// How many commands and edits passed after the step `row` of the same agent, or `None` when not
    /// all could be read. Agents go on after most failed calls.
    fn passed_since(&mut self, row: &Row) -> Result<Option<u64>, String> {
        let Some(session) = &row.event.session_id else {
            return Ok(None);
        };
        let session = self.session(session);
        let mut passed = 0;
        for action in [COMMAND, EDIT] {
            for id in self.ids_of(&session) {
                let query = EventQuery {
                    session_id: Some(id),
                    // A row is written after what it records.
                    since_ts: Some(ledger::ids::iso8601_utc(row.at_ms)),
                    ..action_query(action)
                };
                let (later, all) = self.scan(&query, ROWS_PER_ACTION, |later| {
                    later.at_ms > row.at_ms
                        && later.text("result") == Some("ok")
                        && later.text("subagent_id") == row.text("subagent_id")
                })?;
                if !all {
                    return Ok(None);
                }
                passed += later.len() as u64;
            }
        }
        Ok(Some(passed))
    }

    /// The newest failed step of `session`, or of its subagent, within the times given.
    fn newest_failure(
        &mut self,
        session: &str,
        subagent: Option<&str>,
        from: u64,
        until: u64,
    ) -> Result<Option<Row>, String> {
        let mut newest: Option<Row> = None;
        for action in [COMMAND, EDIT, TOOL_ERROR, TURN_ERROR] {
            let query = action_query(action);
            for id in self.ids_of(session) {
                let query = EventQuery {
                    session_id: Some(id),
                    ..query.clone()
                };
                let (rows, _) = self.scan(&query, 1, |row| {
                    row.failed() && (from..=until).contains(&row.at_ms) && is_of(row, subagent)
                })?;
                newest = rows.into_iter().chain(newest).max_by_key(Row::order);
            }
        }
        Ok(newest)
    }

    /// The ids `session` has rows under: its own, and its terminal's.
    fn ids_of(&self, session: &str) -> Vec<String> {
        let mut ids: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, own)| *own == session)
            .map(|(terminal, _)| terminal.clone())
            .collect();
        ids.sort();
        ids.insert(0, session.to_string());
        ids
    }

    /// The rows of `query` for every id `session` has.
    fn session_rows(
        &mut self,
        session: &str,
        query: EventQuery,
        what: &str,
        keep: impl Fn(&Row) -> bool,
    ) -> Result<Vec<Row>, String> {
        let mut all = Vec::new();
        for id in self.ids_of(session) {
            let query = EventQuery {
                session_id: Some(id),
                ..query.clone()
            };
            let what = format!("{what} of session {session}");
            all.extend(self.rows(&query, ROWS_PER_ACTION, &what, &keep)?);
        }
        Ok(all)
    }

    /// The failure of the work that was handed over: the receiver's newest failed step while it had
    /// the work, in any session it had, or else the handoff itself.
    fn find_handoff(&mut self, id: &str) -> Result<Result<Failure, String>, String> {
        let Some(handoff) = self.recorded_handoff(id)? else {
            return self.find_kickoff(id);
        };
        let declined = handoff.outcome == Outcome::Failed && handoff.standing.is_none();
        let mut newest: Option<Row> = None;
        for (receiver, from) in receivers(&handoff).into_iter().filter(|_| !declined) {
            let until = handoff
                .made_by
                .iter()
                .find(|(session, _)| *session == receiver)
                .map_or(u64::MAX, |(_, at)| *at);
            let found = self.newest_failure(&receiver, None, from, until)?;
            newest = found.into_iter().chain(newest).max_by_key(Row::order);
        }
        if let Some(row) = newest {
            return Ok(Ok(Failure::Row(Box::new(row))));
        }
        if handoff.outcome == Outcome::Failed {
            return Ok(Ok(Failure::Step(Box::new(handoff))));
        }
        Ok(Err(
            "neither this handoff nor a step of its receiver is recorded as failed".into(),
        ))
    }

    fn recorded_handoff(&mut self, id: &str) -> Result<Option<Step>, String> {
        let link = Link::new(LinkKind::Handoff, id).ok_or("handoff_id is not an id")?;
        self.agent_step(&link, u64::MAX)
    }

    /// The failure of work that was handed over without a record of the handoff, as a kickoff does:
    /// the messages about it say who took it and when its result came.
    fn find_kickoff(&mut self, id: &str) -> Result<Result<Failure, String>, String> {
        let mut about: Vec<Row> = self
            .agent_rows
            .iter()
            .filter(|row| row.event.action == MESSAGE && row.text("handoff_id") == Some(id))
            .cloned()
            .collect();
        about.sort_by_key(Row::order);
        if about.is_empty() {
            return Err(no_record(id));
        }
        // Every kickoff of a task has the same id, so there can be several: the latest counts. It asks
        // after a result came, or asks somebody else. None is left when its message was pruned.
        let is_result = |row: &Row| row.text("kind") == Some(RESULT_KIND);
        let mut attempt: Option<usize> = None;
        for (i, row) in about.iter().enumerate() {
            if !row.text("kind").is_some_and(opens) {
                continue;
            }
            let Some(before) = attempt else {
                attempt = Some(i);
                continue;
            };
            let asked = &about[before];
            if row.text("from_peer") == asked.text("from_peer")
                && (row.text("to_peer") != asked.text("to_peer")
                    || about[before..i].iter().any(is_result))
            {
                attempt = Some(i);
            }
        }
        let asked = attempt.map(|i| &about[i]);
        let later = &about[attempt.map_or(0, |i| i + 1)..];
        let offerer = asked.and_then(|row| row.text("from_peer"));
        let result = later.iter().rposition(|row| {
            is_result(row) && (asked.is_none() || row.text("from_peer") != offerer)
        });
        let worker = asked.and_then(|row| row.text("to_peer"));
        let wrote = later.iter().rev().find(|row| {
            worker.is_some()
                && row.text("from_peer") == worker
                && row.text("from_session").is_some()
        });
        let receiver = result
            .and_then(|i| later[i].text("from_session"))
            .or_else(|| wrote.and_then(|row| row.text("from_session")))
            .or_else(|| asked.and_then(|row| row.text("to_session")));
        let Some(receiver) = receiver else {
            return no_failure("this work was handed over by a kickoff, and no message says which session took it; ask by its session_id");
        };
        // An answer to the result, as to one that says `blocked`, lets the work go on.
        let goes_on = |i: usize| {
            offerer.is_some()
                && later[i + 1..]
                    .iter()
                    .any(|row| row.text("from_peer") == offerer)
        };
        let until = result
            .filter(|i| !goes_on(*i))
            .map_or(u64::MAX, |i| later[i].at_ms);
        let from = asked.map_or(0, |row| row.at_ms);
        let receiver = self.session(receiver);
        match self.newest_failure(&receiver, None, from, until)? {
            Some(row) => Ok(Ok(Failure::Row(Box::new(row)))),
            None => no_failure("this work was handed over by a kickoff, and no step of its receiver is recorded as failed"),
        }
    }

    fn find_campaign(
        &mut self,
        campaign: &str,
        node: Option<&str>,
    ) -> Result<Result<Failure, String>, String> {
        let Some(supervisor) = load_supervisor(&self.repo, campaign).map_err(|e| e.to_string())?
        else {
            // The record may be gone and its rows not.
            let row = self
                .campaign_rows(campaign, node)?
                .into_iter()
                .min_by_key(Row::order);
            let step = row.and_then(|row| self.campaign_row(&row));
            return match step {
                Some(step) => Ok(Ok(Failure::Step(Box::new(step)))),
                None => Err(format!("there is no campaign {campaign}")),
            };
        };
        let nodes = &supervisor.dag.nodes;
        let node = match node {
            Some(id) => Some(
                nodes
                    .iter()
                    .find(|node| node.id == id)
                    .ok_or_else(|| format!("campaign {campaign} has no step {id}"))?,
            ),
            None => nodes
                .iter()
                .find(|node| node.status == NodeStatus::Failed)
                .or_else(|| nodes.iter().find(|node| node.status == NodeStatus::Blocked)),
        };
        let id = node.map(|node| format!("{campaign}/{}", node.id));
        self.campaigns
            .insert(campaign.to_string(), Some(supervisor));
        Ok(match id.and_then(|id| self.campaign_node(&id)) {
            Some(step) => Ok(Failure::Step(Box::new(step))),
            None => Err("no step of this campaign is recorded as failed".into()),
        })
    }

    /// The rows of the failed steps of `campaign`, or of its step `node` however it ended.
    fn campaign_rows(&mut self, campaign: &str, node: Option<&str>) -> Result<Vec<Row>, String> {
        let query = EventQuery {
            object: node.map(|node| format!("{campaign}/{node}")),
            ..action_query(STEP_ACTION)
        };
        self.rows(&query, ROWS_PER_ACTION, STEP_ACTION, |row| {
            row.text("campaign_id") == Some(campaign) && (node.is_some() || row.failed())
        })
    }

    /// The campaign step that a `campaign.step` row is about: from the campaign's record, or from
    /// the row when there is none.
    fn campaign_row(&mut self, row: &Row) -> Option<Step> {
        let id = row.event.object.as_deref()?;
        let mut step = match self.campaign_node(id) {
            Some(step) => step,
            None => {
                self.gaps.insert(format!(
                    "the record of campaign:{id} can't be read, so its tool calls and its error are not known"
                ));
                row_of_a_step(row, &mut self.gaps)?
            }
        };
        step.session = step.session.map(|session| self.session(&session));
        step.aliases.extend(row.link());
        Some(step)
    }

    /// Everything behind `failure`.
    fn trace(&mut self, failure: Failure) -> Result<Trace, String> {
        let failed_row = match &failure {
            Failure::Row(row) => Some(row.event.id),
            Failure::Step(_) => None,
        };
        let (link, until) = match &failure {
            Failure::Row(row) => (
                row.link().ok_or("the event's ulid can't be read")?,
                row.at_ms,
            ),
            Failure::Step(step) => (step.id.clone(), step.at_ms.max(latest(step))),
        };
        let agents = self.agents(until);
        let mut steps: BTreeMap<Link, Step> = BTreeMap::new();
        let mut queue: VecDeque<(Visit, u32)> = VecDeque::new();
        let mut extra = None;
        match failure {
            Failure::Step(step) => {
                queue.extend(behind(&step).map(|visit| (visit, 1)));
                steps.insert(step.id.clone(), *step);
            }
            Failure::Row(row) => match &row.event.session_id {
                Some(session) => {
                    queue.push_back((Visit::Session(self.session(session), until), 0));
                    extra = Some(*row);
                }
                None => {
                    if let Some(step) = plain_step(&row, &mut self.gaps) {
                        queue.extend(behind(&step).map(|visit| (visit, 1)));
                        steps.insert(step.id.clone(), step);
                    }
                }
            },
        }

        let mut read: BTreeMap<String, u64> = BTreeMap::new();
        let mut looked_up: HashSet<Link> = HashSet::new();
        while let Some((visit, hop)) = next_visit(&mut queue) {
            if hop > analyze::MAX_HOPS {
                self.cut = true;
                self.gaps.insert(format!(
                    "links more than {} steps back were not followed",
                    analyze::MAX_HOPS
                ));
                continue;
            }
            match visit {
                Visit::Session(session, at) => {
                    let at = at.min(until);
                    let before = read.get(&session).copied();
                    if before.is_some_and(|before| before >= at) {
                        continue;
                    }
                    if before.is_none() && read.len() >= MAX_SESSIONS {
                        self.cut = true;
                        self.gaps.insert(format!(
                            "more than {MAX_SESSIONS} sessions are behind this failure; the others were not read"
                        ));
                        continue;
                    }
                    read.insert(session.clone(), at);
                    for step in self.session_steps(&session, at, extra.take(), failed_row)? {
                        queue.extend(
                            step.causes
                                .iter()
                                .map(|cause| (Visit::Link(cause.clone()), hop + 1)),
                        );
                        steps.insert(step.id.clone(), step);
                    }
                    let mut received: Vec<(u64, &Link)> = agents
                        .values()
                        .filter_map(|step| {
                            let times = step.delivered.iter().filter(|(to, _)| *to == session);
                            let in_time = times.map(|(_, when)| *when).filter(|when| *when <= at);
                            Some((in_time.max()?, &step.id))
                        })
                        .collect();
                    // The newest first, since only so many links are followed.
                    received.sort_unstable();
                    queue.extend(
                        received
                            .into_iter()
                            .rev()
                            .map(|(_, id)| (Visit::Link(id.clone()), hop + 1)),
                    );
                }
                Visit::Link(link) => {
                    if !looked_up.insert(link.clone()) || steps.contains_key(&link) {
                        continue;
                    }
                    if looked_up.len() > MAX_LOOKUPS {
                        self.cut = true;
                        self.gaps.insert(format!(
                            "more than {MAX_LOOKUPS} links are behind this failure; the others were not followed"
                        ));
                        continue;
                    }
                    let known = agents
                        .get(&link)
                        .or_else(|| agents.values().find(|step| step.is(&link)));
                    let step = match known {
                        Some(step) => Some(step.clone()),
                        None => self.look_up(&link, until)?,
                    };
                    if let Some(step) = step {
                        // Who only wrote a message is farther away than who handed over the work.
                        let hop = hop + u32::from(link.kind == LinkKind::Message);
                        queue.extend(behind(&step).map(|visit| (visit, hop + 1)));
                        steps.insert(step.id.clone(), step);
                    } else if link.kind == LinkKind::Session {
                        queue.push_back((Visit::Session(self.session(&link.id), until), hop + 1));
                    }
                }
            }
        }

        for call in self.campaign_calls(&link, &steps) {
            steps.entry(call.id.clone()).or_insert(call);
        }
        self.drop_kickoffs(&mut steps);
        self.note_unnamed_sessions(&agents, &steps, until);
        // A row that became part of another step is that step.
        let merged: HashSet<Link> = steps
            .values()
            .flat_map(|step| step.aliases.iter().cloned())
            .collect();
        steps.retain(|id, _| !merged.contains(id));
        for cause in steps.values_mut().flat_map(|step| &mut step.causes) {
            if cause.kind == LinkKind::Session {
                cause.id = self.session(&cause.id);
            }
        }
        taint(&mut steps);
        let mut trace = Trace {
            failure: link.clone(),
            steps: steps.into_values().collect(),
            gaps: Vec::new(),
        };
        if let Some(step) = trace.steps.iter().find(|step| step.is(&link)) {
            trace.failure = step.id.clone();
        }
        // The walk is over: one read of edits and one of replays are left.
        self.reserved = PAGES_PER_READ;
        self.add_neighbours(&mut trace)?;
        Ok(trace)
    }

    /// The step that `link` names, when it is not a session's and was not among the newest rows.
    fn look_up(&mut self, link: &Link, until: u64) -> Result<Option<Step>, String> {
        match link.kind {
            LinkKind::Event => {
                let row = self.event(&link.id)?;
                Ok(row
                    .and_then(|row| plain_step(&row, &mut self.gaps))
                    .map(|mut step| {
                        step.session = step.session.map(|session| self.session(&session));
                        step
                    }))
            }
            LinkKind::Handoff | LinkKind::Statement | LinkKind::Message => {
                self.older_agent_step(link, until)
            }
            LinkKind::CampaignNode => match self.campaign_node(&link.id) {
                Some(step) => Ok(Some(step)),
                None => {
                    let Some((campaign, node)) = link.id.split_once('/') else {
                        return Ok(None);
                    };
                    let rows = self.campaign_rows(campaign, Some(node))?;
                    let row = rows.into_iter().max_by_key(Row::order);
                    Ok(row.and_then(|row| self.campaign_row(&row)))
                }
            },
            // A turn or a call is named by a step of its own session, or by nothing.
            LinkKind::Session | LinkKind::Prompt | LinkKind::ToolCall => Ok(None),
        }
    }

    fn campaign_node(&mut self, id: &str) -> Option<Step> {
        let (campaign, node) = id.split_once('/')?;
        if !self.campaigns.contains_key(campaign) {
            let supervisor = load_supervisor(&self.repo, campaign).unwrap_or_else(|e| {
                self.gaps.insert(format!(
                    "campaign {campaign} can't be read: {}",
                    one_line(&e.to_string())
                ));
                None
            });
            self.campaigns.insert(campaign.to_string(), supervisor);
        }
        let supervisor = self.campaigns.get(campaign)?.as_ref()?;
        let node = supervisor.dag.nodes.iter().find(|n| n.id == node)?;
        let mut step = campaign_step(supervisor, node, &mut self.gaps)?;
        step.session = step.session.map(|session| self.session(&session));
        for (session, _) in &mut step.made_by {
            *session = self.session(session);
        }
        Some(step)
    }

    /// The tool calls that the campaign kept of the agent of its step `link`, when that is what
    /// failed. The ledger's own row of a call says more and takes its place.
    fn campaign_calls(&mut self, link: &Link, steps: &BTreeMap<Link, Step>) -> Vec<Step> {
        let Some(failed) = steps
            .get(link)
            .filter(|_| link.kind == LinkKind::CampaignNode)
        else {
            return Vec::new();
        };
        let evidence = link.id.split_once('/').and_then(|(campaign, node)| {
            evidence_of(self.campaigns.get(campaign)?.as_ref()?, node)
        });
        let (Some(evidence), Some(session)) = (evidence, &failed.session) else {
            return Vec::new();
        };
        if evidence.tools_dropped > 0 {
            self.cut = true;
            self.gaps.insert(format!(
                "{} tool calls of {link} were not kept: only the first and the last ones are",
                evidence.tools_dropped
            ));
        }
        evidence
            .tools
            .iter()
            .filter_map(|call| call_step(call, session, link))
            .collect()
    }

    /// A kickoff has a handoff's thread and no record, so the thread's name is no lost cause. A
    /// handoff that its sender worked under had a record, and stays one.
    fn drop_kickoffs(&self, steps: &mut BTreeMap<Link, Step>) {
        let worked_under: HashSet<Link> = self
            .agent_rows
            .iter()
            .filter(|row| row.event.action == MESSAGE)
            .flat_map(|row| links::read(&row.detail).0)
            .collect();
        let known: HashSet<Link> = steps.keys().cloned().collect();
        for step in steps.values_mut() {
            if matches!(step.id.kind, LinkKind::Message | LinkKind::Statement) {
                step.causes.retain(|cause| {
                    cause.kind != LinkKind::Handoff
                        || known.contains(cause)
                        || worked_under.contains(cause)
                });
            }
        }
    }

    /// Counts what was sent between agents and does not say which session it came from or went to:
    /// neither end can then be followed.
    fn note_unnamed_sessions(
        &mut self,
        agents: &BTreeMap<Link, Step>,
        steps: &BTreeMap<Link, Step>,
        until: u64,
    ) {
        let between = |step: &&Step| {
            matches!(
                step.id.kind,
                LinkKind::Message | LinkKind::Handoff | LinkKind::Statement
            )
        };
        // A person has no session.
        let by_an_agent: HashSet<Link> = self
            .agent_rows
            .iter()
            .filter(|row| row.event.actor_kind == "agent")
            .filter_map(Row::link)
            .collect();
        let unsent = steps
            .values()
            .filter(between)
            .filter(|step| step.made_by.is_empty())
            .filter(|step| {
                step.aliases
                    .first()
                    .is_some_and(|row| by_an_agent.contains(row))
            })
            .count();
        if unsent > 0 {
            self.gaps.insert(format!(
                "{unsent} messages, handoffs or statements behind this failure don't say which session made them, so what that agent did is not known"
            ));
        }
        let adrift = agents
            .values()
            .filter(|step| matches!(step.id.kind, LinkKind::Message | LinkKind::Handoff))
            .filter(|step| step.at_ms <= until && step.delivered.is_empty())
            .count();
        if adrift > 0 {
            self.gaps.insert(format!(
                "{adrift} messages or handoffs before this failure don't say which session they went to, so whether this agent got them is not known"
            ));
        }
    }

    /// The steps `session` took up to `until`, each with the inputs in force when it ran. `extra`
    /// is a row that has to be among them.
    fn session_steps(
        &mut self,
        session: &str,
        until: u64,
        extra: Option<Row>,
        failed_row: Option<i64>,
    ) -> Result<Vec<Step>, String> {
        let own = extra
            .as_ref()
            .map(|row| row.text("subagent_id").map(str::to_string));
        let late = std::cell::Cell::new(0usize);
        let in_time = |row: &Row| {
            let after = row.at_ms > until;
            // Lines of one transcript are recorded in the order they were written.
            let before = failed_row.is_some_and(|failed| row.event.id < failed);
            if after && before && own == Some(row.text("subagent_id").map(str::to_string)) {
                late.set(late.get() + 1);
            }
            !after
        };
        let mut rows: BTreeMap<String, Row> = BTreeMap::new();
        let mut add = |found: Vec<Row>| {
            for row in found {
                rows.entry(row.event.ulid.clone()).or_insert(row);
            }
        };
        for action in SESSION_ACTIONS {
            // A terminal's own rows are not written in a transcript's order.
            add(
                self.session_rows(session, action_query(action), action, |row| match action {
                    STATE => row.at_ms <= until,
                    _ => in_time(row),
                })?,
            );
        }
        self.dated_after += late.get();
        add(extra.into_iter().collect());
        // An error is dated when the result came, which can be after the call it belongs to.
        let calls: HashSet<String> = rows
            .values()
            .filter_map(|row| row.text("tool_use_id").map(str::to_string))
            .collect();
        let errors = self.session_rows(session, action_query(TOOL_ERROR), TOOL_ERROR, |row| {
            row.at_ms <= until
                || row
                    .event
                    .object
                    .as_ref()
                    .is_some_and(|id| calls.contains(id))
        })?;
        for row in errors {
            rows.entry(row.event.ulid.clone()).or_insert(row);
        }
        let mut rows: Vec<Row> = rows.into_values().collect();
        // A response's row can have the time of a call it made and is written after it: the call ran
        // on the model that the response names.
        rows.sort_by_key(|row| (row.at_ms, row.event.action != USAGE, row.event.id));
        Ok(steps_of(session, &rows, &mut self.gaps))
    }

    /// The steps of other sessions that changed files of the failing checkout since the failed step
    /// last passed, or else since the last step that passed. They are behind no link, so they are
    /// looked for.
    fn add_neighbours(&mut self, trace: &mut Trace) -> Result<(), String> {
        let Some((from, until)) = analyze::window(trace) else {
            return Ok(());
        };
        let Some(failed) = trace.steps.iter().find(|step| step.id == trace.failure) else {
            return Ok(());
        };
        let (own, worktree) = (failed.session.clone(), failed.worktree.clone());
        let known: HashSet<Link> = trace.steps.iter().map(|step| step.id.clone()).collect();
        let query = EventQuery {
            worktree_path: worktree.clone(),
            // A row is written after what it records, so older rows can't be in the window.
            since_ts: Some(ledger::ids::iso8601_utc(from)),
            ..action_query(EDIT)
        };
        let rows = self.rows(&query, ROWS_PER_ACTION, "edits of other sessions", |row| {
            (from..=until).contains(&row.at_ms) && row.event.worktree_path == worktree
        })?;
        for row in rows {
            let Some(mut step) = plain_step(&row, &mut self.gaps) else {
                continue;
            };
            step.session = step.session.map(|session| self.session(&session));
            let of_another = step.session.is_some() && step.session != own;
            if step.changes_code && of_another && !known.contains(&step.id) {
                step.causes.clear();
                trace.steps.push(step);
            }
        }
        Ok(())
    }

    /// The handoffs, statements and messages among the rows that were read, as they stood at
    /// `until`. What is known of a statement is what is known today: a refutation counts whenever
    /// it came.
    fn agents(&mut self, until: u64) -> BTreeMap<Link, Step> {
        let rows = std::mem::take(&mut self.agent_rows);
        let steps = agent_steps(&rows, until, &self.sessions, &mut self.gaps);
        self.agent_rows = rows;
        steps
    }

    /// One handoff, statement or message, also one older than the rows that were read.
    fn agent_step(&mut self, link: &Link, until: u64) -> Result<Option<Step>, String> {
        if let Some(step) = self.agents(until).remove(link) {
            return Ok(Some(step));
        }
        self.older_agent_step(link, until)
    }

    /// The same when it is known not to be among the rows that were read.
    fn older_agent_step(&mut self, link: &Link, until: u64) -> Result<Option<Step>, String> {
        let action = match link.kind {
            LinkKind::Handoff => HANDOFF,
            LinkKind::Statement => STATEMENT,
            _ => MESSAGE,
        };
        let query = EventQuery {
            object: Some(link.id.clone()),
            ..action_query(action)
        };
        let rows = self.rows(&query, ROWS_PER_ACTION, action, |_| true)?;
        Ok(agent_steps(&rows, until, &self.sessions, &mut self.gaps).remove(link))
    }

    /// The recorded replays of the trace's failure, and whether those are all.
    fn trials(&mut self, trace: &Trace) -> Result<(Vec<Trial>, bool), String> {
        self.reserved = 0;
        let query = EventQuery {
            object: Some(trace.failure.to_string()),
            ..action_query(trials::ACTION)
        };
        let (rows, all) = self.newest(&query, ROWS_PER_ACTION, trials::ACTION, |_| true)?;
        let mut trials = Vec::new();
        for row in rows {
            match Trial::from_detail(&row.detail, row.at_ms) {
                Some(trial) => trials.push(trial),
                None => {
                    self.gaps.insert(format!(
                        "the replay in event:{} can't be read",
                        row.event.ulid
                    ));
                }
            }
        }
        Ok((trials, all))
    }
}

fn no_failure(why: &str) -> Result<Result<Failure, String>, String> {
    Ok(Err(why.to_string()))
}

fn no_record(handoff: &str) -> String {
    format!("the ledger has no record of handoff {handoff}")
}

/// Whether `row` is of `subagent`; without one, every row of the session counts.
fn is_of(row: &Row, subagent: Option<&str>) -> bool {
    subagent.is_none_or(|id| row.text("subagent_id") == Some(id))
}

/// The sessions its receiver had while it held the handoff `step`, each with the time the work was
/// taken. A result also goes back to the offerer, who is no receiver.
fn receivers(step: &Step) -> Vec<(String, u64)> {
    let mut receivers = step.delivered.clone();
    let first = receivers.first().cloned();
    receivers
        .retain(|entry| Some(entry) == first.as_ref() || Some(&entry.0) != step.session.as_ref());
    receivers
}

/// What the walk looks at next.
enum Visit {
    /// A session's steps, up to a time.
    Session(String, u64),
    Link(Link),
}

/// The nearest first, so that what is directly behind the failure is read before the limits of a walk
/// are reached. Of what is as near: links, messages after the others, and then the session that is
/// needed up to the latest time, so that one is read once and not again for each message it sent.
/// It is read at once up to the latest time it is waited for, also by something farther away.
fn next_visit(queue: &mut VecDeque<(Visit, u32)>) -> Option<(Visit, u32)> {
    let next = (0..queue.len()).min_by_key(|i| match &queue[*i] {
        (Visit::Link(link), hop) => (*hop, u8::from(link.kind == LinkKind::Message), Reverse(0)),
        (Visit::Session(_, at), hop) => (*hop, 2, Reverse(*at)),
    });
    let (mut visit, hop) = queue.remove(next?)?;
    if let Visit::Session(name, at) = &mut visit {
        for (other, _) in queue.iter() {
            if let Visit::Session(same, later) = other {
                if *same == *name {
                    *at = (*at).max(*later);
                }
            }
        }
    }
    Some((visit, hop))
}

/// What is directly behind a step that is not read with its session.
fn behind(step: &Step) -> impl Iterator<Item = Visit> + '_ {
    let own = step
        .session
        .iter()
        .filter(|_| step.made_by.is_empty())
        .map(|session| Visit::Session(session.clone(), step.at_ms));
    let made_by = step
        .made_by
        .iter()
        .map(|(session, at)| Visit::Session(session.clone(), *at));
    let causes = step.causes.iter().cloned().map(Visit::Link);
    causes.chain(made_by).chain(own)
}

/// The latest time a step names.
fn latest(step: &Step) -> u64 {
    step.made_by.iter().map(|(_, at)| *at).max().unwrap_or(0)
}

fn action_query(action: &str) -> EventQuery {
    EventQuery {
        action: Some(action.to_string()),
        ..EventQuery::default()
    }
}

/// `text` as one line of at most [`MAX_LABEL_BYTES`], with the length when it was cut, so that two
/// long commands that begin alike are not taken for one.
fn one_line(text: &str) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if line.len() <= MAX_LABEL_BYTES {
        return line;
    }
    let keep = line.floor_char_boundary(MAX_LABEL_BYTES - 40);
    format!("{}... [{} bytes]", &line[..keep], line.len())
}

/// The links of a row; those that were lost become a gap.
fn causes_of(row: &Row, gaps: &mut BTreeSet<String>) -> Vec<Link> {
    let (causes, dropped) = links::read(&row.detail);
    if dropped > 0 {
        gaps.insert(format!(
            "{dropped} causes of event:{} were not kept or can't be read",
            row.event.ulid
        ));
    }
    causes
}

/// How the thing a row records ended.
///
/// A transcript's call whose result was never read is `ok` in the column and has no `result` in the
/// detail, so for a session's rows the detail is asked and a missing word is "unknown".
fn outcome_of(row: &Row) -> Outcome {
    match row.event.outcome.as_str() {
        "failed" | "blocked" => Outcome::Failed,
        _ if row.event.action.starts_with("session.") => match row.text("result") {
            Some("ok") => Outcome::Ok,
            Some("error") => Outcome::Failed,
            _ => Outcome::Unknown,
        },
        "ok" => Outcome::Ok,
        _ => Outcome::Unknown,
    }
}

/// A row as a step, without the inputs in force. `None` for a row without a usable ulid.
fn plain_step(row: &Row, gaps: &mut BTreeSet<String>) -> Option<Step> {
    let mut step = Step::new(row.link()?, row.at_ms);
    let object = row.event.object.as_deref().unwrap_or("");
    let tool = row.text("tool").map(|tool| format!("{tool}: "));
    let tool = tool.unwrap_or_default();
    step.seq = row.event.id;
    step.session.clone_from(&row.event.session_id);
    step.subagent = row.text("subagent_id").map(str::to_string);
    step.worktree.clone_from(&row.event.worktree_path);
    step.outcome = outcome_of(row);
    step.error_class = row
        .text("error_class")
        .and_then(ErrorClass::parse)
        // The gate refused it, so it never ran.
        .or((row.event.outcome == "blocked").then_some(ErrorClass::PermissionDenied));
    step.causes = causes_of(row, gaps);
    step.label = one_line(&match row.event.action.as_str() {
        COMMAND | EDIT => format!("{tool}{object}"),
        TOOL_ERROR => format!("{tool}call failed"),
        TURN_ERROR => "a request to the model failed".to_string(),
        action => format!("{action} {object}"),
    });
    // An error's own row says which tool failed and not at what; a failed turn's, neither.
    step.names_call = !matches!(row.event.action.as_str(), TOOL_ERROR | TURN_ERROR);
    step.is_call = row.event.action != TURN_ERROR;
    // An edit that failed or was refused changed nothing; one whose result is not known may have.
    step.changes_code = row.event.action == EDIT && step.outcome != Outcome::Failed;
    step.only_inputs = matches!(row.event.action.as_str(), CONTEXT | USAGE | STATE);
    if let Some(call) = row.text("tool_use_id") {
        step.aliases.extend(Link::new(LinkKind::ToolCall, call));
    }
    if row.event.action == TOOL_ERROR {
        step.outcome = Outcome::Failed;
        step.aliases.extend(Link::new(LinkKind::ToolCall, object));
    }
    if row.event.action == CONTEXT {
        let prompt = row.text("prompt_id");
        step.aliases
            .extend(prompt.and_then(|id| Link::new(LinkKind::Prompt, id)));
    }
    if let Some(inputs) = row.detail.get("inputs") {
        let by = ShownBy::parse(row.text("shown_by").unwrap_or_default());
        step.inputs = InForce::of(by, &InputSet::from_json(inputs));
    }
    Some(step)
}

/// The rows of one session, sorted, as steps. What a row shows of the inputs holds for the later
/// steps of the same agent (the session's own, or one subagent) until another row shows otherwise.
/// An error's row joins the call it belongs to.
fn steps_of(session: &str, rows: &[Row], gaps: &mut BTreeSet<String>) -> Vec<Step> {
    let agent = |row: &Row| row.text("subagent_id").map(str::to_string);
    let mut in_force: HashMap<Option<String>, InForce> = HashMap::new();
    let mut calls: HashMap<String, usize> = HashMap::new();
    let mut steps: Vec<Step> = Vec::new();
    for row in rows {
        let Some(mut step) = plain_step(row, gaps) else {
            continue;
        };
        step.session = Some(session.to_string());
        let inputs = in_force.entry(agent(row)).or_default();
        if row.event.action == USAGE {
            // `<synthetic>` and the like are the host's own messages.
            let model = row.text("model").filter(|model| !model.starts_with('<'));
            let Some(model) = model else { continue };
            // Codex: the usage of a response repeats the model of its turn, which has a row.
            if inputs
                .get_by(InputKind::Model, ShownBy::TurnContext)
                .is_some()
            {
                continue;
            }
            // The model as the host was asked for it can be spelled apart from a response's, so a
            // response is compared with the one before it.
            let (kind, by) = (InputKind::Model, ShownBy::Response);
            let before = inputs.get_by(kind, by).map(str::to_string);
            let mut named = InputSet::default();
            named.plain(kind, model);
            inputs.show(by, &named);
            if before.is_none() || before.as_deref() == inputs.get_by(kind, by) {
                continue;
            }
            step.label = one_line(&format!("model in use: {model}"));
        }
        let by = ShownBy::parse(row.text("shown_by").unwrap_or_default());
        let unread = row.detail.get("unread").and_then(Value::as_array);
        for kind in unread.into_iter().flatten().filter_map(Value::as_str) {
            if let Some(kind) = InputKind::parse(kind) {
                inputs.forget(kind, by);
            }
        }
        if let Some(shown) = row.detail.get("inputs") {
            inputs.show(by, &InputSet::from_json(shown));
        }
        if row.event.action == CONTEXT {
            let seen: Vec<String> = step
                .inputs
                .sources()
                .map(|(kind, by)| match (kind.as_str(), by.as_str()) {
                    (kind, by) if kind == by => kind.to_string(),
                    (kind, by) => format!("{kind} ({by})"),
                })
                .collect();
            step.label = format!("inputs seen: {}", seen.join(", "));
        }
        step.inputs = inputs.clone();
        if row.event.action == TOOL_ERROR {
            let call = row.event.object.as_deref().and_then(|id| calls.get(id));
            if let Some(call) = call.and_then(|call| steps.get_mut(*call)) {
                call.outcome = Outcome::Failed;
                call.changes_code = false;
                call.error_class = call.error_class.or(step.error_class);
                call.aliases.push(step.id);
                for cause in step.causes {
                    if !call.causes.contains(&cause) {
                        call.causes.push(cause);
                    }
                }
                continue;
            }
        } else if let Some(call) = row.text("tool_use_id") {
            calls.insert(call.to_string(), steps.len());
        }
        steps.push(step);
    }
    steps
}

/// The handoffs, statements and messages that `rows` record, one step for each.
fn agent_steps(
    rows: &[Row],
    until: u64,
    sessions: &HashMap<String, String>,
    gaps: &mut BTreeSet<String>,
) -> BTreeMap<Link, Step> {
    let mut sorted: Vec<&Row> = rows.iter().collect();
    sorted.sort_by_key(|row| row.order());
    let mut steps: BTreeMap<Link, Step> = BTreeMap::new();
    // Statements of which only a review was read, and whether a result made them.
    let mut undated: Vec<(Link, bool)> = Vec::new();
    // Handoffs that were accepted by `until`.
    let mut accepted: HashSet<Link> = HashSet::new();
    for row in sorted {
        let (kind, key) = match row.event.action.as_str() {
            HANDOFF => (LinkKind::Handoff, "handoff_id"),
            STATEMENT => (LinkKind::Statement, "statement_id"),
            _ => (LinkKind::Message, "msg_id"),
        };
        let id = row.text(key).or(row.event.object.as_deref());
        let Some(link) = id.and_then(|id| Link::new(kind, id)) else {
            gaps.insert(format!(
                "event:{} names nothing that can be read",
                row.event.ulid
            ));
            continue;
        };
        let own = |name: &str| {
            sessions
                .get(name)
                .map_or_else(|| name.to_string(), Clone::clone)
        };
        let session = |key: &str| row.text(key).map(own);
        let (from, to) = (session("from_session"), session("to_session"));
        let status = row.text("status").or(row.text("kind")).unwrap_or("");
        let is_new = !steps.contains_key(&link);
        let step = steps
            .entry(link.clone())
            .or_insert_with(|| Step::new(link, row.at_ms));
        step.aliases.extend(row.link());
        if is_new {
            step.seq = row.event.id;
            step.session.clone_from(&from);
            step.made_by
                .extend(from.clone().map(|session| (session, row.at_ms)));
            step.label = one_line(&format!("{} {}", kind.as_str(), step.id.id));
        }
        match kind {
            LinkKind::Handoff => {
                // Every row names both ends. The offerer's session may be known only later, and
                // the session that accepted is not always the one the offer was sent to.
                if step.made_by.is_empty() {
                    step.session.clone_from(&from);
                    step.made_by
                        .extend(from.map(|session| (session, step.at_ms)));
                }
                let offerer = step.session.clone();
                let in_time = row.at_ms <= until;
                let accepts = status == "accepted" && in_time;
                if accepts {
                    accepted.insert(step.id.clone());
                }
                // A receiver can go on in another session, and the rows after that name that one.
                // It took the work when the first one did: a later row that names it says only
                // that the work was still its own.
                let goes_on = matches!(status, "in_progress" | "blocked" | "completed" | "failed")
                    && (in_time || accepted.contains(&step.id));
                let later = row.detail.get("later_sessions").and_then(Value::as_array);
                let later = later.into_iter().flatten().filter_map(Value::as_str);
                let named = to.map(|to| (to, accepts)).into_iter();
                for (receiver, accepts) in named.chain(later.map(|name| (own(name), false))) {
                    if step.delivered.iter().any(|(known, _)| *known == receiver) {
                        continue;
                    }
                    match step.delivered.first().map(|(_, at)| *at) {
                        None => step.delivered.push((receiver, step.at_ms)),
                        // Not always the one the offer was sent to.
                        Some(_) if accepts => step.delivered = vec![(receiver, row.at_ms)],
                        Some(at) if goes_on => step.delivered.push((receiver, at)),
                        Some(_) => {}
                    }
                }
                if row.at_ms > until {
                    continue;
                }
                step.label = one_line(&format!("handoff {}: {status}", step.id.id));
                step.causes.extend(causes_of(row, gaps));
                let ended = match status {
                    "completed" => Outcome::Ok,
                    "failed" => Outcome::Failed,
                    "declined" => {
                        // Its receiver took nothing of it; its offerer goes on without the work.
                        step.outcome = Outcome::Failed;
                        step.delivered = offerer
                            .map(|session| (session, row.at_ms))
                            .into_iter()
                            .collect();
                        continue;
                    }
                    _ => continue,
                };
                step.outcome = ended;
                let verified = row.detail.get("verified").and_then(Value::as_bool);
                step.standing = Some(if verified == Some(true) {
                    Standing::Verified
                } else {
                    Standing::Unverified
                });
                // Its result goes back: the receiver's work is now behind what the offerer does.
                step.delivered = receivers(step);
                step.made_by.truncate(1);
                let received = step.delivered.iter();
                step.made_by
                    .extend(received.map(|(session, _)| (session.clone(), row.at_ms)));
                step.delivered
                    .extend(offerer.map(|session| (session, row.at_ms)));
            }
            LinkKind::Statement => {
                step.standing = Standing::parse(status).or(step.standing);
                if !is_new {
                    continue;
                }
                if row.text("event") == Some("reviewed") {
                    let of_result = row.text("side") == Some("result");
                    undated.push((step.id.clone(), of_result));
                }
                step.causes = causes_of(row, gaps);
                let derived = row.detail.get("derived_from").and_then(Value::as_array);
                for id in derived.into_iter().flatten().filter_map(Value::as_str) {
                    let source = Link::parse(id).or_else(|| Link::new(LinkKind::Statement, id));
                    step.causes
                        .extend(source.filter(|source| !step.causes.contains(source)));
                }
                // It also travels with its handoff, below, whose receiver may be known later.
                step.delivered
                    .extend(to.map(|session| (session, row.at_ms)));
            }
            _ => {
                step.causes.extend(causes_of(row, gaps));
                let handoff = row.text("handoff_id");
                step.causes
                    .extend(handoff.and_then(|id| Link::new(LinkKind::Handoff, id)));
                step.delivered
                    .extend(to.map(|session| (session, row.at_ms)));
            }
        }
    }
    for (statement, of_result) in undated {
        // The row of when it was made is older than the ones that were read, or gone. It was made
        // when its handoff was, or the result of that.
        let handoff = steps.get(&statement).and_then(|step| {
            let of = step.causes.iter().find(|c| c.kind == LinkKind::Handoff)?;
            steps.get(of)
        });
        let Some(at) = handoff.map(|handoff| match handoff.made_by.last() {
            Some((_, ended)) if of_result => *ended,
            _ => handoff.at_ms,
        }) else {
            continue;
        };
        if let Some(step) = steps.get_mut(&statement) {
            step.at_ms = at;
            for (_, when) in step.made_by.iter_mut().chain(&mut step.delivered) {
                *when = at;
            }
        }
    }
    for row in rows {
        if row.event.action != STATEMENT {
            continue;
        }
        let statement = row
            .text("statement_id")
            .or(row.event.object.as_deref())
            .and_then(|id| Link::new(LinkKind::Statement, id));
        let handoff = row
            .text("handoff_id")
            .and_then(|id| Link::new(LinkKind::Handoff, id));
        let (Some(statement), Some(handoff)) = (statement, handoff) else {
            continue;
        };
        if steps.get(&statement).is_none_or(|step| step.at_ms > until) {
            continue;
        }
        if let Some(handoff) = steps.get_mut(&handoff) {
            if !handoff.causes.contains(&statement) {
                handoff.causes.push(statement);
            }
        }
    }
    for step in steps.values_mut() {
        step.causes.sort();
        step.causes.dedup();
    }
    steps
}

/// Marks every statement that rests on a refuted one, through any number of steps. The ledger says
/// of each only what was found of that one.
fn taint(steps: &mut BTreeMap<Link, Step>) {
    let mut children: HashMap<Link, Vec<Link>> = HashMap::new();
    let mut from: Vec<Link> = Vec::new();
    for (id, step) in steps
        .iter()
        .filter(|(id, _)| id.kind == LinkKind::Statement)
    {
        if step.standing == Some(Standing::Refuted) {
            from.push(id.clone());
        }
        for source in step.causes.iter().filter(|c| c.kind == LinkKind::Statement) {
            children.entry(source.clone()).or_default().push(id.clone());
        }
    }
    while let Some(source) = from.pop() {
        for child in children.remove(&source).unwrap_or_default() {
            if let Some(step) = steps.get_mut(&child) {
                if step.standing != Some(Standing::Refuted) {
                    step.standing = Some(Standing::Tainted);
                    from.push(child);
                }
            }
        }
    }
}

/// What the campaign recorded of its step `node`. What an imported record says an agent did is the
/// record's word, and an agent could have written it.
fn evidence_of<'a>(supervisor: &'a CampaignDagSupervisor, node: &str) -> Option<&'a NodeEvidence> {
    supervisor
        .node_evidence(node)
        .filter(|_| !supervisor.run.imported)
}

/// A campaign's step, as a step of the trace. Its error is free text: it is shown, redacted, and
/// what kind of failure it is comes only from the stage that was recorded.
fn campaign_step(
    supervisor: &CampaignDagSupervisor,
    node: &CampaignNode,
    gaps: &mut BTreeSet<String>,
) -> Option<Step> {
    let campaign = &supervisor.dag.id;
    let link = |node: &str| Link::new(LinkKind::CampaignNode, &format!("{campaign}/{node}"));
    let id = link(&node.id)?;
    let evidence = evidence_of(supervisor, &node.id);
    let ended = |node: &CampaignNode| {
        node.finished_at_ms
            .or(node.started_at_ms)
            .unwrap_or(supervisor.dag.created_at_ms)
    };
    let mut step = Step::new(id, ended(node));
    step.worktree.clone_from(&node.worktree_path);
    step.outcome = match node.status {
        NodeStatus::Passed => Outcome::Ok,
        NodeStatus::Failed | NodeStatus::Blocked => Outcome::Failed,
        NodeStatus::Pending | NodeStatus::Running | NodeStatus::Cancelled => Outcome::Unknown,
    };
    step.error_class = (node.status == NodeStatus::Cancelled)
        .then_some(FailureStage::Cancelled)
        .or_else(|| evidence.and_then(|evidence| evidence.failure_stage))
        .map(ErrorClass::Stage);
    step.never_ran = node.status == NodeStatus::Blocked;
    if step.never_ran {
        // It was blocked along with the steps between: what matters is the one that did not pass.
        let stopped_by = what_blocked(supervisor, node);
        step.at_ms = stopped_by
            .iter()
            .map(|n| ended(n))
            .fold(step.at_ms, u64::max);
        step.causes = stopped_by.iter().filter_map(|n| link(&n.id)).collect();
    } else {
        step.causes = node.depends_on.iter().filter_map(|id| link(id)).collect();
    }

    if supervisor.run.imported {
        gaps.insert(format!(
            "campaign {campaign} was recorded inside the repository, where an agent could have changed the record, so what it says its steps ran on is not used"
        ));
    } else if let Some(evidence) = evidence {
        step.inputs = inputs_of_a_step(node, &InputSet::from_json(&evidence.inputs));
        if let Some(session) = &evidence.session_id {
            step.session = Some(session.clone());
            step.made_by.push((session.clone(), step.at_ms));
        }
        if node.status != NodeStatus::Passed {
            let what = &step.id;
            gaps.extend(
                evidence
                    .gaps
                    .iter()
                    .map(|gap| format!("{what}: {}", one_line(&ledger::redact::full_text(gap)))),
            );
            if !evidence.trace_recorded {
                gaps.insert(format!("{what}: what its agent did was not recorded"));
            }
        }
    } else if !step.never_ran {
        // The commit it started from: what the step before it left, or the campaign's base.
        let started_from = match node.depends_on.as_slice() {
            [] => Some(&supervisor.dag.base_oid),
            [only] => supervisor.run.commits.get(only),
            _ => None,
        };
        let mut commit = InputSet::default();
        if let Some(started_from) = started_from {
            commit.plain(InputKind::CodeState, started_from);
        }
        step.inputs = InForce::of(ShownBy::CampaignStep, &commit);
        gaps.insert(format!(
            "{}: what it ran on and did was not recorded",
            step.id
        ));
    }
    let role = match node.role {
        NodeRole::Author => "author",
        NodeRole::Verifier => "verifier",
    };
    let error = node
        .error
        .as_deref()
        .map(|error| format!(": {}", ledger::redact::full_text(error)))
        .unwrap_or_default();
    step.label = one_line(&format!("campaign {role} step {}{error}", node.id));
    Some(step)
}

/// The steps that did not pass and for which `node` was blocked, through any that were blocked too.
fn what_blocked<'a>(
    supervisor: &'a CampaignDagSupervisor,
    node: &'a CampaignNode,
) -> Vec<&'a CampaignNode> {
    let mut found: BTreeMap<&str, &CampaignNode> = BTreeMap::new();
    let mut seen: HashSet<&str> = HashSet::from([node.id.as_str()]);
    let mut from = vec![node];
    while let Some(blocked) = from.pop() {
        for before in &supervisor.dag.nodes {
            if !blocked.depends_on.contains(&before.id) || !seen.insert(&before.id) {
                continue;
            }
            match before.status {
                NodeStatus::Passed => {}
                NodeStatus::Blocked => from.push(before),
                _ => {
                    found.insert(&before.id, before);
                }
            }
        }
    }
    found.into_values().collect()
}

/// The inputs a campaign recorded, each with what it may be compared with.
fn inputs_of_a_step(node: &CampaignNode, recorded: &InputSet) -> InForce {
    let agent = ShownBy::CampaignAgent {
        verifier: node.role == NodeRole::Verifier,
        codex: node.launcher == "codex",
    };
    inputs_by_kind(recorded, agent)
}

fn inputs_by_kind(recorded: &InputSet, agent: ShownBy) -> InForce {
    let mut inputs = InForce::default();
    for kind in InputKind::ALL {
        let by = match kind {
            InputKind::Memory => ShownBy::CampaignFiles,
            InputKind::Prompt | InputKind::CodeState => ShownBy::CampaignStep,
            _ => agent,
        };
        inputs.show(by, &recorded.only(kind));
    }
    inputs
}

/// A tool call a campaign kept. Its arguments can hold a prompt for another agent, so only the
/// command or the file is shown, and its error is left to the campaign's own record.
fn call_step(call: &NodeToolCall, session: &str, of: &Link) -> Option<Step> {
    let id = Link::new(LinkKind::ToolCall, &call.id)?;
    let mut step = Step::new(id, call.started_at_ms);
    step.seq = i64::try_from(call.seq).unwrap_or(i64::MAX);
    step.session = Some(session.to_string());
    step.outcome = match call.outcome {
        ToolCallOutcome::Ok => Outcome::Ok,
        ToolCallOutcome::Failed => Outcome::Failed,
        ToolCallOutcome::Unfinished | ToolCallOutcome::Unknown => Outcome::Unknown,
    };
    let args: Value = serde_json::from_str(&call.args).unwrap_or(Value::Null);
    let on = ["command", "file_path"]
        .into_iter()
        .find_map(|key| args.get(key)?.as_str());
    step.label = one_line(&match on {
        Some(on) => format!("{}: {on}", call.tool),
        None => format!("{}: call {} of {of}", call.tool, call.seq),
    });
    Some(step)
}

/// A campaign step from its ledger row alone.
fn row_of_a_step(row: &Row, gaps: &mut BTreeSet<String>) -> Option<Step> {
    let id = Link::new(LinkKind::CampaignNode, row.event.object.as_deref()?)?;
    let mut step = Step::new(id, row.at_ms);
    step.seq = row.event.id;
    step.worktree.clone_from(&row.event.worktree_path);
    step.outcome = outcome_of(row);
    let stage = row.detail.get("failure_stage").cloned();
    step.error_class = stage
        .and_then(|stage| serde_json::from_value::<Option<FailureStage>>(stage).ok()?)
        .map(ErrorClass::Stage);
    if step.error_class == Some(ErrorClass::Stage(FailureStage::Cancelled)) {
        step.outcome = Outcome::Unknown;
    }
    step.causes = causes_of(row, gaps);
    if let Some(session) = row.text("session_id") {
        step.session = Some(session.to_string());
        step.made_by.push((session.to_string(), step.at_ms));
    }
    if let Some(inputs) = row.detail.get("inputs") {
        // The row does not say which program and role it was.
        step.inputs = inputs_by_kind(&InputSet::from_json(inputs), ShownBy::Unknown);
    }
    step.label = one_line(&format!("campaign step {}", step.id.id));
    Some(step)
}

#[cfg(test)]
pub(crate) mod tests;
