// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Why a step failed: a pure function from the steps behind it to ranked suspects.
//!
//! Fixed rules, no model and no clock: the same steps in any order give the same answer. Each rule
//! is a function in [`analyze`]'s list and says in words what it saw. Reading alone never gets a
//! suspect past `suspected`; replays do ([`super::trials`]).
//!
//! Inputs are compared within one agent's own steps (a session, or one subagent of it), between the
//! last step that passed and the first failure. When the same step failed the same way several times
//! in a row, the first time is the failure that is explained and the later ones are symptoms.

use super::inputs::InputKind;
use super::links::{Link, LinkKind};
use super::trials::{self, Arm, Summary, Trial, Verdict};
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

/// The `error_class` of a `session.tool_error` row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
        }
    }

    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == text)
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
    pub outcome: Outcome,
    pub error_class: Option<ErrorClass>,
    /// The inputs in force when it ran.
    pub inputs: super::inputs::InputSet,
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
            outcome: Outcome::Unknown,
            error_class: None,
            inputs: super::inputs::InputSet::default(),
            causes: Vec::new(),
            delivered: Vec::new(),
            made_by: Vec::new(),
            standing: None,
            changes_code: false,
            only_inputs: false,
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
    /// The steps of the failing agent before `first`, oldest first, and `first`.
    scope: Vec<usize>,
    /// The last of them that is known to have passed.
    last_ok: Option<usize>,
    /// Where each input changed within `scope`, oldest first.
    changes: BTreeMap<InputKind, Vec<usize>>,
    /// The steps behind the failure by links, handoffs and messages, and how many links back.
    path: BTreeMap<usize, u32>,
    gaps: BTreeSet<String>,
    cut: bool,
}

/// Inputs that change in ordinary work: each turn has its own prompt, each commit its own state.
/// Such a change matters only between the last step that passed and the failure.
fn is_moving(kind: InputKind) -> bool {
    matches!(kind, InputKind::Prompt | InputKind::CodeState)
}

fn name_of(kind: InputKind) -> &'static str {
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
    a.outcome == Outcome::Failed && a.label == b.label && a.error_class == b.error_class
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

        let mut scope: Vec<usize> = (0..failure)
            .filter(|i| {
                let step = steps[*i];
                failed.is_of_a_session()
                    && step.is_of_a_session()
                    && step.session == failed.session
                    && step.subagent == failed.subagent
            })
            .collect();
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
        scope.push(first);

        let mut changes: BTreeMap<InputKind, Vec<usize>> = BTreeMap::new();
        for kind in InputKind::ALL {
            let mut before: Option<usize> = None;
            for &i in &scope {
                if steps[i].inputs.get(kind).is_none() {
                    continue;
                }
                if before
                    .is_some_and(|b| steps[b].inputs.same(&steps[i].inputs, kind) == Some(false))
                {
                    changes.entry(kind).or_default().push(i);
                }
                before = Some(i);
            }
        }

        let mut view = Self {
            steps,
            by_link,
            failure,
            first,
            repeats,
            scope,
            last_ok,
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
                (Some(_), Some(_)) => {
                    if ok.inputs.same(&first.inputs, kind).is_none() {
                        gaps.push(format!(
                            "input {name} can't be compared: its digests have different keys"
                        ));
                    }
                    continue;
                }
            };
            gaps.push(format!("input {name} was not observed {sides}"));
        }
        if failed.outcome == Outcome::Failed && failed.error_class.is_none() {
            gaps.push("the failed step has no recorded error class".to_string());
        }
        if !failed.is_of_a_session() {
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

    /// How `kind` compares between the last step that passed and the first failure.
    fn across(&self, kind: InputKind) -> Option<bool> {
        let ok = self.at(self.last_ok?);
        ok.inputs.same(&self.at(self.first).inputs, kind)
    }

    /// The last change of `kind` after the last step that passed.
    fn change_inside(&self, kind: InputKind) -> Option<usize> {
        let last = *self.changes.get(&kind)?.last()?;
        self.last_ok.is_none_or(|ok| last > ok).then_some(last)
    }

    /// The step a category's suspect is about when `kind` may be behind the failure.
    fn blamed(&self, kind: InputKind) -> usize {
        match self.across(kind) {
            Some(false) => self.change_inside(kind).unwrap_or(self.first),
            _ => self.first,
        }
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
    let verdicts: Vec<(Category, usize, Confidence)> = match class {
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
        ErrorClass::ContextLimit => {
            vec![(
                Category::Prompt,
                blamed(prompt),
                pick(prompt, High, High, Medium),
            )]
        }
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
            reason: format!("{whose} with the error class {}", class.as_str()),
        });
    }
}

