// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Why a step failed: a pure function from the steps behind it to ranked suspects.
//!
//! Fixed rules, no model and no clock: the same steps in any order give the same answer. Each rule
//! is a function in [`analyze`]'s list and says in words what it saw. Reading alone never gets a
//! suspect past `suspected`; replays do ([`super::trials`]).
//!
//! Inputs are compared within one agent's own steps (a session, or one subagent of it), or within
//! one campaign's, between the last step that passed and the first failure, and only as far as the
//! same kind of record showed both ([`ShownBy`]). When the same step failed the same way several
//! times in a row, the first time is the failure that is explained and the later ones are symptoms.

use super::inputs::{InForce, InputKind, ShownBy};
use super::links::{Link, LinkKind};
use super::trials::{self, Arm, Summary, Trial, Verdict};
use crate::campaigns::FailureStage;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// Most steps that are examined. The failure, messages between agents and the failing session's
/// newest steps are kept first.
pub const MAX_STEPS: usize = 2000;
/// Most suspects that are returned.
pub const MAX_SUSPECTS: usize = 10;
/// Most pieces of evidence of one suspect.
pub const MAX_EVIDENCE: usize = 6;
/// Most gaps that are returned.
pub const MAX_GAPS: usize = 20;
/// Most links that are followed back from the failure.
pub const MAX_HOPS: u32 = 64;

/// What kind of thing is suspected. The order breaks ties.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Category {
    Statement,
    Handoff,
    Memory,
    ToolSchema,
    Permission,
    Model,
    Prompt,
    Code,
    ToolCall,
    Environment,
}

impl Category {
    const ALL: [Self; 10] = [
        Self::Statement,
        Self::Handoff,
        Self::Memory,
        Self::ToolSchema,
        Self::Permission,
        Self::Model,
        Self::Prompt,
        Self::Code,
        Self::ToolCall,
        Self::Environment,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Statement => "statement",
            Self::Handoff => "handoff",
            Self::Memory => "memory",
            Self::ToolSchema => "tool_schema",
            Self::Permission => "permission",
            Self::Model => "model",
            Self::Prompt => "prompt",
            Self::Code => "code",
            Self::ToolCall => "tool_call",
            Self::Environment => "environment",
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == text)
    }

    fn of(kind: InputKind) -> Self {
        match kind {
            // The host's system prompt is part of what the agent was told.
            InputKind::Prompt | InputKind::SystemPrompt => Self::Prompt,
            InputKind::ToolSchema => Self::ToolSchema,
            InputKind::Memory => Self::Memory,
            InputKind::Model => Self::Model,
            InputKind::PermissionMode => Self::Permission,
            InputKind::CodeState => Self::Code,
        }
    }
}

/// How a step ended. A result nobody read is `Unknown`, never `Ok`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Outcome {
    Ok,
    Failed,
    #[default]
    Unknown,
}

impl Outcome {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }
}

/// The `error_class` of a `session.tool_error` or `session.turn_error` row, or the stage a campaign step failed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    SchemaValidation,
    UnknownTool,
    PermissionDenied,
    Timeout,
    NotFound,
    RateLimited,
    ContextLimit,
    CommandFailed,
    Other,
    /// As the campaign recorded it. Never read from an error's text.
    Stage(FailureStage),
}

impl ErrorClass {
    const ALL: [Self; 9] = [
        Self::SchemaValidation,
        Self::UnknownTool,
        Self::PermissionDenied,
        Self::Timeout,
        Self::NotFound,
        Self::RateLimited,
        Self::ContextLimit,
        Self::CommandFailed,
        Self::Other,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SchemaValidation => "schema_validation",
            Self::UnknownTool => "unknown_tool",
            Self::PermissionDenied => "permission_denied",
            Self::Timeout => "timeout",
            Self::NotFound => "not_found",
            Self::RateLimited => "rate_limited",
            Self::ContextLimit => "context_limit",
            Self::CommandFailed => "command_failed",
            Self::Other => "other",
            Self::Stage(stage) => stage.as_str(),
        }
    }

    /// The class such a row names.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == text)
    }

    /// Whether the tools the agent was given can be behind it.
    fn is_about_tools(self) -> bool {
        matches!(self, Self::SchemaValidation | Self::UnknownTool)
    }

    /// Whether changed files can be behind it.
    fn is_about_files(self) -> bool {
        matches!(self, Self::CommandFailed | Self::NotFound)
    }
}

/// Where a statement, or the result of a handoff, stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Standing {
    Verified,
    Unverified,
    Refuted,
    /// Derived from a refuted one.
    Tainted,
}

impl Standing {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "verified" => Some(Self::Verified),
            "unverified" => Some(Self::Unverified),
            "refuted" => Some(Self::Refuted),
            "tainted" => Some(Self::Tainted),
            _ => None,
        }
    }
}

/// One thing that happened: a tool call, a look at an input, a message, a handoff, a statement or
/// a campaign step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub id: Link,
    /// Other links that name this step.
    pub aliases: Vec<Link>,
    pub at_ms: u64,
    /// The ledger's row id, for steps of one millisecond.
    pub seq: i64,
    pub session: Option<String>,
    pub subagent: Option<String>,
    /// The checkout it ran in; `None` is the repository's own.
    pub worktree: Option<String>,
    /// What it did, in one short line.
    pub label: String,
    /// Whether the label says which call it was, so that another step with it is the same again.
    pub names_call: bool,
    /// Whether it is a call the agent made. A request to the model that failed is none.
    pub is_call: bool,
    pub outcome: Outcome,
    pub error_class: Option<ErrorClass>,
    /// The inputs in force when it ran.
    pub inputs: InForce,
    pub causes: Vec<Link>,
    /// The sessions that received it, and when.
    pub delivered: Vec<(String, u64)>,
    /// The sessions whose work it carries, and up to when. Empty is its own session.
    pub made_by: Vec<(String, u64)>,
    pub standing: Option<Standing>,
    /// Whether it changed files.
    pub changes_code: bool,
    /// Whether it has no result by nature: it only records which inputs were in force.
    pub only_inputs: bool,
    /// A campaign step that was blocked: its causes are the steps that stopped it.
    pub never_ran: bool,
}

impl Step {
    #[must_use]
    pub fn new(id: Link, at_ms: u64) -> Self {
        Self {
            id,
            aliases: Vec::new(),
            at_ms,
            seq: 0,
            session: None,
            subagent: None,
            worktree: None,
            label: String::new(),
            names_call: true,
            is_call: true,
            outcome: Outcome::Unknown,
            error_class: None,
            inputs: InForce::default(),
            causes: Vec::new(),
            delivered: Vec::new(),
            made_by: Vec::new(),
            standing: None,
            changes_code: false,
            only_inputs: false,
            never_ran: false,
        }
    }

