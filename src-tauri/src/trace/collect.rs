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
use super::inputs::{InputKind, InputSet};
use super::links::{self, Link, LinkKind};
use super::trials::{self, Trial};
use crate::campaigns::dag::{
    load_supervisor, CampaignDagSupervisor, CampaignNode, NodeRole, NodeStatus,
};
use crate::ledger::{self, EventQuery, LedgerEvent};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

/// Rows in one page of the ledger.
const PAGE_ROWS: u32 = 1000;
/// Most pages one question reads, and all of them together.
const PAGES_PER_READ: usize = 8;
const PAGES_IN_ALL: usize = 96;
/// Most rows of one action that are kept for one session.
const ROWS_PER_ACTION: usize = 1000;
/// Most sessions whose steps are read.
const MAX_SESSIONS: usize = 8;
/// Most links that are looked up.
const MAX_LOOKUPS: usize = 512;
/// Longest label, in bytes.
const MAX_LABEL_BYTES: usize = 200;

const CONTEXT: &str = "session.context";
const TOOL_ERROR: &str = "session.tool_error";
const COMMAND: &str = "session.command";
const EDIT: &str = "session.edit";
const USAGE: &str = "session.usage";
const STATE: &str = "session.state";
const MESSAGE: &str = "agent.message";
const HANDOFF: &str = "agent.handoff";
const STATEMENT: &str = "agent.statement";
/// The actions that are a session's own steps. Tool errors are read after the calls they belong to.
const SESSION_ACTIONS: [&str; 5] = [CONTEXT, COMMAND, EDIT, USAGE, STATE];

/// Which failure is meant. At most one may be given; none is the newest failure.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selectors {
    pub event_ulid: Option<String>,
    pub session_id: Option<String>,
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
    Session(String),
    Handoff(String),
    Campaign(String, Option<String>),
}

impl Target {
    pub(crate) fn of(selectors: Selectors) -> Result<Self, String> {
        let Selectors {
            event_ulid,
            session_id,
            handoff_id,
            campaign_id,
            node_id,
        } = selectors;
        if node_id.is_some() && campaign_id.is_none() {
            return Err("node_id needs campaign_id".into());
        }
        let mut given = [
            event_ulid.map(Self::Event),
            session_id.map(Self::Session),
            handoff_id.map(Self::Handoff),
            campaign_id.map(|campaign| Self::Campaign(campaign, node_id)),
        ]
        .into_iter()
        .flatten();
        match (given.next(), given.next()) {
            (None, _) => Ok(Self::Newest),
            (Some(target), None) => Ok(target),
            _ => Err("give one of event_ulid, session_id, handoff_id or campaign_id".into()),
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
            }) => Ok(Self::Handoff(id)),
            Some(Link {
                kind: LinkKind::CampaignNode,
                id,
            }) if id.contains('/') => {
                let (campaign, node) = id.split_once('/').unwrap_or((&id, ""));
                Ok(Self::Campaign(campaign.into(), Some(node.into())))
            }
            _ => Err(format!(
                "{text:?} names no failure: give a ledger event's ulid, event:<ulid>, handoff:<id> or campaign:<campaign>/<step>"
            )),
        }
    }
}