/// An input that changed between the last step that passed and the first failure, or, for one that
/// rarely changes, earlier in the session.
fn changed_input(view: &View, found: &mut Vec<Found>) {
    use Confidence::{High, Low, Medium};
    for (&kind, changes) in &view.changes {
        let (name, moving) = (name_of(kind), is_moving(kind));
        let across = view.across(kind);
        let inside = view.change_inside(kind).filter(|_| across != Some(true));
        let (step, confidence, reason) = if let Some(step) = inside {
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
                .find(|c| !moving && view.last_ok.is_some_and(|ok| **c <= ok));
            let Some(&step) = earlier else { continue };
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
        found.push(Found {
            category: Category::of(kind),
            step,
            confidence,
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
            (Confidence::Medium, "ended as failed")
        } else if step.standing == Some(Standing::Unverified) {
            (Confidence::Low, "has a result that was not verified")
        } else {
            continue;
        };
        found.push(Found {
            category: Category::Handoff,
            step: i,
            confidence,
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
    for cause in &failed.causes {
        let Some(&i) = view.by_link.get(cause) else {
            continue;
        };
        if cause.kind != LinkKind::CampaignNode || i == view.failure {
            continue;
        }
        let (confidence, reason) = if view.at(i).outcome == Outcome::Failed {
            (Confidence::Medium, "the campaign step it depends on failed")
        } else {
            (Confidence::Low, "it works on what this campaign step left")
        };
        found.push(Found {
            category: Category::Code,
            step: i,
            confidence,
            reason: reason.to_string(),
        });
    }
}

/// Another session changed files of the same checkout between the last step that passed and the
/// failure.
fn code_moved_by_another_session(view: &View, found: &mut Vec<Found>) {
    let (Some(ok), failed) = (view.last_ok, view.at(view.first)) else {
        return;
    };
    let moved: Vec<usize> = (ok + 1..view.first)
        .filter(|i| {
            let step = view.at(*i);
            step.changes_code
                && step.is_of_a_session()
                && step.session != failed.session
                && step.worktree == failed.worktree
        })
        .collect();
    let Some(&step) = moved.first() else { return };
    let confidence = if view.across(InputKind::CodeState) == Some(false) {
        Confidence::Medium
    } else {
        Confidence::Low
    };
    found.push(Found {
        category: Category::Code,
        step,
        confidence,
        reason: format!(
            "another session changed files in the same checkout after the last step that passed ({} changes)",
            moved.len()
        ),
    });
}

type Merged = BTreeMap<(Category, usize), (Confidence, Vec<String>)>;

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
            (Confidence::Low, Vec::new()),
        );
    }
    for ((_, step), (_, evidence)) in merged {
        if *step == view.first {
            evidence.push(reason.clone());
        }
    }
}

/// The earliest step where something that matters went another way.
fn first_divergence(view: &View) -> Option<(usize, String)> {
    let mut candidates: Vec<(usize, String)> = Vec::new();
    for (&kind, changes) in &view.changes {
        let first = changes
            .iter()
            .copied()
            .find(|c| !is_moving(kind) || view.last_ok.is_none_or(|ok| *c > ok));
        candidates.extend(first.map(|i| (i, format!("the {} changed", name_of(kind)))));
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
        Category::Code => match view.last_ok {
            Some(ok) => format!(
                "Replay the failed step on the files as they were at {}, {rest}.",
                view.at(ok).id
            ),
            None => format!("Replay the failed step on the files as they were before {}, {rest}.", at.id),
        },
        Category::ToolCall => format!(
            "Replay from the step before {} with corrected arguments for that one call, {rest}.",
            at.id
        ),
        Category::Environment => format!(
            "Replay the failed step later or with a longer time limit, {rest}."
        ),
    }
}

/// The time of the last step that passed and of the first failure, when both are known.
pub(crate) fn window(trace: &Trace) -> Option<(u64, u64)> {
    let view = View::new(trace)?;
    Some((view.at(view.last_ok?).at_ms, view.at(view.first).at_ms))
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

    let mut found = Vec::new();
    for rule in [
        explicit_error,
        changed_input,
        doubtful_statement,
        doubtful_handoff,
        campaign_dependency,
        code_moved_by_another_session,
    ] {
        rule(&view, &mut found);
    }
    let mut merged = Merged::new();
    for Found {
        category,
        step,
        confidence,
        reason,
    } in found
    {
        let (best, evidence) = merged
            .entry((category, step))
            .or_insert((confidence, Vec::new()));
        *best = (*best).max(confidence);
        if !evidence.contains(&reason) {
            evidence.push(reason);
        }
    }
    repeated_failure(&view, &mut merged);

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
        .map(|(key, (confidence, evidence))| {
            let status = statuses.get(&key).copied().unwrap_or(Status::Suspected);
            (
                status,
                std::cmp::Reverse(confidence),
                key.1,
                key.0,
                evidence,
            )
        })
        .collect();
    ranked.sort();
    let suspects_total = ranked.len();
    let mut truncated = view.cut || suspects_total > MAX_SUSPECTS;
    let suspects = ranked
        .into_iter()
        .take(MAX_SUSPECTS)
        .map(|(status, confidence, step, category, evidence)| {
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
        Entry::Occupied(suspect) => &mut suspect.into_mut().1,
        Entry::Vacant(_) if status != Status::Supported => return,
        Entry::Vacant(place) => {
            let reason = "nothing in the record pointed here; the replays did".to_string();
            &mut place.insert((Confidence::Low, vec![reason])).1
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