    /// Time, then the ledger's own order, then the id, which one trace holds once.
    fn order(&self) -> (u64, i64, &Link) {
        (self.at_ms, self.seq, &self.id)
    }

    /// Whether `link` names this step.
    #[must_use]
    pub fn is(&self, link: &Link) -> bool {
        self.id == *link || self.aliases.contains(link)
    }

    /// Whether it is a step an agent's session took, as opposed to something between agents.
    fn is_of_a_session(&self) -> bool {
        self.id.kind == LinkKind::Event && self.session.is_some()
    }
}

/// What was collected about a failure.
#[derive(Debug, Clone)]
pub struct Trace {
    pub steps: Vec<Step>,
    pub failure: Link,
    /// What the collector could not see.
    pub gaps: Vec<String>,
}

/// The order is the ranking's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

impl Confidence {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    fn lowered(self) -> Self {
        match self {
            Self::High => Self::Medium,
            Self::Medium | Self::Low => Self::Low,
        }
    }
}

/// Only replays make a suspect anything but `Suspected`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Supported,
    Suspected,
    Refuted,
}

impl Status {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Suspected => "suspected",
            Self::Refuted => "refuted",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Suspect {
    pub category: Category,
    pub step: Step,
    pub confidence: Confidence,
    pub status: Status,
    pub evidence: Vec<String>,
    pub evidence_total: usize,
    /// The one input to change in a replay, and what to hold.
    pub swap: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    /// The step that was examined, unless the trace does not hold it.
    pub failure: Option<Step>,
    pub suspects: Vec<Suspect>,
    pub suspects_total: usize,
    pub first_divergence: Option<(Step, String)>,
    pub gaps: Vec<String>,
    pub gaps_total: usize,
    pub trials: Vec<Summary>,
    /// Whether any list here, or the steps that were examined, was cut.
    pub truncated: bool,
}

/// What one rule saw.
struct Found {
    category: Category,
    step: usize,
    confidence: Confidence,
    /// Whether steps are known to have passed on it since.
    passed_since: bool,
    reason: String,
}

/// The trace, sorted and indexed, with the facts that several rules need.
struct View<'a> {
    steps: Vec<&'a Step>,
    by_link: HashMap<&'a Link, usize>,
    /// The step that was asked about.
    failure: usize,
    /// The first time it failed this way.
    first: usize,
    /// How many times it failed this way, the last one included.
    repeats: usize,
    /// The steps of the failing agent before `first`, or those of its campaign that it depends on,
    /// oldest first, and `first`.
    scope: Vec<usize>,
    /// The last of them that is known to have passed.
    last_ok: Option<usize>,
    /// The last time the step that failed passed, or else `last_ok`. What others changed in the
    /// files since then may be behind the failure: another command that passed says nothing of it.
    code_from: Option<usize>,
    /// Where each input changed within `scope`, oldest first.
    changes: BTreeMap<(InputKind, ShownBy), Vec<usize>>,
    /// The steps behind the failure by links, handoffs and messages, and how many links back.
    path: BTreeMap<usize, u32>,
    gaps: BTreeSet<String>,
    cut: bool,
}

/// Inputs that change in ordinary work: each turn has its own prompt, each commit its own state,
/// and loading a tool adds to the record of them. Such a change matters only between the last step
/// that passed and the failure.
fn is_moving(kind: InputKind, by: ShownBy) -> bool {
    matches!(kind, InputKind::Prompt | InputKind::CodeState) || by == ShownBy::LoadedTools
}

fn name_of(kind: InputKind, by: ShownBy) -> &'static str {
    match by {
        ShownBy::Instructions => return "instruction files",
        ShownBy::SavedMemory => return "saved memory",
        ShownBy::LoadedTools => return "record of loaded tools",
        ShownBy::CampaignFiles => return "memory files of the worktree",
        ShownBy::CampaignAgent { .. } if kind == InputKind::ToolSchema => {
            return "names of the tools"
        }
        _ => {}
    }
    match kind {
        InputKind::Prompt => "prompt",
        InputKind::ToolSchema => "tool schemas",
        InputKind::Memory => "memory and instruction files",
        InputKind::SystemPrompt => "system prompt",
        InputKind::Model => "model",
        InputKind::PermissionMode => "permission mode",
        InputKind::CodeState => "commit",
    }
}

fn same_failure(a: &Step, b: &Step) -> bool {
    a.outcome == Outcome::Failed
        && a.names_call
        && b.names_call
        && a.label == b.label
        && a.error_class == b.error_class
}