/// What was read for a target.
pub(crate) enum Collected {
    /// No failure to examine. `available` is false when there is no ledger to look in.
    Nothing { available: bool, note: String },
    Failure {
        trace: Trace,
        trials: Vec<Trial>,
        /// Whether a read was cut.
        cut: bool,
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
    let mut trace = reader.trace(failure)?;
    let trials = reader.trials(&mut trace)?;
    trace.gaps = reader.gaps.into_iter().collect();
    Ok(Collected::Failure {
        trace,
        trials,
        cut: reader.cut,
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

    fn failed(&self) -> bool {
        self.event.outcome == "failed"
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
    cut: bool,
    gaps: BTreeSet<String>,
    /// For a terminal's session id, the id its agent's own rows are filed under.
    sessions: HashMap<String, String>,
    /// Every `agent.*` row that was read.
    agent_rows: Vec<Row>,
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
            cut: false,
            gaps: caveat.map(str::to_string).into_iter().collect(),
            sessions: HashMap::new(),
            agent_rows: Vec::new(),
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
        let peers = match crate::engine::agent_bus::list_stored_peers(&self.repo) {
            Ok(peers) => peers,
            Err(_) => {
                self.gaps.insert(
                    "the list of agents could not be read, so a terminal's session and its agent's may be shown apart"
                        .into(),
                );
                return HashMap::new();
            }
        };
        let mut names: HashMap<String, BTreeSet<String>> = HashMap::new();
        for peer in peers {
            if let (Some(terminal), Some(own)) =
                (peer.terminal_session_id, peer.provider_session_id)
            {
                names.entry(terminal).or_default().insert(own);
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

    /// The newest rows that `query` selects and `keep` wants, newest first and at most `most`. Rows
    /// that were left out are a gap, which names them as `what`.
    fn rows(
        &mut self,
        query: &EventQuery,
        most: usize,
        what: &str,
        keep: impl Fn(&Row) -> bool,
    ) -> Result<Vec<Row>, String> {
        let (mut kept, all) = self.scan(query, most, keep)?;
        if !all || kept.len() > most {
            kept.truncate(most);
            self.cut = true;
            self.gaps
                .insert(format!("older rows were not read: {what}"));
        }
        Ok(kept)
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
            if self.pages >= PAGES_IN_ALL {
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
            Target::Session(session) => {
                let session = self.session(&session);
                match self.newest_failure(&session, 0, u64::MAX)? {
                    Some(row) => Ok(Ok(Failure::Row(Box::new(row)))),
                    None => no_failure("no step of this session is recorded as failed"),
                }
            }
            Target::Handoff(id) => self.find_handoff(&id),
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

    /// The failure a row stands for: itself, or the handoff, statement or message it is about.
    fn failure_of(&mut self, row: Row) -> Result<Failure, String> {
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

    /// The newest failed tool call of `session` within the times given.
    fn newest_failure(
        &mut self,
        session: &str,
        from: u64,
        until: u64,
    ) -> Result<Option<Row>, String> {
        let mut newest: Option<Row> = None;
        for action in [COMMAND, EDIT, TOOL_ERROR] {
            let query = action_query(action);
            for id in self.ids_of(session) {
                let query = EventQuery {
                    session_id: Some(id),
                    ..query.clone()
                };
                let (rows, _) = self.scan(&query, 1, |row| {
                    row.failed() && (from..=until).contains(&row.at_ms)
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
    /// the work, or else the handoff itself.
    fn find_handoff(&mut self, id: &str) -> Result<Result<Failure, String>, String> {
        let link = Link::new(LinkKind::Handoff, id).ok_or("handoff_id is not an id")?;
        let Some(handoff) = self.agent_step(&link, u64::MAX)? else {
            return Err(format!("the ledger has no record of handoff {id}"));
        };
        let receiver = handoff.delivered.first().cloned();
        if let Some((receiver, from)) = receiver {
            let until = handoff
                .made_by
                .iter()
                .find(|(session, _)| *session == receiver)
                .map_or(u64::MAX, |(_, at)| *at);
            if let Some(row) = self.newest_failure(&receiver, from, until)? {
                return Ok(Ok(Failure::Row(Box::new(row))));
            }
        }
        if handoff.outcome == Outcome::Failed {
            return Ok(Ok(Failure::Step(Box::new(handoff))));
        }
        Ok(Err(
            "neither this handoff nor a step of its receiver is recorded as failed".into(),
        ))
    }

    fn find_campaign(
        &mut self,
        campaign: &str,
        node: Option<&str>,
    ) -> Result<Result<Failure, String>, String> {
        let Some(supervisor) = load_supervisor(&self.repo, campaign).map_err(|e| e.to_string())?
        else {
            return Err(format!("there is no campaign {campaign}"));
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
        let step = node.and_then(|node| campaign_step(&supervisor, node));
        self.campaigns
            .insert(campaign.to_string(), Some(supervisor));
        Ok(match step {
            Some(step) => Ok(Failure::Step(Box::new(step))),
            None => Err("no step of this campaign is recorded as failed".into()),
        })
    }

    /// Everything behind `failure`.
    fn trace(&mut self, failure: Failure) -> Result<Trace, String> {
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
        while let Some((visit, hop)) = queue.pop_front() {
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
                    for step in self.session_steps(&session, at, extra.take())? {
                        queue.extend(
                            step.causes
                                .iter()
                                .map(|cause| (Visit::Link(cause.clone()), hop + 1)),
                        );
                        steps.insert(step.id.clone(), step);
                    }
                    let received = agents.values().filter(|step| {
                        step.delivered
                            .iter()
                            .any(|(to, when)| *to == session && *when <= at)
                    });
                    queue.extend(received.map(|step| (Visit::Link(step.id.clone()), hop + 1)));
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
                        queue.extend(behind(&step).map(|visit| (visit, hop + 1)));
                        steps.insert(step.id.clone(), step);
                    } else if link.kind == LinkKind::Session {
                        queue.push_back((Visit::Session(self.session(&link.id), until), hop + 1));
                    }
                }
            }
        }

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
        let mut trace = Trace {
            failure: link.clone(),
            steps: steps.into_values().collect(),
            gaps: Vec::new(),
        };
        if let Some(step) = trace.steps.iter().find(|step| step.is(&link)) {
            trace.failure = step.id.clone();
        }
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
                self.agent_step(link, until)
            }
            LinkKind::CampaignNode => Ok(self.campaign_node(&link.id)),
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
        campaign_step(supervisor, node)
    }

    /// The steps `session` took up to `until`, each with the inputs in force when it ran. `extra`
    /// is a row that has to be among them.
    fn session_steps(
        &mut self,
        session: &str,
        until: u64,
        extra: Option<Row>,
    ) -> Result<Vec<Step>, String> {
        let mut rows: BTreeMap<String, Row> = BTreeMap::new();
        let mut add = |found: Vec<Row>| {
            for row in found {
                rows.entry(row.event.ulid.clone()).or_insert(row);
            }
        };
        for action in SESSION_ACTIONS {
            add(
                self.session_rows(session, action_query(action), action, |row| {
                    row.at_ms <= until
                })?,
            );
        }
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
        rows.sort_by_key(Row::order);
        Ok(steps_of(session, &rows, &mut self.gaps))
    }

    /// The steps of other sessions that changed files of the failing checkout since the last step
    /// that passed. They are behind no link, so they are looked for.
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
            if step.session.is_some() && step.session != own && !known.contains(&step.id) {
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

    /// The recorded replays of the trace's failure.
    fn trials(&mut self, trace: &mut Trace) -> Result<Vec<Trial>, String> {
        let query = EventQuery {
            object: Some(trace.failure.to_string()),
            ..action_query(trials::ACTION)
        };
        let rows = self.rows(&query, ROWS_PER_ACTION, trials::ACTION, |_| true)?;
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
        Ok(trials)
    }
}

fn no_failure(why: &str) -> Result<Result<Failure, String>, String> {
    Ok(Err(why.to_string()))
}

/// What the walk looks at next.
enum Visit {
    /// A session's steps, up to a time.
    Session(String, u64),
    Link(Link),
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
    let tool = row.text("tool").unwrap_or("a tool");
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
        COMMAND | EDIT => format!("{tool}: {object}"),
        TOOL_ERROR => format!("{tool}: call failed"),
        action => format!("{action} {object}"),
    });
    step.changes_code = row.event.action == EDIT;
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
        step.inputs = InputSet::from_json(inputs);
    }
    Some(step)
}

/// The rows of one session, sorted, as steps. What a row shows of the inputs holds for the later
/// steps of the same agent (the session's own, or one subagent) until another row shows otherwise.
/// An error's row joins the call it belongs to.
fn steps_of(session: &str, rows: &[Row], gaps: &mut BTreeSet<String>) -> Vec<Step> {
    let agent = |row: &Row| row.text("subagent_id").map(str::to_string);
    // The model as the host was asked for it and as a response names it can be spelled apart, so a
    // response's is used only for an agent whose rows never show the other.
    let shown: HashSet<Option<String>> = rows
        .iter()
        .filter(|row| row.detail.pointer("/inputs/seen/model").is_some())
        .map(agent)
        .collect();
    let mut in_force: HashMap<Option<String>, InputSet> = HashMap::new();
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
            let (Some(model), false) = (model, shown.contains(&agent(row))) else {
                continue;
            };
            let before = inputs.get(InputKind::Model).map(str::to_string);
            inputs.plain(InputKind::Model, model);
            if before.is_none() || before.as_deref() == inputs.get(InputKind::Model) {
                continue;
            }
            step.label = one_line(&format!("model in use: {model}"));
        }
        inputs.update(&step.inputs);
        if row.event.action == CONTEXT {
            let seen: Vec<&str> = InputKind::ALL
                .into_iter()
                .filter(|kind| step.inputs.get(*kind).is_some())
                .map(InputKind::as_str)
                .collect();
            step.label = format!("inputs seen: {}", seen.join(", "));
        }
        step.inputs = inputs.clone();
        if row.event.action == TOOL_ERROR {
            let call = row.event.object.as_deref().and_then(|id| calls.get(id));
            if let Some(call) = call.and_then(|call| steps.get_mut(*call)) {
                call.outcome = Outcome::Failed;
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
        let session = |key: &str| {
            row.text(key).map(|name| {
                sessions
                    .get(name)
                    .map_or_else(|| name.to_string(), Clone::clone)
            })
        };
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
                // The offer names who gave it; whoever else appears later is the receiver.
                let offerer = step.session.clone();
                if step.delivered.is_empty() {
                    let receiver = [to, from]
                        .into_iter()
                        .flatten()
                        .find(|s| Some(s) != offerer.as_ref());
                    step.delivered
                        .extend(receiver.map(|session| (session, step.at_ms)));
                }
                if row.at_ms > until {
                    continue;
                }
                step.causes.extend(causes_of(row, gaps));
                let ended = match status {
                    "completed" => Outcome::Ok,
                    "failed" => Outcome::Failed,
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
                let receiver = step.delivered.first().map(|(session, _)| session.clone());
                step.made_by.truncate(1);
                step.made_by
                    .extend(receiver.map(|session| (session, row.at_ms)));
                step.delivered.truncate(1);
                step.delivered
                    .extend(offerer.map(|session| (session, row.at_ms)));
            }
            LinkKind::Statement => {
                step.standing = Standing::parse(status).or(step.standing);
                if !is_new {
                    continue;
                }
                step.causes = causes_of(row, gaps);
                let derived = row.detail.get("derived_from").and_then(Value::as_array);
                for id in derived.into_iter().flatten().filter_map(Value::as_str) {
                    let source = Link::parse(id).or_else(|| Link::new(LinkKind::Statement, id));
                    step.causes
                        .extend(source.filter(|source| !step.causes.contains(source)));
                }
                match row.text("handoff_id") {
                    // It travels with its handoff, attached below.
                    Some(_) => {}
                    None => step
                        .delivered
                        .extend(to.map(|session| (session, row.at_ms))),
                }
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

/// A campaign's step, as a step of the trace.
///
/// ADAPTER: the one place that reads a campaign record for the analyzer. When the record gains
/// evidence of a run (its inputs, the stage it failed at, its tool calls), put the inputs in
/// `inputs`, the stage in `error_class` and the agent's session in `made_by`, here and nowhere else.
/// Until then the error is free text, which is shown and never classified.
fn campaign_step(supervisor: &CampaignDagSupervisor, node: &CampaignNode) -> Option<Step> {
    let campaign = &supervisor.dag.id;
    let link = |node: &str| Link::new(LinkKind::CampaignNode, &format!("{campaign}/{node}"));
    let at = node
        .finished_at_ms
        .or(node.started_at_ms)
        .unwrap_or(supervisor.dag.created_at_ms);
    let mut step = Step::new(link(&node.id)?, at);
    step.worktree.clone_from(&node.worktree_path);
    step.outcome = match node.status {
        NodeStatus::Passed => Outcome::Ok,
        // A blocked step did not run because one it depends on failed, which its links show.
        NodeStatus::Failed | NodeStatus::Blocked => Outcome::Failed,
        NodeStatus::Pending | NodeStatus::Running | NodeStatus::Cancelled => Outcome::Unknown,
    };
    step.causes = node.depends_on.iter().filter_map(|id| link(id)).collect();
    // The commit it started from: what the step before it left, or the campaign's base.
    let started_from = match node.depends_on.as_slice() {
        [] => Some(&supervisor.dag.base_oid),
        [only] => supervisor.run.commits.get(only),
        _ => None,
    };
    if let Some(commit) = started_from {
        step.inputs.plain(InputKind::CodeState, commit);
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
    step.label = one_line(&format!("campaign {role} step {}{error}", node.title));
    Some(step)
}

#[cfg(test)]
pub(crate) mod tests;