impl<'a> View<'a> {
    fn new(trace: &'a Trace) -> Option<Self> {
        let mut steps: Vec<&Step> = trace.steps.iter().collect();
        steps.sort_by(|a, b| {
            a.order()
                .cmp(&b.order())
                // Two records of one step: which is kept must not depend on which came first.
                .then_with(|| format!("{a:?}").cmp(&format!("{b:?}")))
        });
        let mut seen = BTreeSet::new();
        steps.retain(|step| seen.insert(&step.id));
        let failed = *steps
            .iter()
            .find(|step| step.id == trace.failure)
            .or_else(|| steps.iter().find(|step| step.is(&trace.failure)))?;
        let mut gaps: BTreeSet<String> = trace.gaps.iter().cloned().collect();

        let cut = steps.len() > MAX_STEPS;
        if cut {
            gaps.insert(format!(
                "{} of {} steps were not examined",
                steps.len() - MAX_STEPS,
                steps.len()
            ));
            let rank = |step: &Step| {
                if step.id == failed.id {
                    0
                } else if step.order() > failed.order() {
                    4
                } else if !step.is_of_a_session() {
                    1
                } else if step.session == failed.session {
                    2
                } else {
                    3
                }
            };
            steps.sort_by(|a, b| {
                rank(a)
                    .cmp(&rank(b))
                    .then_with(|| b.order().cmp(&a.order()))
            });
            steps.truncate(MAX_STEPS);
            steps.sort_by(|a, b| a.order().cmp(&b.order()));
        }

        let mut by_link = HashMap::new();
        for (i, step) in steps.iter().enumerate() {
            by_link.insert(&step.id, i);
        }
        for (i, step) in steps.iter().enumerate() {
            for alias in &step.aliases {
                by_link.entry(alias).or_insert(i);
            }
        }
        let failure = *by_link.get(&failed.id)?;

        let mut scope: Vec<usize> = if failed.id.kind == LinkKind::CampaignNode {
            depended_on(&steps, &by_link, failure)
        } else {
            (0..failure)
                .filter(|i| {
                    let step = steps[*i];
                    failed.is_of_a_session()
                        && step.is_of_a_session()
                        && step.session == failed.session
                        && step.subagent == failed.subagent
                })
                .collect()
        };
        let (mut first, mut repeats) = (failure, 1);
        if failed.outcome == Outcome::Failed {
            for &i in scope.iter().rev() {
                if same_failure(steps[i], failed) {
                    (first, repeats) = (i, repeats + 1);
                } else if steps[i].label == failed.label && steps[i].outcome == Outcome::Ok {
                    break;
                }
            }
        }
        scope.retain(|i| *i < first);
        let last_ok = scope
            .iter()
            .rev()
            .copied()
            .find(|i| steps[*i].outcome == Outcome::Ok);
        let code_from = scope
            .iter()
            .rev()
            .copied()
            .find(|i| steps[*i].outcome == Outcome::Ok && steps[*i].label == steps[first].label)
            .or(last_ok);
        scope.push(first);

        let mut changes: BTreeMap<(InputKind, ShownBy), Vec<usize>> = BTreeMap::new();
        let mut before: BTreeMap<(InputKind, ShownBy), usize> = BTreeMap::new();
        for &i in &scope {
            for (kind, by) in steps[i].inputs.sources() {
                let changed = before.insert((kind, by), i).is_some_and(|b| {
                    steps[b].inputs.same_by(&steps[i].inputs, kind, by) == Some(false)
                });
                if changed {
                    changes.entry((kind, by)).or_default().push(i);
                }
            }
        }
        // The first response after another model was asked for names that one: one change, not two.
        let asked: Vec<usize> = changes
            .iter()
            .filter(|((kind, by), _)| *kind == InputKind::Model && *by != ShownBy::Response)
            .flat_map(|(_, at)| at.iter().copied())
            .collect();
        if let Some(named) = changes.get_mut(&(InputKind::Model, ShownBy::Response)) {
            let passed = |from: usize, to: usize| {
                scope
                    .iter()
                    .any(|i| (from..to).contains(i) && steps[*i].outcome == Outcome::Ok)
            };
            named.retain(|at| !asked.iter().any(|a| a <= at && !passed(*a, *at)));
        }

        let mut view = Self {
            steps,
            by_link,
            failure,
            first,
            repeats,
            scope,
            last_ok,
            code_from,
            changes,
            path: BTreeMap::new(),
            gaps,
            cut,
        };
        view.walk();
        view.note_gaps();
        Some(view)
    }

    fn at(&self, i: usize) -> &'a Step {
        self.steps[i]
    }

    /// Follows links, and what each session received, back from the failure. Every step is entered
    /// once and a session only again for a later time, so a cycle of links ends.
    fn walk(&mut self) {
        let end = self.at(self.failure).at_ms;
        let mut members: HashMap<&str, Vec<usize>> = HashMap::new();
        let mut arrivals: HashMap<&str, Vec<(usize, u64)>> = HashMap::new();
        for (i, step) in self.steps.iter().enumerate() {
            if step.is_of_a_session() && !step.causes.is_empty() {
                if let Some(session) = &step.session {
                    members.entry(session).or_default().push(i);
                }
            }
            for (session, at) in &step.delivered {
                arrivals.entry(session).or_default().push((i, *at));
            }
        }
        let known: BTreeSet<&str> = self
            .steps
            .iter()
            .filter_map(|step| step.session.as_deref())
            .collect();
        let mut entered: HashMap<&str, u64> = HashMap::new();
        let mut queue = VecDeque::from([(self.failure, 0u32)]);
        while let Some((i, hop)) = queue.pop_front() {
            if self.path.contains_key(&i) {
                continue;
            }
            self.path.insert(i, hop);
            let step = self.at(i);
            if hop >= MAX_HOPS {
                if !step.causes.is_empty() || !step.made_by.is_empty() {
                    self.gaps.insert(format!(
                        "links more than {MAX_HOPS} steps back were not followed"
                    ));
                }
                continue;
            }
            let mut sources: Vec<(&'a str, u64)> = step
                .made_by
                .iter()
                .map(|(session, at)| (session.as_str(), *at))
                .collect();
            if sources.is_empty() {
                sources.extend(step.session.as_deref().map(|session| (session, step.at_ms)));
            }
            let mut effects = vec![i];
            for cause in &step.causes {
                if cause.kind == LinkKind::Session && known.contains(cause.id.as_str()) {
                    sources.push((cause.id.as_str(), step.at_ms));
                }
            }
            for (session, until) in sources {
                let until = until.min(end);
                let from = entered.get(session).copied();
                if from.is_some_and(|from| from >= until) {
                    continue;
                }
                entered.insert(session, until);
                let is_new = |at: u64| at <= until && from.is_none_or(|from| at > from);
                effects.extend(
                    members
                        .get(session)
                        .into_iter()
                        .flatten()
                        .filter(|m| is_new(self.at(**m).at_ms)),
                );
                queue.extend(
                    arrivals
                        .get(session)
                        .into_iter()
                        .flatten()
                        .filter(|(_, at)| is_new(*at))
                        .map(|(a, _)| (*a, hop + 1)),
                );
            }
            for effect in effects {
                for cause in &self.at(effect).causes {
                    if let Some(c) = self.by_link.get(cause) {
                        queue.push_back((*c, hop + 1));
                    } else if cause.kind != LinkKind::Session || !known.contains(cause.id.as_str())
                    {
                        self.gaps
                            .insert(format!("{cause} is named as a cause and was not found"));
                    }
                }
            }
        }
    }

    /// Names what the comparison could not see.
    fn note_gaps(&mut self) {
        let (failed, first) = (self.at(self.failure), self.at(self.first));
        if failed.never_ran {
            return;
        }
        let of_campaign = failed.id.kind == LinkKind::CampaignNode;
        let mut gaps = Vec::new();
        for kind in InputKind::ALL {
            let name = kind.as_str();
            let at_failure = first.inputs.get(kind);
            let Some(ok) = self.last_ok.map(|ok| self.at(ok)) else {
                if at_failure.is_none() {
                    gaps.push(format!("input {name} was not observed at the failed step"));
                }
                continue;
            };
            let sides = match (ok.inputs.get(kind), at_failure) {
                (None, None) => "at the failed step or at the last step that passed",
                (None, _) => "at the last step that passed",
                (_, None) => "at the failed step",
                // Each campaign step has its own prompt and commit, so there is nothing to compare.
                (Some(_), Some(_))
                    if of_campaign && matches!(kind, InputKind::Prompt | InputKind::CodeState) =>
                {
                    continue
                }
                (Some(_), Some(_)) => {
                    let shown: BTreeSet<_> = ok.inputs.sources().collect();
                    let new: Vec<&str> = first
                        .inputs
                        .sources()
                        .filter(|(k, by)| *k == kind && !shown.contains(&(*k, *by)))
                        .map(|(_, by)| by.as_str())
                        .collect();
                    let now: BTreeSet<_> = first.inputs.sources().collect();
                    let gone: Vec<&str> = shown
                        .iter()
                        .filter(|(k, by)| *k == kind && !now.contains(&(*k, *by)))
                        .map(|(_, by)| by.as_str())
                        .collect();
                    if !kind.is_plain() && ok.inputs.key_id() != first.inputs.key_id() {
                        gaps.push(format!(
                            "input {name} can't be compared: its digests have different keys"
                        ));
                    } else if !new.is_empty() {
                        gaps.push(format!(
                            "input {name} as {} shows it was not observed at the last step that passed",
                            new.join(" and ")
                        ));
                    } else if !gone.is_empty() {
                        gaps.push(format!(
                            "input {name} as {} shows it was not observed at the failed step",
                            gone.join(" and ")
                        ));
                    } else if ok.inputs.same(&first.inputs, kind).is_none() {
                        gaps.push(format!(
                            "input {name} can't be compared: the two steps were recorded in different ways"
                        ));
                    }
                    continue;
                }
            };
            gaps.push(format!("input {name} was not observed {sides}"));
        }
        let schemas: Vec<ShownBy> = first
            .inputs
            .sources()
            .filter(|(kind, _)| *kind == InputKind::ToolSchema)
            .map(|(_, by)| by)
            .collect();
        if failed.error_class.is_some_and(ErrorClass::is_about_tools)
            && !schemas.is_empty()
            && schemas.iter().all(|by| *by == ShownBy::LoadedTools)
        {
            gaps.push("input tool_schema was seen only as the record of loaded tools, which does not show the schema of every tool".to_string());
        }
        if failed.outcome == Outcome::Failed && failed.error_class.is_none() {
            gaps.push("the failed step has no recorded error class".to_string());
        }
        if of_campaign {
            if self.last_ok.is_none() {
                gaps.push("no campaign step before the failed one is known to have passed, so its inputs were not compared".to_string());
            }
        } else if !failed.is_of_a_session() {
            gaps.push("the failed step belongs to no session, so no earlier steps of its agent were compared".to_string());
        } else if self.last_ok.is_none() {
            gaps.push("no earlier step of this agent is known to have passed".to_string());
        }
        let after = self.last_ok.map_or(0, |ok| ok + 1);
        let unread = self
            .scope
            .iter()
            .filter(|i| **i >= after && **i != self.first)
            .filter(|i| self.at(**i).outcome == Outcome::Unknown && !self.at(**i).only_inputs)
            .count();
        if unread > 0 {
            gaps.push(format!(
                "{unread} steps between the last one that passed and the failure have no recorded result"
            ));
        }
        self.gaps.extend(gaps);
    }

    /// How `kind` compares between the last step that passed and the first failure. The record of
    /// loaded tools does not show every tool's schema, so it can't say that none changed.
    fn across(&self, kind: InputKind) -> Option<bool> {
        let ok = self.at(self.last_ok?);
        ok.inputs
            .sources()
            .filter(|(k, by)| *k == kind && *by != ShownBy::LoadedTools)
            .filter_map(|(_, by)| self.across_by(kind, by))
            .reduce(|all, one| all && one)
    }

    /// The same as far as `by` shows it.
    fn across_by(&self, kind: InputKind, by: ShownBy) -> Option<bool> {
        let ok = self.at(self.last_ok?);
        ok.inputs.same_by(&self.at(self.first).inputs, kind, by)
    }

    /// The last change that `by` shows of `kind` after the last step that passed.
    fn change_inside(&self, kind: InputKind, by: ShownBy) -> Option<usize> {
        let last = *self.changes.get(&(kind, by))?.last()?;
        self.last_ok.is_none_or(|ok| last > ok).then_some(last)
    }

    /// The step a category's suspect is about when `kind` may be behind the failure.
    fn blamed(&self, kind: InputKind) -> usize {
        self.changes
            .keys()
            .filter(|(k, by)| *k == kind && self.across_by(kind, *by) == Some(false))
            .filter_map(|(_, by)| self.change_inside(kind, *by))
            .max()
            .unwrap_or(self.first)
    }

    /// The last step where the record of loaded tools became another one, when the failure is one
    /// that the tools explain and nothing better shows a change of them. Steps that passed since
    /// may have used other tools.
    fn loaded_tools_changed(&self) -> Option<usize> {
        let kind = InputKind::ToolSchema;
        let about_tools = self.at(self.failure).error_class?.is_about_tools();
        let clear = self.changes.keys().any(|(k, by)| {
            *k == kind && !is_moving(kind, *by) && self.across_by(kind, *by) == Some(false)
        });
        let changes = self.changes.get(&(kind, ShownBy::LoadedTools))?;
        changes.last().copied().filter(|_| about_tools && !clear)
    }

    /// The steps of the agent that a failed campaign step ran, subagents included, oldest first.
    fn calls_of_the_agent(&self) -> Vec<usize> {
        let failed = self.at(self.failure);
        if failed.id.kind != LinkKind::CampaignNode || failed.session.is_none() {
            return Vec::new();
        }
        (0..self.steps.len())
            .filter(|i| {
                let step = self.at(*i);
                matches!(step.id.kind, LinkKind::Event | LinkKind::ToolCall)
                    && step.session == failed.session
                    && step.at_ms <= failed.at_ms
                    && !step.only_inputs
            })
            .collect()
    }

    /// The failed steps that the failure names as its causes.
    fn failed_causes(&self) -> BTreeSet<usize> {
        [self.failure, self.first]
            .into_iter()
            .flat_map(|i| &self.at(i).causes)
            .filter_map(|cause| self.by_link.get(cause).copied())
            .filter(|i| *i != self.failure && *i != self.first)
            .filter(|i| self.at(*i).outcome == Outcome::Failed)
            .collect()
    }
}

/// An error that names its own cause: the failure's class, and those of the failed steps it names.
fn explicit_error(view: &View, found: &mut Vec<Found>) {
    if let Some(class) = view.at(view.failure).error_class {
        judge_class(view, class, view.first, false, found);
    }
    for cause in view.failed_causes() {
        if let Some(class) = view.at(cause).error_class {
            judge_class(view, class, cause, true, found);
        }
    }
}

/// What an error class points to. An input that was seen to be the same on both sides is a weaker
/// suspect; one that was not seen is not.
fn judge_class(
    view: &View,
    class: ErrorClass,
    step: usize,
    upstream: bool,
    found: &mut Vec<Found>,
) {
    use Confidence::{High, Low, Medium};
    let across = |kind| if upstream { None } else { view.across(kind) };
    let blamed = |kind| if upstream { step } else { view.blamed(kind) };
    let pick = |kind, changed, unseen, same| match across(kind) {
        Some(false) => changed,
        None => unseen,
        Some(true) => same,
    };
    let (tools, mode, prompt, code) = (
        InputKind::ToolSchema,
        InputKind::PermissionMode,
        InputKind::Prompt,
        InputKind::CodeState,
    );
    let loaded = view.loaded_tools_changed().filter(|_| !upstream);
    let verdicts: Vec<(Category, usize, Confidence)> = match class {
        // The record may differ for another tool, so it does not clear the call itself.
        ErrorClass::SchemaValidation | ErrorClass::UnknownTool if loaded.is_some() => vec![
            (Category::ToolSchema, loaded.unwrap_or(step), Medium),
            (Category::ToolCall, step, Medium),
        ],
        ErrorClass::SchemaValidation | ErrorClass::UnknownTool => vec![
            (
                Category::ToolSchema,
                blamed(tools),
                pick(tools, High, Medium, Low),
            ),
            (Category::ToolCall, step, pick(tools, Medium, Medium, High)),
        ],
        ErrorClass::PermissionDenied => {
            vec![(
                Category::Permission,
                blamed(mode),
                pick(mode, High, High, Medium),
            )]
        }
        // It comes from a tool's result: what the call asked for was too large.
        ErrorClass::ContextLimit => vec![
            (Category::ToolCall, step, High),
            (
                Category::Prompt,
                blamed(prompt),
                pick(prompt, Medium, Medium, Low),
            ),
        ],
        ErrorClass::Timeout | ErrorClass::RateLimited => {
            vec![(Category::Environment, step, High)]
        }
        ErrorClass::NotFound => vec![
            (Category::ToolCall, step, Medium),
            (Category::Code, blamed(code), pick(code, Medium, Low, Low)),
        ],
        ErrorClass::CommandFailed => vec![
            (Category::Code, blamed(code), pick(code, Medium, Low, Low)),
            (Category::ToolCall, step, Low),
        ],
        ErrorClass::Stage(stage) => match stage {
            FailureStage::Timeout
            | FailureStage::Worktree
            | FailureStage::ProgramRefusal
            | FailureStage::Launch
            | FailureStage::Interrupted => vec![(Category::Environment, step, High)],
            FailureStage::StillRunning | FailureStage::Commit => {
                vec![(Category::Environment, step, Medium)]
            }
            FailureStage::SettledLane => vec![(Category::Code, step, Medium)],
            FailureStage::NoChange => vec![(Category::Prompt, step, Medium)],
            FailureStage::VerdictUnreadable => vec![(Category::Prompt, step, Low)],
            // The rejected work is the step before it: `campaign_dependency`.
            FailureStage::VerdictFail
            // Its calls say more: `campaign_calls`.
            | FailureStage::Turn
            | FailureStage::Cancelled
            | FailureStage::Other => Vec::new(),
        },
        ErrorClass::Other => Vec::new(),
    };
    let whose = if upstream {
        "a step the failure names as its cause failed"
    } else {
        "the step failed"
    };
    for (category, step, confidence) in verdicts {
        found.push(Found {
            category,
            step,
            confidence: if upstream {
                confidence.lowered()
            } else {
                confidence
            },
            passed_since: false,
            reason: match class {
                ErrorClass::Stage(stage) => format!("{whose} at the stage {}", stage.as_str()),
                _ => format!("{whose} with the error class {}", class.as_str()),
            },
        });
    }
}

/// An input that changed between the last step that passed and the first failure, or, for one that
/// rarely changes, earlier in the session.
fn changed_input(view: &View, found: &mut Vec<Found>) {
    use Confidence::{High, Low, Medium};
    for (&(kind, by), changes) in &view.changes {
        let (name, moving) = (name_of(kind, by), is_moving(kind, by));
        let loaded = by == ShownBy::LoadedTools;
        let across = view.across_by(kind, by);
        let inside = view
            .change_inside(kind, by)
            .filter(|_| across != Some(true));
        let passed_since = inside.is_none();
        let (step, confidence, mut reason) = if let Some(step) = inside {
            if across == Some(false) {
                (
                    step,
                    if moving { Medium } else { High },
                    format!("the {name} changed here, after the last step that passed and before the failure"),
                )
            } else {
                (
                    step,
                    if moving { Low } else { Medium },
                    format!("the {name} changed here before the failure; no step is known to have passed on the earlier one"),
                )
            }
        } else {
            // Nothing between the last pass and the failure: an input that seldom changes stays a
            // suspect, one that every turn changes does not.
            let earlier = changes
                .iter()
                .rev()
                .find(|c| !moving && view.last_ok.is_some_and(|ok| **c <= ok))
                .copied()
                .or_else(|| view.loaded_tools_changed().filter(|_| loaded));
            let Some(step) = earlier else { continue };
            let passed = view
                .scope
                .iter()
                .filter(|i| **i >= step && view.at(**i).outcome == Outcome::Ok)
                .count();
            (
                step,
                High.lowered(),
                format!("the {name} changed here, earlier in the session; steps that passed since: {passed}"),
            )
        };
        if loaded {
            reason.push_str(
                "; that record is incremental, so this may only mean that other tools were loaded",
            );
        }
        found.push(Found {
            category: Category::of(kind),
            step,
            confidence: if loaded { Low } else { confidence },
            passed_since,
            reason,
        });
    }
}

/// A statement behind the failure that was refuted, rests on a refuted one, or was never checked.
fn doubtful_statement(view: &View, found: &mut Vec<Found>) {
    for (&i, hops) in &view.path {
        let step = view.at(i);
        if step.id.kind != LinkKind::Statement || i == view.failure {
            continue;
        }
        let (confidence, what) = match step.standing {
            Some(Standing::Refuted) => (Confidence::High, "was refuted"),
            Some(Standing::Tainted) => (Confidence::Medium, "rests on a refuted one"),
            Some(Standing::Unverified) | None => (Confidence::Low, "was not checked by anyone"),
            Some(Standing::Verified) => continue,
        };
        found.push(Found {
            category: Category::Statement,
            step: i,
            confidence,
            passed_since: false,
            reason: format!("a statement {hops} links back from the failure {what}"),
        });
    }
}

/// A handoff behind the failure that failed, or whose result nobody verified.
fn doubtful_handoff(view: &View, found: &mut Vec<Found>) {
    for (&i, hops) in &view.path {
        let step = view.at(i);
        if step.id.kind != LinkKind::Handoff || i == view.failure {
            continue;
        }
        let (confidence, what) = if step.outcome == Outcome::Failed {
            // Failed, or declined: the label has the word.
            (Confidence::Medium, "ended without its work done")
        } else if step.standing == Some(Standing::Unverified) {
            (Confidence::Low, "has a result that was not verified")
        } else {
            continue;
        };
        found.push(Found {
            category: Category::Handoff,
            step: i,
            confidence,
            passed_since: false,
            reason: format!("a handoff {hops} links back from the failure {what}"),
        });
    }
}

/// A campaign step works on the commit the step before it left.
fn campaign_dependency(view: &View, found: &mut Vec<Found>) {
    let failed = view.at(view.failure);
    if failed.id.kind != LinkKind::CampaignNode {
        return;
    }
    let rejected = failed.error_class == Some(ErrorClass::Stage(FailureStage::VerdictFail));
    for cause in &failed.causes {
        let Some(&i) = view.by_link.get(cause) else {
            continue;
        };
        if cause.kind != LinkKind::CampaignNode || i == view.failure {
            continue;
        }
        let (confidence, reason) = if failed.never_ran {
            let reason = match view.at(i).outcome {
                Outcome::Failed => "the failed step never ran, because this campaign step failed",
                _ => "the failed step never ran, because this campaign step did not pass",
            };
            (Confidence::High, reason)
        } else if view.at(i).outcome == Outcome::Failed {
            (Confidence::Medium, "the campaign step it depends on failed")
        } else if rejected {
            (
                Confidence::High,
                "the verifier rejected what this campaign step left",
            )
        } else {
            (Confidence::Low, "it works on what this campaign step left")
        };
        found.push(Found {
            category: Category::Code,
            step: i,
            confidence,
            passed_since: false,
            reason: reason.to_string(),
        });
    }
}

/// The tool calls of the agent a campaign step ran. An agent goes on after most failed calls, so
/// only one that nothing passed after counts for more.
fn campaign_calls(view: &View, found: &mut Vec<Found>) {
    let mut calls = view.calls_of_the_agent();
    let ended = |stage| view.at(view.failure).error_class == Some(ErrorClass::Stage(stage));
    let Some(&last) = calls.last() else { return };
    if !view.at(last).is_call {
        // The model could not be reached, and no argument of a call would change that.
        if let Some(class) = view.at(last).error_class {
            judge_class(view, class, last, true, found);
        }
    }
    calls.retain(|i| view.at(*i).is_call);
    if view.at(last).is_call
        && ended(FailureStage::Timeout)
        && view.at(last).outcome == Outcome::Unknown
    {
        found.push(Found {
            category: Category::ToolCall,
            step: last,
            confidence: Confidence::Medium,
            passed_since: false,
            reason: "no result is recorded for the last tool call before the time ran out".into(),
        });
    }
    let failed = calls
        .iter()
        .rev()
        .copied()
        .find(|i| view.at(*i).outcome == Outcome::Failed);
    let Some(step) = failed else { return };
    let (confidence, reason) = if step == last && ended(FailureStage::Turn) {
        (
            Confidence::Medium,
            "the last tool call of this step's agent failed",
        )
    } else {
        (Confidence::Low, "a tool call of this step's agent failed")
    };
    found.push(Found {
        category: Category::ToolCall,
        step,
        confidence,
        passed_since: false,
        reason: reason.to_string(),
    });
    if let Some(class) = view.at(step).error_class.filter(|_| step == last) {
        judge_class(view, class, step, true, found);
    }
}

/// An earlier step of the agent failed and nothing is known to have passed since: what it should have
/// done may be missing. Agents go on after most failed calls, so it is a weak suspect.
fn earlier_failure(view: &View, found: &mut Vec<Found>) {
    if !view.at(view.first).is_of_a_session() {
        return;
    }
    let (after, named) = (view.last_ok.map_or(0, |ok| ok + 1), view.failed_causes());
    let failed: Vec<usize> = view
        .scope
        .iter()
        .copied()
        .filter(|i| *i >= after && *i != view.first && !named.contains(i))
        .filter(|i| view.at(*i).outcome == Outcome::Failed)
        .collect();
    let Some(&step) = failed.first() else { return };
    let category = if view.at(step).is_call {
        Category::ToolCall
    } else {
        Category::Environment
    };
    found.push(Found {
        category,
        step,
        confidence: Confidence::Low,
        passed_since: false,
        reason: format!(
            "an earlier step of this agent failed and nothing is known to have passed since ({} failed steps)",
            failed.len()
        ),
    });
}

/// Another agent, which can be another subagent of the same session or its parent, changed files of
/// the same checkout since the step that failed last passed.
fn code_moved_by_another_agent(view: &View, found: &mut Vec<Found>) {
    let (Some(from), Some(ok)) = (view.code_from, view.last_ok) else {
        return;
    };
    let failed = view.at(view.first);
    if !failed.is_of_a_session() {
        return;
    }
    let (earlier, inside): (Vec<usize>, Vec<usize>) = (from + 1..view.first)
        .filter(|i| {
            let step = view.at(*i);
            step.changes_code
                && step.is_of_a_session()
                && (&step.session, &step.subagent) != (&failed.session, &failed.subagent)
                && step.worktree == failed.worktree
        })
        .partition(|i| *i < ok);
    let about_files = failed.error_class.is_some_and(ErrorClass::is_about_files);
    let confidence = match view.across(InputKind::CodeState) {
        Some(false) => Confidence::Medium,
        None if about_files => Confidence::Medium,
        _ => Confidence::Low,
    };
    for (moved, confidence, when) in [
        (inside, confidence, "the last step that passed"),
        (
            earlier,
            Confidence::Low,
            "this command last passed; other steps passed since",
        ),
    ] {
        let Some(&step) = moved.first() else { continue };
        found.push(Found {
            category: Category::Code,
            step,
            confidence,
            passed_since: false,
            reason: format!(
                "another agent changed files in the same checkout after {when} ({} changes)",
                moved.len()
            ),
        });
    }
}

/// What all the rules say of one suspect.
struct Case {
    confidence: Confidence,
    /// Whether every rule that found it says that steps passed on it since.
    passed_since: bool,
    evidence: Vec<String>,
}

type Merged = BTreeMap<(Category, usize), Case>;

/// The same failure several times in a row is one failure, at its first step.
fn repeated_failure(view: &View, merged: &mut Merged) {
    if view.repeats < 2 {
        return;
    }
    let reason = format!(
        "the same failure happened {} times in a row; this is the first, the later ones are symptoms",
        view.repeats
    );
    if !merged.keys().any(|(_, step)| *step == view.first) {
        merged.insert(
            (Category::ToolCall, view.first),
            Case {
                confidence: Confidence::Low,
                passed_since: false,
                evidence: Vec::new(),
            },
        );
    }
    for ((_, step), case) in merged {
        if *step == view.first {
            case.evidence.push(reason.clone());
        }
    }
}

/// The earliest step where something that matters went another way.
fn first_divergence(view: &View) -> Option<(usize, String)> {
    let failed = view.at(view.failure);
    if failed.never_ran {
        let stopped_by = failed.causes.iter().filter_map(|c| view.by_link.get(c));
        let first = stopped_by.copied().min()?;
        return Some((first, "this campaign step did not pass".into()));
    }
    let mut candidates: Vec<(usize, String)> = Vec::new();
    for (&(kind, by), changes) in &view.changes {
        let first = if by == ShownBy::LoadedTools {
            view.loaded_tools_changed()
        } else {
            changes
                .iter()
                .copied()
                .find(|c| !is_moving(kind, by) || view.last_ok.is_none_or(|ok| *c > ok))
        };
        candidates.extend(first.map(|i| (i, format!("the {} changed", name_of(kind, by)))));
    }
    if view.first != view.failure {
        candidates.push((view.first, "the same failure happened here first".into()));
    }
    for i in view.failed_causes() {
        candidates.push((
            i,
            "a step that the failure names as its cause failed".into(),
        ));
    }
    for &i in view.path.keys() {
        match view.at(i).standing {
            Some(Standing::Refuted) => candidates.push((i, "a refuted statement was made".into())),
            Some(Standing::Tainted) => {
                candidates.push((i, "a statement was made that rests on a refuted one".into()))
            }
            _ => {}
        }
    }
    candidates
        .into_iter()
        .filter(|(i, _)| *i != view.failure)
        .min()
}

/// The one input to change in a replay, and what to hold.
fn swap(view: &View, category: Category, step: usize) -> String {
    let at = view.at(step);
    if view.at(view.failure).never_ran {
        return format!(
            "The failed step never ran, so there is nothing of it to replay. Ask about {} instead.",
            at.id
        );
    }
    let rest = "and keep everything else as it was";
    let before = |what: &str| {
        format!(
            "Replay the failed step with the {what} as before {}, {rest}.",
            at.id
        )
    };
    match category {
        Category::Statement => format!(
            "Replay the failed step without {} in what the agent is given, {rest}.",
            at.id
        ),
        Category::Handoff => format!(
            "Replay the failed step with a checked result in place of {}, {rest}.",
            at.id
        ),
        Category::Memory => before("memory and instruction files"),
        Category::ToolSchema => before("tool schemas"),
        Category::Permission => format!(
            "Replay the failed step in the permission mode of the last step that passed, or one that allows it, {rest}."
        ),
        Category::Model => before("model"),
        Category::Prompt if at.error_class == Some(ErrorClass::ContextLimit) => {
            format!("Replay the failed step with a shorter prompt and context, {rest}.")
        }
        Category::Prompt => before("prompt"),
        Category::Code if at.id.kind == LinkKind::CampaignNode && step != view.failure => format!(
            "Replay the failed step on other work in place of what {} left, {rest}.",
            at.id
        ),
        Category::Code => match view.last_ok {
            Some(ok) => format!(
                "Replay the failed step on the files as they were at {}, {rest}.",
                // The last step that passed already ran on what changed before it.
                view.at(view.code_from.filter(|_| step < ok).unwrap_or(ok)).id
            ),
            None => format!("Replay the failed step on the files as they were before {}, {rest}.", at.id),
        },
        Category::ToolCall => format!(
            "Replay from the step before {} with corrected arguments for that one call, {rest}.",
            at.id
        ),
        Category::Environment
            if matches!(at.error_class, Some(ErrorClass::Stage(stage)) if stage != FailureStage::Timeout) =>
        {
            format!("Put right what stopped {} and replay it, {rest}.", at.id)
        }
        Category::Environment => format!(
            "Replay the failed step later or with a longer time limit, {rest}."
        ),
    }
}

/// The campaign steps that the one at `failure` depends on, through any number of steps, oldest
/// first. None for one that never ran: it had no inputs.
fn depended_on(steps: &[&Step], by_link: &HashMap<&Link, usize>, failure: usize) -> Vec<usize> {
    let mut found = BTreeSet::new();
    let mut from = vec![failure];
    if steps[failure].never_ran {
        from.clear();
    }
    while let Some(i) = from.pop() {
        for cause in &steps[i].causes {
            let before = by_link.get(cause).copied();
            let before = before.filter(|b| *b < failure && cause.kind == LinkKind::CampaignNode);
            from.extend(before.filter(|b| found.insert(*b)));
        }
    }
    found.into_iter().collect()
}

/// The times between which another agent's edit may be behind the failure: when the step that failed
/// last passed, or else the last step that passed, and the first failure. Only for a session's.
pub(crate) fn window(trace: &Trace) -> Option<(u64, u64)> {
    let view = View::new(trace)?;
    if !view.at(view.first).is_of_a_session() {
        return None;
    }
    Some((view.at(view.code_from?).at_ms, view.at(view.first).at_ms))
}

/// What every rule found, by suspect.
fn suspicions(view: &View) -> Merged {
    let mut found = Vec::new();
    let rules: &[fn(&View, &mut Vec<Found>)] = if view.at(view.failure).never_ran {
        // What is behind the step that stopped it is that step's own answer.
        &[campaign_dependency]
    } else {
        &[
            explicit_error,
            changed_input,
            doubtful_statement,
            doubtful_handoff,
            campaign_dependency,
            campaign_calls,
            earlier_failure,
            code_moved_by_another_agent,
        ]
    };
    for rule in rules {
        rule(view, &mut found);
    }
    let mut merged = Merged::new();
    for Found {
        category,
        step,
        confidence,
        passed_since,
        reason,
    } in found
    {
        let case = merged.entry((category, step)).or_insert(Case {
            confidence,
            passed_since,
            evidence: Vec::new(),
        });
        case.confidence = case.confidence.max(confidence);
        case.passed_since &= passed_since;
        if !case.evidence.contains(&reason) {
            case.evidence.push(reason);
        }
    }
    repeated_failure(view, &mut merged);
    merged
}

/// The steps that are suspected under `category`, also those a list of suspects has no room for.
pub(crate) fn suspected_steps(trace: &Trace, category: Category) -> Vec<Link> {
    let Some(view) = View::new(trace) else {
        return Vec::new();
    };
    suspicions(&view)
        .keys()
        .filter(|(of, _)| *of == category)
        .map(|(_, step)| view.at(*step).id.clone())
        .collect()
}

/// Ranks what may have made `trace.failure` fail.
#[must_use]
pub fn analyze(trace: &Trace, trials: &[Trial]) -> Analysis {
    let Some(view) = View::new(trace) else {
        let mut gaps: BTreeSet<String> = trace.gaps.iter().cloned().collect();
        gaps.insert(format!("{} is not among the steps", trace.failure));
        let (gaps, gaps_total) = bounded(gaps.into_iter().collect(), MAX_GAPS);
        return Analysis {
            failure: None,
            suspects: Vec::new(),
            suspects_total: 0,
            first_divergence: None,
            truncated: gaps.len() < gaps_total,
            gaps,
            gaps_total,
            trials: Vec::new(),
        };
    };

    let mut merged = suspicions(&view);

    let mut gaps = view.gaps.clone();
    let (trials, left_out) = trials::summarize(&about_one_suspect(&view, &merged, trials));
    if left_out > 0 {
        gaps.insert(format!("{left_out} recorded replays were not counted"));
    }
    let mut statuses: BTreeMap<(Category, usize), Status> = BTreeMap::new();
    for summary in &trials {
        weigh(&view, summary, &mut merged, &mut statuses, &mut gaps);
    }

    let mut ranked: Vec<_> = merged
        .into_iter()
        .map(|(key, case)| {
            let status = statuses.get(&key).copied().unwrap_or(Status::Suspected);
            (
                status,
                std::cmp::Reverse(case.confidence),
                // Of two that are as likely, the one that nothing passed on since comes first.
                case.passed_since,
                key.1,
                key.0,
                case.evidence,
            )
        })
        .collect();
    ranked.sort();
    let suspects_total = ranked.len();
    let mut truncated = view.cut || suspects_total > MAX_SUSPECTS;
    let suspects = ranked
        .into_iter()
        .take(MAX_SUSPECTS)
        .map(|(status, confidence, _, step, category, evidence)| {
            let (evidence, evidence_total) = bounded(evidence, MAX_EVIDENCE);
            truncated |= evidence.len() < evidence_total;
            Suspect {
                category,
                step: view.at(step).clone(),
                confidence: confidence.0,
                status,
                evidence,
                evidence_total,
                swap: swap(&view, category, step),
            }
        })
        .collect();
    let (gaps, gaps_total) = bounded(gaps.into_iter().collect(), MAX_GAPS);
    truncated |= gaps.len() < gaps_total;
    Analysis {
        failure: Some(view.at(view.failure).clone()),
        suspects,
        suspects_total,
        first_divergence: first_divergence(&view).map(|(i, why)| (view.at(i).clone(), why)),
        gaps,
        gaps_total,
        trials,
        truncated,
    }
}

fn bounded(mut list: Vec<String>, most: usize) -> (Vec<String>, usize) {
    let total = list.len();
    list.truncate(most);
    (list, total)
}

/// The trials, each naming its suspect by that suspect's own id. One that names only a category
/// is about the category's suspect when there is one of it, and about none of them otherwise.
fn about_one_suspect(view: &View, merged: &Merged, trials: &[Trial]) -> Vec<Trial> {
    trials
        .iter()
        .map(|trial| {
            let mut of_category = merged.keys().filter(|(c, _)| *c == trial.changed);
            let step = match &trial.step {
                Some(step) => view.by_link.get(step).copied(),
                None => match (of_category.next(), of_category.next()) {
                    (Some((_, only)), None) => Some(*only),
                    _ => None,
                },
            };
            Trial {
                step: step
                    .map(|i| view.at(i).id.clone())
                    .or_else(|| trial.step.clone()),
                ..trial.clone()
            }
        })
        .collect()
}

/// Puts what the replays say on the suspect they are about.
fn weigh(
    view: &View,
    summary: &Summary,
    merged: &mut Merged,
    statuses: &mut BTreeMap<(Category, usize), Status>,
    gaps: &mut BTreeSet<String>,
) {
    if summary.step.is_none() && summary.change.runs == 0 {
        // Baselines alone: nothing was changed, so there is no suspect to name.
        return;
    }
    let several = summary.step.is_none() && merged.keys().any(|(c, _)| *c == summary.category);
    if several {
        gaps.insert(format!(
            "replays were recorded for {} without saying which of its suspects they changed",
            summary.category.as_str()
        ));
        return;
    }
    let step = match &summary.step {
        Some(step) => match view.by_link.get(step) {
            Some(i) => *i,
            None => {
                gaps.insert(format!("{step} has recorded replays and was not found"));
                return;
            }
        },
        None => view.failure,
    };
    let key = (summary.category, step);
    let status = match summary.verdict {
        Verdict::Supported => Status::Supported,
        Verdict::Refuted => Status::Refuted,
        Verdict::Inconclusive { .. } => Status::Suspected,
    };
    let evidence = match merged.entry(key) {
        Entry::Occupied(suspect) => &mut suspect.into_mut().evidence,
        Entry::Vacant(_) if status != Status::Supported => return,
        Entry::Vacant(place) => {
            let reason = "nothing in the record pointed here; the replays did".to_string();
            let case = Case {
                confidence: Confidence::Low,
                passed_since: false,
                evidence: vec![reason],
            };
            &mut place.insert(case).evidence
        }
    };
    if summary.change.runs > 0 {
        evidence.insert(0, replays(summary));
    }
    statuses.insert(key, status);
}

/// What the replays of one suspect say, in a sentence.
fn replays(summary: &Summary) -> String {
    let Arm { passed, runs } = summary.change;
    let control = summary.baseline;
    let counts = format!(
        "{passed} of {runs} replays passed with the change, {} of {} without it",
        control.passed, control.runs
    );
    match summary.verdict {
        Verdict::Inconclusive {
            change_needed,
            baseline_needed,
        } => format!(
            "{counts}; at least {change_needed} more with it and {baseline_needed} more without it are needed"
        ),
        _ if control.runs > 0 && control.passed == control.runs => {
            format!("{counts}; the failure did not come back without the change either")
        }
        Verdict::Supported | Verdict::Refuted => counts,
    }
}

#[cfg(test)]
mod tests;
