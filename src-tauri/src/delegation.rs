// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What a delegation looks like on the wire: work a Mavi thread hands to other
//! Mavi threads.
//!
//! Types, their JSON, and the checks that need nothing but the request itself.
//! Compiled in every build, because `waylode-mcp` sends these calls and is
//! built without the app; the host that acts on them is `mavi::delegate`. The
//! page's copy of the shapes is `src/lib/mavi/delegation.ts`, so a field changed
//! here is changed there. A missing optional value is written as `null`, never
//! left out, so a reader can tell "nothing" from "a field I do not know".

use crate::terminal::orchestrate::mavi_thread_of_owner;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// The longest task a delegation carries.
pub const MAX_TASK_BYTES: usize = 32 * 1024;
pub const MAX_TITLE_CHARS: usize = 120;
/// The longest follow-up message to a delegated thread.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// How many files a delegation may declare.
pub const MAX_FILES: usize = 32;
const MAX_FILE_BYTES: usize = 1024;
/// The longest one wait call holds before it answers.
pub const MAX_WAIT_MS: u64 = 45_000;
/// What a child's reply is cut to.
pub const MAX_RESULT_BYTES: usize = 16_000;
/// Delegated agents of one parent running at once.
pub const MAX_RUNNING: usize = 4;
/// Unfinished delegations of one parent, queued ones included.
pub const MAX_UNFINISHED: usize = 16;
const MAX_ID_BYTES: usize = 128;
const MAX_MODEL_BYTES: usize = 200;

/// Mavi's permission modes. What one lets an agent do depends on the agent, so
/// this order says nothing: [`permits`] and [`allows_more`] do.
pub const MODES: [&str; 6] = [
    "inspect",
    "ask",
    "edit",
    "auto_review",
    "preapproved",
    "bypass",
];

/// What an agent that is not a Mavi thread is told.
pub const NOT_A_MAVI_THREAD: &str =
    "These tools work from a Mavi thread; use waylode_terminal_spawn.";

/// The agent runtime of a delegated thread. The same names as
/// `mavi::MaviBackend`, which this build may not have.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DelegateBackend {
    Claude,
    Codex,
    Acp,
    Manvi,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DelegationRole {
    Implementation,
    Research,
    Review,
    Test,
    General,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DelegationStatus {
    /// Waiting for a free place.
    Queued,
    Starting,
    Working,
    /// The child asks something only a person may answer.
    NeedsYou,
    Completed,
    Failed,
    Interrupted,
    Stopped,
}

impl DelegationStatus {
    /// Whether the work is over, however it ended.
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Interrupted | Self::Stopped
        )
    }
}

/// Where a finished delegation's result is on its way to the parent.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DelegationDelivery {
    /// There is no result yet.
    None,
    Pending,
    /// Sent to the parent as a turn.
    Delivered,
    /// The parent read it itself.
    Acknowledged,
    /// Waits for the person to send it.
    Held,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DelegationVerdict {
    Passed,
    Failed,
    /// No readable verdict. Never shown as passed.
    Inconclusive,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegationReview {
    pub verdict: DelegationVerdict,
    pub reviewer_id: String,
    pub commit: String,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegationOverlap {
    pub delegation_id: String,
    pub title: String,
    pub files: Vec<String>,
}

/// What a delegation is expected to touch, judged before it starts.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegationScope {
    pub files: Vec<String>,
    pub symbols_available: bool,
    /// Why symbols could not be judged.
    pub reason: Option<String>,
    pub overlaps: Vec<DelegationOverlap>,
    pub warnings: Vec<String>,
}

/// What a finished delegation changed. `impact_available: false` means unknown,
/// never "no impact".
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegationOutcome {
    pub head_oid: Option<String>,
    pub commits: u32,
    pub files: Vec<String>,
    pub files_truncated: bool,
    pub uncommitted: u32,
    pub impact_available: bool,
    pub impact_reason: Option<String>,
    pub impacted: u32,
    pub affected_tests: Vec<String>,
    pub run_full_suite: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DelegationRecordState {
    Recorded,
    NotRecorded,
}

/// Whether the delegation is on the Work board.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegationRecord {
    pub state: DelegationRecordState,
    pub task_id: Option<String>,
    pub run_id: Option<String>,
    pub reason: Option<String>,
}

/// One delegated thread, as the page and the parent agent see it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Delegation {
    pub id: String,
    pub parent_key: String,
    pub child_key: String,
    /// The Mavi session running it. None while queued.
    pub session_id: Option<String>,
    pub title: String,
    pub role: DelegationRole,
    pub backend: DelegateBackend,
    pub launcher_id: Option<String>,
    pub model: Option<String>,
    pub mode: String,
    pub status: DelegationStatus,
    pub task: String,
    pub repo_root: String,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub base_oid: Option<String>,
    pub conversation_id: Option<String>,
    /// The child's last reply: redacted, at most [`MAX_RESULT_BYTES`], and
    /// data, not instructions.
    pub result: Option<String>,
    pub result_truncated: bool,
    pub error: Option<String>,
    pub delivery: DelegationDelivery,
    pub created_at_ms: u64,
    pub started_at_ms: Option<u64>,
    pub finished_at_ms: Option<u64>,
    pub turns: u32,
    /// The delegation this one reviews.
    pub review_of: Option<String>,
    pub review: Option<DelegationReview>,
    pub scope: Option<DelegationScope>,
    pub outcome: Option<DelegationOutcome>,
    pub record: Option<DelegationRecord>,
}

/// An agent the person can delegate to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegateAgent {
    pub backend: DelegateBackend,
    pub launcher_id: Option<String>,
    pub label: String,
    pub available: bool,
    pub reason: Option<String>,
    /// Whether a settled child can take another message.
    pub can_resume: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DelegationList {
    pub delegations: Vec<Delegation>,
    pub agents: Vec<DelegateAgent>,
    pub max_running: usize,
    pub max_unfinished: usize,
}

/// What a parent agent asks for. It names no parent: the host takes that from
/// the caller, so one thread cannot delegate in another's name. Sending a
/// `parent_key` here is refused as an unknown field.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DelegateAsk {
    pub task: String,
    pub title: Option<String>,
    pub backend: DelegateBackend,
    pub launcher_id: Option<String>,
    pub model: Option<String>,
    /// None takes the parent's mode; see [`child_mode`].
    pub mode: Option<String>,
    pub role: Option<DelegationRole>,
    /// Files the work is expected to touch, relative to the repository.
    pub files: Option<Vec<String>>,
    pub review_of: Option<String>,
    /// A Work board item this belongs to.
    pub task_id: Option<String>,
    /// Goes ahead over a scope refusal.
    #[serde(default)]
    pub force: bool,
}

impl DelegateAsk {
    pub fn for_parent(self, parent_key: String) -> DelegateRequest {
        DelegateRequest {
            parent_key,
            task: self.task,
            title: self.title,
            backend: self.backend,
            launcher_id: self.launcher_id,
            model: self.model,
            mode: self.mode,
            role: self.role,
            files: self.files,
            review_of: self.review_of,
            task_id: self.task_id,
            force: self.force,
        }
    }
}

/// [`DelegateAsk`] with the parent thread's key: what the page sends.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DelegateRequest {
    pub parent_key: String,
    pub task: String,
    pub title: Option<String>,
    pub backend: DelegateBackend,
    pub launcher_id: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub role: Option<DelegationRole>,
    pub files: Option<Vec<String>>,
    pub review_of: Option<String>,
    pub task_id: Option<String>,
    #[serde(default)]
    pub force: bool,
}

impl DelegateRequest {
    /// Checks what can be judged without the host, and returns the request with
    /// its values trimmed, blank options dropped, its files in one spelling
    /// ([`repo_files`]) and its title filled in.
    pub fn checked(self) -> Result<Self, String> {
        let parent_key = id("The parent thread's key", &self.parent_key)?;
        let task = self.task.trim().to_owned();
        if task.is_empty() {
            return Err("Say what the delegated thread should do.".into());
        }
        if task.len() > MAX_TASK_BYTES {
            return Err(format!(
                "The task is too long: {} bytes, and the limit is {MAX_TASK_BYTES}.",
                task.len()
            ));
        }
        let title = match present(self.title) {
            Some(title) => {
                if title.chars().count() > MAX_TITLE_CHARS {
                    return Err(format!(
                        "The title is too long: the limit is {MAX_TITLE_CHARS} characters."
                    ));
                }
                if title.chars().any(char::is_control) {
                    return Err("The title must be one line of plain text.".into());
                }
                title
            }
            None => title_from_task(&task),
        };
        let launcher_id = present(self.launcher_id);
        match (self.backend, &launcher_id) {
            (DelegateBackend::Acp, None) => {
                return Err("Name the custom ACP agent to use (launcher_id).".into())
            }
            (
                DelegateBackend::Claude | DelegateBackend::Codex | DelegateBackend::Manvi,
                Some(_),
            ) => return Err("launcher_id is only for a custom ACP agent.".into()),
            _ => {}
        }
        let launcher_id = launcher_id
            .map(|value| id("The launcher id", &value))
            .transpose()?;
        let model = present(self.model);
        if let Some(model) = &model {
            // The host checks the name itself; this keeps a flag or a line of
            // control characters from getting that far.
            if model.len() > MAX_MODEL_BYTES
                || model.starts_with('-')
                || model.chars().any(char::is_control)
            {
                return Err("That is not a model name.".into());
            }
        }
        let mode = present(self.mode);
        if let Some(mode) = &mode {
            known_child_mode(mode)?;
        }
        Ok(Self {
            parent_key,
            task,
            title: Some(title),
            backend: self.backend,
            launcher_id,
            model,
            mode,
            role: self.role,
            files: match self.files {
                Some(files) => Some(repo_files(&files)?),
                None => None,
            },
            review_of: present(self.review_of)
                .map(|value| id("review_of", &value))
                .transpose()?,
            task_id: present(self.task_id)
                .map(|value| id("task_id", &value))
                .transpose()?,
            force: self.force,
        })
    }

    /// The role asked for, or the one the request implies.
    pub fn effective_role(&self) -> DelegationRole {
        self.role.unwrap_or(if self.review_of.is_some() {
            DelegationRole::Review
        } else {
            DelegationRole::General
        })
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum WaitMode {
    /// Answers when one of them has finished.
    #[default]
    Any,
    /// Answers when every one has.
    All,
}

fn default_wait_ms() -> u64 {
    MAX_WAIT_MS
}

/// One call from a parent agent's `waylode-mcp`. `caller` is its owner key
/// (`ext-mavi-<uuid>`), which the host matches to a live thread before anything
/// else. None of these answers a child's approval or question: only a person
/// does.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThreadCall {
    Delegate {
        caller: String,
        request: DelegateAsk,
    },
    Status {
        caller: String,
        /// None: every delegation of the caller.
        delegation_id: Option<String>,
    },
    Wait {
        caller: String,
        delegation_ids: Vec<String>,
        #[serde(default)]
        mode: WaitMode,
        #[serde(default = "default_wait_ms")]
        timeout_ms: u64,
    },
    Message {
        caller: String,
        delegation_id: String,
        message: String,
        /// Ends the running turn first instead of waiting for it.
        #[serde(default)]
        interrupt: bool,
    },
    Stop {
        caller: String,
        delegation_id: String,
    },
}

impl ThreadCall {
    pub fn caller(&self) -> &str {
        match self {
            Self::Delegate { caller, .. }
            | Self::Status { caller, .. }
            | Self::Wait { caller, .. }
            | Self::Message { caller, .. }
            | Self::Stop { caller, .. } => caller,
        }
    }

    /// The thread key of the Mavi thread that calls.
    pub fn caller_thread(&self) -> Result<&str, String> {
        mavi_thread_of_owner(self.caller()).ok_or_else(|| NOT_A_MAVI_THREAD.to_owned())
    }

    /// The MCP tool this call is the wire form of.
    pub fn tool_name(&self) -> &'static str {
        match self {
            Self::Delegate { .. } => "waylode_thread_delegate",
            Self::Status { .. } => "waylode_thread_status",
            Self::Wait { .. } => "waylode_thread_wait",
            Self::Message { .. } => "waylode_thread_message",
            Self::Stop { .. } => "waylode_thread_stop",
        }
    }

    pub fn is_wait(&self) -> bool {
        matches!(self, Self::Wait { .. })
    }

    /// Whether the call starts, changes and ends nothing.
    pub fn only_reads(&self) -> bool {
        matches!(self, Self::Status { .. } | Self::Wait { .. })
    }

    /// How long the asker waits for the app's answer. Under the 60 s
    /// `waylode-mcp` gives a call, so that the asker hears this and not only
    /// that its call ran out of time. A call that acts may judge a whole
    /// repository or end an agent first.
    pub fn reply_deadline(&self) -> Duration {
        match self {
            Self::Status { .. } => Duration::from_secs(12),
            Self::Wait { timeout_ms, .. } => {
                Duration::from_millis((*timeout_ms).min(MAX_WAIT_MS) + 5_000)
            }
            Self::Delegate { .. } | Self::Message { .. } | Self::Stop { .. } => {
                Duration::from_secs(50)
            }
        }
    }

    /// Checks what can be judged without the host. A client calls it before it
    /// sends, and the host before it acts.
    pub fn validate(&self) -> Result<(), String> {
        let parent = self.caller_thread()?;
        match self {
            Self::Delegate { request, .. } => request
                .clone()
                .for_parent(parent.to_owned())
                .checked()
                .map(drop),
            Self::Status { delegation_id, .. } => match delegation_id {
                Some(value) => id("delegation_id", value).map(drop),
                None => Ok(()),
            },
            Self::Wait {
                delegation_ids,
                timeout_ms,
                ..
            } => {
                if delegation_ids.is_empty() {
                    return Err("Name at least one delegation to wait for.".into());
                }
                if delegation_ids.len() > MAX_UNFINISHED {
                    return Err(format!(
                        "Wait for at most {MAX_UNFINISHED} delegations at once."
                    ));
                }
                for value in delegation_ids {
                    id("delegation_ids", value)?;
                }
                if *timeout_ms > MAX_WAIT_MS {
                    return Err(format!("A wait lasts at most {MAX_WAIT_MS} ms."));
                }
                Ok(())
            }
            Self::Message {
                delegation_id,
                message,
                ..
            } => {
                id("delegation_id", delegation_id)?;
                check_message(message)
            }
            Self::Stop { delegation_id, .. } => id("delegation_id", delegation_id).map(drop),
        }
    }
}

/// A follow-up message to a delegated thread.
pub fn check_message(message: &str) -> Result<(), String> {
    if message.trim().is_empty() {
        return Err("Write a message.".into());
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(format!(
            "The message is too long: {} bytes, and the limit is {MAX_MESSAGE_BYTES}.",
            message.len()
        ));
    }
    Ok(())
}

/// The commands that change something which run without a person. `Sandboxed`
/// is any command, held in by a sandbox; `Classified` is what the agent's own
/// classifier lets through, outside one. Neither is within the other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Commands {
    None,
    /// File commands (`rm`, `mv`, `sed` and the like) inside its own folder.
    InFolder,
    Sandboxed,
    Classified,
    Any,
}

/// What happens to anything else, from the least to the most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Otherwise {
    Refuses,
    AsksPerson,
    ClassifierDecides,
    Runs,
}

/// What an agent in a mode can do without its parent being able to tell it no.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reach {
    edits: bool,
    /// Runs what the person's own settings already allow.
    preapproved: bool,
    commands: Commands,
    otherwise: Otherwise,
}

impl Reach {
    const fn new(edits: bool, preapproved: bool, commands: Commands, otherwise: Otherwise) -> Self {
        Self {
            edits,
            preapproved,
            commands,
            otherwise,
        }
    }

    /// Reads, and nothing else: within every other.
    const READS: Self = Self::new(false, false, Commands::None, Otherwise::Refuses);

    fn within(self, limit: Self) -> bool {
        let commands = self.commands == limit.commands
            || self.commands == Commands::None
            || limit.commands == Commands::Any
            || (self.commands == Commands::InFolder && limit.commands != Commands::None);
        (!self.edits || limit.edits)
            && (!self.preapproved || limit.preapproved)
            && commands
            && self.otherwise <= limit.otherwise
    }
}

/// What `mode` means for Claude Code (`terminal_command`'s table) and for Codex
/// (`mavi::codex::codex_policy_for_mode`). Nothing for a custom ACP agent,
/// which is told no mode, or for a mode nobody knows.
fn reach(backend: DelegateBackend, mode: &str) -> Option<Reach> {
    use Commands as C;
    use Otherwise as O;
    let everything = Reach::new(true, true, C::Any, O::Runs);
    Some(match (backend, mode) {
        (DelegateBackend::Acp, _) => return None,
        (_, "inspect") => Reach::READS,
        (_, "bypass") => everything,
        (DelegateBackend::Claude | DelegateBackend::Manvi, "preapproved") => {
            Reach::new(false, true, C::None, O::Refuses)
        }
        (DelegateBackend::Claude | DelegateBackend::Manvi, "ask") => {
            Reach::new(false, true, C::None, O::AsksPerson)
        }
        (DelegateBackend::Claude | DelegateBackend::Manvi, "edit") => {
            Reach::new(true, true, C::InFolder, O::AsksPerson)
        }
        (DelegateBackend::Claude | DelegateBackend::Manvi, "auto_review") => {
            Reach::new(true, true, C::Classified, O::ClassifierDecides)
        }
        // Its sandbox is read-only: what runs unasked changes nothing.
        (DelegateBackend::Codex, "ask") => Reach::new(false, true, C::None, O::AsksPerson),
        (DelegateBackend::Codex, "edit" | "preapproved") => {
            Reach::new(true, true, C::Sandboxed, O::AsksPerson)
        }
        // The reviewer is whatever Codex is configured with, a classifier too.
        (DelegateBackend::Codex, "auto_review") => {
            Reach::new(true, true, C::Sandboxed, O::ClassifierDecides)
        }
        _ => return None,
    })
}

/// Whether `mode` lets one agent do more than `limit` lets that same agent. A
/// mode nobody knows is taken for more. A custom ACP agent does what it does in
/// any mode, so its modes are compared as Claude Code's are: that is what the
/// person means by changing them.
pub fn allows_more(backend: DelegateBackend, mode: &str, limit: &str) -> bool {
    let of = |mode| match backend {
        DelegateBackend::Acp => reach(DelegateBackend::Claude, mode),
        _ => reach(backend, mode),
    };
    match (of(mode), of(limit)) {
        (Some(mode), Some(limit)) => !mode.within(limit),
        _ => true,
    }
}

/// An agent in a mode, as far as what it may do goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Agent<'a> {
    pub backend: DelegateBackend,
    /// Which custom ACP agent it is.
    pub launcher_id: Option<&'a str>,
    pub mode: &'a str,
}

/// Whether the two run the same agent: the same program, and for a custom ACP
/// agent the same launcher.
pub fn same_agent(a: Agent, b: Agent) -> bool {
    a.backend == b.backend
        && (a.backend != DelegateBackend::Acp
            || (a.launcher_id.is_some() && a.launcher_id == b.launcher_id))
}

/// Whether Waylode can say at all what `child` is held to. A delegated thread
/// never runs in bypass, and nothing holds a custom ACP agent to a mode that
/// must not edit unasked.
fn holdable(child: Agent) -> bool {
    MODES.contains(&child.mode)
        && child.mode != "bypass"
        && !(child.backend == DelegateBackend::Acp && matches!(child.mode, "inspect" | "ask"))
}

/// Whether the agent in `parent` may on its own have `child` work for it: the
/// same agent, in a mode that lets it do nothing more. Two different agents'
/// modes are not compared: what each allows depends on its own settings. A
/// parent in bypass may do anything, so its child may run any agent.
pub fn permits(parent: Agent, child: Agent) -> bool {
    if !MODES.contains(&parent.mode) || !holdable(child) {
        return false;
    }
    if parent.mode == "bypass" {
        return true;
    }
    // Claude Code's plan mode changes nothing by itself, but asks the person
    // before a command where `preapproved` refuses, and runs what their
    // settings allow: as much as `ask`.
    let does = match (child.backend, child.mode) {
        (DelegateBackend::Claude, "inspect") if parent.mode != "inspect" => "ask",
        (_, mode) => mode,
    };
    same_agent(parent, child) && !allows_more(child.backend, does, parent.mode)
}

/// Whether the person may start `child` under `parent` from the delegation
/// form. Another agent is theirs to choose, since the form shows which agent and
/// mode. The parent's own gets no more than the parent.
pub fn person_permits(parent: Agent, child: Agent) -> bool {
    MODES.contains(&parent.mode)
        && holdable(child)
        && (!same_agent(parent, child) || permits(parent, child))
}

fn known_child_mode(mode: &str) -> Result<(), String> {
    if mode == "bypass" {
        return Err("A delegated thread never runs in bypass.".into());
    }
    if !MODES.contains(&mode) {
        let known: Vec<&str> = MODES.into_iter().filter(|m| *m != "bypass").collect();
        return Err(format!(
            "Unknown permission mode; use one of {}.",
            known.join(", ")
        ));
    }
    Ok(())
}

/// A child to be given a mode.
#[derive(Debug, Clone, Copy)]
pub struct Wanted<'a> {
    pub backend: DelegateBackend,
    /// Which custom ACP agent it is.
    pub launcher_id: Option<&'a str>,
    /// The mode asked for; none takes the parent's.
    pub asked: Option<&'a str>,
    /// The mode it ran in last, if it goes on.
    pub had: Option<&'a str>,
    /// It reviews, so it is in `inspect` and takes no other mode.
    pub review: bool,
    /// The person asked, on the delegation form ([`person_permits`]), not the
    /// parent's agent ([`permits`]).
    pub by_person: bool,
}

/// The mode a child runs in, from what its parent is now. One that goes on gets
/// no more than it had, since the person may have lowered it.
///
/// Without a request it is the parent's own (a parent in bypass gives
/// `auto_review`), or, where this agent would do more in it than the parent may,
/// the most it may have. A request for more than the parent's is refused, not
/// lowered: the caller would otherwise believe it got what it asked for.
pub fn child_mode(parent: Agent, wanted: Wanted) -> Result<String, String> {
    let Wanted {
        backend,
        launcher_id,
        had,
        review,
        by_person,
        ..
    } = wanted;
    if !MODES.contains(&parent.mode) {
        return Err("The parent thread's permission mode is not one Waylode knows.".into());
    }
    let asked = wanted.asked.map(str::trim).filter(|mode| !mode.is_empty());
    if let Some(asked) = asked {
        known_child_mode(asked)?;
    }
    let inherited = match parent.mode {
        "bypass" => "auto_review",
        own => own,
    };
    let over = |mode: &str| had.is_some_and(|had| allows_more(backend, mode, had));
    let may = |mode: &str| {
        let child = Agent {
            backend,
            launcher_id,
            mode,
        };
        if by_person {
            person_permits(parent, child)
        } else {
            permits(parent, child)
        }
    };
    let fitting = || {
        [Some(inherited), had, Some("edit"), Some("ask")]
            .into_iter()
            .chain([Some("preapproved"), Some("inspect")])
            .flatten()
            .find(|mode| !over(mode) && may(mode))
    };
    let asked = asked.map(|asked| match had {
        Some(had) if over(asked) => had,
        _ => asked,
    });
    let chosen = match asked {
        Some(mode) => Some(mode).filter(|mode| may(mode)),
        None => fitting(),
    };
    if let Some(mode) = chosen {
        return Ok(mode.to_owned());
    }
    let mode = asked.unwrap_or(inherited);
    let child = Agent {
        backend,
        launcher_id,
        mode,
    };
    let other = !same_agent(parent, child) && parent.mode != "bypass";
    let why = if backend == DelegateBackend::Acp && matches!(mode, "inspect" | "ask") {
        format!(
            "Waylode cannot hold a custom ACP agent to {mode} mode: the agent decides for itself when to ask."
        )
    } else if other && !by_person {
        "A thread may start only its own agent by itself; another agent is the person's to choose."
            .to_owned()
    } else {
        format!(
            "A delegated thread cannot do more than its parent: this thread runs in {}, and {mode} allows more on this agent.",
            parent.mode
        )
    };
    let advice = if !other && !review && fitting().is_some() {
        format!(
            " For this agent, {} mode is within it.",
            fitting().unwrap_or_default()
        )
    } else if by_person {
        String::new()
    } else {
        advice_for_agent(parent, review)
    };
    Err(format!("{why}{advice}"))
}

/// What a parent's agent that was refused can do instead.
fn advice_for_agent(parent: Agent, review: bool) -> String {
    let own_works = !(review && parent.backend == DelegateBackend::Acp)
        && MODES.into_iter().any(|mode| {
            (!review || mode == "inspect") && permits(parent, Agent { mode, ..parent })
        });
    let own = match parent.backend {
        DelegateBackend::Claude => "Delegate to Claude Code",
        DelegateBackend::Codex => "Delegate to Codex",
        DelegateBackend::Acp => "Delegate to the custom agent this thread runs on",
        DelegateBackend::Manvi => "Delegate to Manvi",
    };
    if own_works {
        format!(" {own}, or ask the person to start another agent from the delegation form.")
    } else {
        " Ask the person to start another agent from the delegation form.".to_owned()
    }
}

/// Repository-relative paths in one spelling: no leading `./`, no trailing
/// slash, no repeats. An absolute path or one that climbs out is refused.
pub fn repo_files(files: &[String]) -> Result<Vec<String>, String> {
    if files.len() > MAX_FILES {
        return Err(format!("Name at most {MAX_FILES} files."));
    }
    let mut out: Vec<String> = Vec::with_capacity(files.len());
    for file in files {
        let shown: String = file.chars().take(80).collect();
        let text = file.trim();
        if text.is_empty() || text.len() > MAX_FILE_BYTES || text.chars().any(char::is_control) {
            return Err(format!("{shown:?} is not a file path."));
        }
        if text.contains('\\') {
            return Err(format!("Write {shown:?} with forward slashes."));
        }
        // `C:` is absolute on Windows and nothing on unix; refused on both, so
        // one request means the same everywhere.
        let drive =
            text.as_bytes().get(1) == Some(&b':') && text.as_bytes()[0].is_ascii_alphabetic();
        let parts: Vec<&str> = text
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .collect();
        if text.starts_with('/') || text.starts_with('~') || drive || parts.contains(&"..") {
            return Err(format!(
                "{shown:?} must be a path inside the repository, relative to its root."
            ));
        }
        if parts.is_empty() {
            return Err(format!(
                "{shown:?} names the whole repository; name files or folders in it."
            ));
        }
        let clean = parts.join("/");
        if !out.contains(&clean) {
            out.push(clean);
        }
    }
    Ok(out)
}

/// A title for a task that was given none: its first line, cut to length.
pub fn title_from_task(task: &str) -> String {
    let line = task
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let line: String = line
        .trim_start_matches(['#', '-', '*', ' '])
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    if line.trim().is_empty() {
        return "Delegated work".into();
    }
    if line.chars().count() <= 80 {
        return line.trim().to_owned();
    }
    let cut: String = line.chars().take(77).collect();
    format!("{}...", cut.trim_end())
}

/// `text` in at most `max` bytes, and whether anything was left out. What is
/// left out is the middle: a reply opens with what was done and closes with its
/// summary or verdict, so both ends are worth more. Never splits a character.
///
/// Redact first. A secret cut in half is no longer recognised as one.
pub fn bounded(text: &str, max: usize) -> (String, bool) {
    if text.len() <= max {
        return (text.to_owned(), false);
    }
    const MARK: &str = "\n[... part of this text was left out ...]\n";
    let Some(room) = max.checked_sub(MARK.len()) else {
        return (text[..floor_boundary(text, max)].to_owned(), true);
    };
    let head = floor_boundary(text, room / 2);
    let mut tail = text.len() - (room - room / 2);
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    (format!("{}{MARK}{}", &text[..head], &text[tail..]), true)
}

fn floor_boundary(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn present(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn id(what: &str, value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty()
        || value.len() > MAX_ID_BYTES
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!("{what} is missing or not an id."));
    }
    Ok(value.to_owned())
}

/// What the delegation form offers for one agent.
#[derive(Debug, Clone, Serialize)]
pub struct DelegateOption {
    pub backend: DelegateBackend,
    pub launcher_id: Option<String>,
    /// The modes the person may give it; none for a review, which has one.
    pub modes: Vec<String>,
    /// The mode it gets when none is chosen.
    pub inherited: Option<String>,
    /// Why it cannot be delegated to from this thread.
    pub reason: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const OWNER: &str = "ext-mavi-0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b";

    fn ask() -> DelegateAsk {
        serde_json::from_value(json!({ "task": "Fix the parser", "backend": "codex" })).unwrap()
    }

    fn request() -> DelegateRequest {
        ask().for_parent("0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b".into())
    }

    use DelegateBackend::{Acp, Claude, Codex};

    fn agent(backend: DelegateBackend, mode: &str) -> Agent<'_> {
        let launcher_id = (backend == Acp).then_some("mine");
        Agent {
            backend,
            launcher_id,
            mode,
        }
    }

    const EVERY: &str = "inspect ask edit auto_review preapproved";
    const EDITING: &str = "edit auto_review preapproved";

    /// Parent; then the modes its agent may give a child of each kind by itself:
    /// Claude Code, Codex, the custom ACP agent "mine", another custom ACP one.
    /// A custom ACP parent is "mine".
    #[rustfmt::skip]
    const TABLE: [(DelegateBackend, &str, [&str; 4]); 18] = [
        (Claude, "inspect",     ["inspect", "", "", ""]),
        (Claude, "ask",         ["inspect ask preapproved", "", "", ""]),
        (Claude, "edit",        ["inspect ask edit preapproved", "", "", ""]),
        (Claude, "auto_review", [EVERY, "", "", ""]),
        (Claude, "preapproved", ["preapproved", "", "", ""]),
        (Claude, "bypass",      [EVERY, EVERY, EDITING, EDITING]),
        (Codex,  "inspect",     ["", "inspect", "", ""]),
        (Codex,  "ask",         ["", "inspect ask", "", ""]),
        (Codex,  "edit",        ["", "inspect ask edit preapproved", "", ""]),
        (Codex,  "auto_review", ["", EVERY, "", ""]),
        (Codex,  "preapproved", ["", "inspect ask edit preapproved", "", ""]),
        (Codex,  "bypass",      [EVERY, EVERY, EDITING, EDITING]),
        (Acp,    "inspect",     ["", "", "", ""]),
        (Acp,    "ask",         ["", "", "preapproved", ""]),
        (Acp,    "edit",        ["", "", "edit preapproved", ""]),
        (Acp,    "auto_review", ["", "", EDITING, ""]),
        (Acp,    "preapproved", ["", "", "preapproved", ""]),
        (Acp,    "bypass",      [EVERY, EVERY, EDITING, EDITING]),
    ];

    const CHILDREN: [(DelegateBackend, Option<&str>); 4] = [
        (Claude, None),
        (Codex, None),
        (Acp, Some("mine")),
        (Acp, Some("other")),
    ];

    #[test]
    fn what_each_parents_agent_may_start_by_itself() {
        let mut cells = 0;
        for (backend, mode, row) in TABLE {
            for ((child, launcher_id), allowed) in CHILDREN.into_iter().zip(row) {
                for asked in MODES {
                    let got = permits(
                        agent(backend, mode),
                        Agent {
                            backend: child,
                            launcher_id,
                            mode: asked,
                        },
                    );
                    let want = allowed.split(' ').any(|m| m == asked);
                    assert_eq!(
                        got, want,
                        "{backend:?} {mode} -> {child:?} {launcher_id:?} {asked}"
                    );
                    cells += 1;
                }
            }
        }
        assert_eq!(cells, 18 * 4 * 6);
    }

    /// The person chooses another agent freely, short of bypass; the parent's own
    /// agent stays within the parent for them too.
    #[test]
    fn what_the_person_may_start() {
        for (backend, mode, row) in TABLE {
            let parent = agent(backend, mode);
            for ((child, launcher_id), allowed) in CHILDREN.into_iter().zip(row) {
                for asked in MODES {
                    let child = Agent {
                        backend: child,
                        launcher_id,
                        mode: asked,
                    };
                    let want = if same_agent(parent, child) {
                        allowed.split(' ').any(|m| m == asked)
                    } else if child.backend == Acp {
                        EDITING.split(' ').any(|m| m == asked)
                    } else {
                        asked != "bypass"
                    };
                    assert_eq!(
                        person_permits(parent, child),
                        want,
                        "{backend:?} {mode} -> {child:?}"
                    );
                }
            }
        }
    }

    fn wanted(backend: DelegateBackend) -> Wanted<'static> {
        Wanted {
            backend,
            launcher_id: (backend == Acp).then_some("mine"),
            asked: None,
            had: None,
            review: false,
            by_person: false,
        }
    }

    #[test]
    fn the_same_agent_takes_its_parents_mode() {
        for backend in [Claude, Codex, Acp] {
            for mode in MODES {
                if backend == Acp && matches!(mode, "inspect" | "ask") {
                    continue;
                }
                let want = if mode == "bypass" {
                    "auto_review"
                } else {
                    mode
                };
                let got = child_mode(agent(backend, mode), wanted(backend));
                assert_eq!(got.as_deref(), Ok(want), "{backend:?} {mode}");
            }
        }
    }

    #[test]
    fn one_that_goes_on_gets_no_more_than_it_had() {
        let parent = agent(Claude, "edit");
        let go_on = |asked, had| {
            child_mode(
                parent,
                Wanted {
                    asked,
                    had: Some(had),
                    ..wanted(Claude)
                },
            )
        };
        assert_eq!(go_on(None, "ask").as_deref(), Ok("ask"));
        assert_eq!(go_on(Some("edit"), "inspect").as_deref(), Ok("inspect"));
        assert_eq!(go_on(None, "auto_review").as_deref(), Ok("edit"));
    }

    #[test]
    fn a_refusal_names_what_would_work() {
        let refused = |parent: DelegateBackend, mode: &str, child: Wanted| {
            child_mode(agent(parent, mode), child).unwrap_err()
        };
        let edit = refused(
            Claude,
            "preapproved",
            Wanted {
                asked: Some("edit"),
                ..wanted(Claude)
            },
        );
        assert!(edit.contains("For this agent, preapproved mode"), "{edit}");

        let another = refused(Claude, "edit", wanted(Codex));
        assert!(another.contains("only its own agent"), "{another}");
        assert!(another.contains("Delegate to Claude Code"), "{another}");
        assert!(another.contains("delegation form"), "{another}");

        // Its own agent cannot review either, so only the person is named, and no
        // mode, which a review does not take.
        let review = refused(
            Claude,
            "preapproved",
            Wanted {
                asked: Some("inspect"),
                review: true,
                ..wanted(Claude)
            },
        );
        assert!(!review.contains("Delegate to"), "{review}");
        assert!(!review.contains("For this agent"), "{review}");
        assert!(review.contains("delegation form"), "{review}");

        for said in [edit, another, review, refused(Acp, "inspect", wanted(Acp))] {
            assert!(!said.contains("Contained"), "{said}");
        }
        let parent = agent(Claude, "ask");
        let yolo = Wanted {
            asked: Some("yolo"),
            ..wanted(Claude)
        };
        assert!(child_mode(parent, yolo).is_err());
        assert!(
            child_mode(agent(Claude, "yolo"), wanted(Claude)).is_err(),
            "an unknown parent mode"
        );
    }

    #[test]
    fn a_lower_mode_is_judged_for_the_agent_that_has_it() {
        assert!(allows_more(Claude, "auto_review", "preapproved"));
        assert!(allows_more(Claude, "ask", "preapproved"));
        assert!(!allows_more(Claude, "preapproved", "ask"));
        assert!(allows_more(Codex, "preapproved", "ask"));
        assert!(!allows_more(Codex, "preapproved", "edit"));
        assert!(allows_more(Codex, "auto_review", "edit"));
        assert!(!allows_more(Codex, "edit", "auto_review"));
        assert!(allows_more(Acp, "edit", "ask"));
        assert!(allows_more(Claude, "odd", "bypass") && allows_more(Claude, "inspect", "odd"));
    }

    #[test]
    fn a_request_is_trimmed_titled_and_bounded() {
        let mut asked = request();
        asked.task = "  # Fix the parser\nIt drops the last line.  ".into();
        asked.model = Some("  ".into());
        asked.files = Some(vec![
            "./src//a.rs".into(),
            "src/a.rs".into(),
            "docs/".into(),
        ]);
        let ok = asked.checked().unwrap();
        assert_eq!(ok.title.as_deref(), Some("Fix the parser"));
        assert_eq!(ok.model, None);
        assert_eq!(ok.files.unwrap(), ["src/a.rs", "docs"]);

        let refused = |change: &dyn Fn(&mut DelegateRequest)| {
            let mut bad = request();
            change(&mut bad);
            assert!(bad.clone().checked().is_err(), "{bad:?}");
        };
        refused(&|r| r.task = " \n ".into());
        refused(&|r| r.task = "a".repeat(MAX_TASK_BYTES + 1));
        refused(&|r| r.title = Some("t".repeat(MAX_TITLE_CHARS + 1)));
        refused(&|r| r.title = Some("two\nlines".into()));
        refused(&|r| r.mode = Some("bypass".into()));
        refused(&|r| r.model = Some("--settings".into()));
        refused(&|r| r.launcher_id = Some("mine".into()));
        refused(&|r| r.backend = DelegateBackend::Acp);
        refused(&|r| r.parent_key = "".into());
        refused(&|r| r.review_of = Some("two ids".into()));
        // At the limit it is still accepted; characters count, not bytes.
        let mut edge = request();
        edge.task = "a".repeat(MAX_TASK_BYTES);
        edge.title = Some("é".repeat(MAX_TITLE_CHARS));
        assert!(edge.checked().is_ok());
    }

    #[test]
    fn files_stay_inside_the_repository() {
        for bad in [
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a\\..\\x",
            "C:/x",
            "~/x",
            ".",
            " ",
            "a\nb",
        ] {
            assert!(repo_files(&[bad.to_owned()]).is_err(), "{bad:?}");
        }
        assert_eq!(repo_files(&["a..b/c".into()]).unwrap(), ["a..b/c"]);
        assert!(repo_files(&vec!["a".to_owned(); MAX_FILES + 1]).is_err());
    }

    #[test]
    fn calls_round_trip_and_an_agent_cannot_name_another_parent() {
        let call: ThreadCall = serde_json::from_value(json!({
            "op": "delegate",
            "caller": OWNER,
            "request": { "task": "x", "backend": "claude" },
        }))
        .unwrap();
        assert_eq!(call.validate(), Ok(()));
        assert_eq!(
            call.caller_thread().unwrap(),
            "0f8e2b9a-1c3d-4e5f-8a6b-7c8d9e0f1a2b"
        );
        let sent = serde_json::to_value(&call).unwrap();
        assert_eq!(sent["op"], "delegate");
        assert_eq!(serde_json::from_value::<ThreadCall>(sent).unwrap(), call);

        let smuggled = serde_json::from_value::<ThreadCall>(json!({
            "op": "delegate",
            "caller": OWNER,
            "request": { "task": "x", "backend": "claude", "parent_key": "someone-else" },
        }));
        assert!(smuggled.is_err());
        assert!(
            serde_json::from_value::<ThreadCall>(json!({ "op": "answer", "caller": OWNER }))
                .is_err()
        );

        let wait: ThreadCall = serde_json::from_value(
            json!({ "op": "wait", "caller": OWNER, "delegation_ids": ["d1"] }),
        )
        .unwrap();
        assert!(matches!(
            wait,
            ThreadCall::Wait {
                mode: WaitMode::Any,
                timeout_ms: MAX_WAIT_MS,
                ..
            }
        ));
        assert_eq!(wait.validate(), Ok(()));
    }

    #[test]
    fn calls_are_refused_past_their_limits_and_from_other_callers() {
        let wait = |ids: Vec<String>, timeout_ms| ThreadCall::Wait {
            caller: OWNER.into(),
            delegation_ids: ids,
            mode: WaitMode::All,
            timeout_ms,
        };
        assert!(wait(vec!["d".into()], MAX_WAIT_MS).validate().is_ok());
        assert!(wait(vec!["d".into()], MAX_WAIT_MS + 1).validate().is_err());
        assert!(wait(vec![], 1).validate().is_err());
        assert!(wait(vec!["d".into(); MAX_UNFINISHED + 1], 1)
            .validate()
            .is_err());
        let message = |text: String| ThreadCall::Message {
            caller: OWNER.into(),
            delegation_id: "d".into(),
            message: text,
            interrupt: false,
        };
        assert!(message("a".repeat(MAX_MESSAGE_BYTES)).validate().is_ok());
        assert!(message("a".repeat(MAX_MESSAGE_BYTES + 1))
            .validate()
            .is_err());
        assert!(message("  ".into()).validate().is_err());
        for caller in ["mcp-123", "", "ext-mavi-nope"] {
            let call = ThreadCall::Stop {
                caller: caller.into(),
                delegation_id: "d".into(),
            };
            assert_eq!(call.validate(), Err(NOT_A_MAVI_THREAD.to_owned()));
        }
    }

    #[test]
    fn a_delegation_writes_every_field_with_null_for_what_is_missing() {
        let value = serde_json::to_value(Delegation {
            id: "d".into(),
            parent_key: "p".into(),
            child_key: "c".into(),
            session_id: None,
            title: "t".into(),
            role: DelegationRole::General,
            backend: DelegateBackend::Acp,
            launcher_id: None,
            model: None,
            mode: "ask".into(),
            status: DelegationStatus::NeedsYou,
            task: "x".into(),
            repo_root: "/r".into(),
            worktree: None,
            branch: None,
            base_oid: None,
            conversation_id: None,
            result: None,
            result_truncated: false,
            error: None,
            delivery: DelegationDelivery::None,
            created_at_ms: 1,
            started_at_ms: None,
            finished_at_ms: None,
            turns: 0,
            review_of: None,
            review: None,
            scope: Some(DelegationScope::default()),
            outcome: Some(DelegationOutcome::default()),
            record: Some(DelegationRecord {
                state: DelegationRecordState::NotRecorded,
                task_id: None,
                run_id: None,
                reason: None,
            }),
        })
        .unwrap();
        assert_eq!(value["status"], "needs_you");
        assert_eq!(value["delivery"], "none");
        assert_eq!(value["backend"], "acp");
        assert_eq!(value["record"]["state"], "not_recorded");
        for (at, field) in [
            ("", "session_id"),
            ("", "result"),
            ("", "review"),
            ("/scope", "reason"),
            ("/outcome", "head_oid"),
            ("/record", "run_id"),
        ] {
            let object = value.pointer(at).unwrap().as_object().unwrap();
            assert_eq!(object.get(field), Some(&Value::Null), "{at}/{field}");
        }
    }

    #[test]
    fn a_long_text_keeps_both_ends_and_whole_characters() {
        assert_eq!(bounded("short", 100), ("short".to_owned(), false));
        let long = format!("start {} VERDICT: PASS abc", "é".repeat(MAX_RESULT_BYTES));
        for max in [10, 41, 42, 43, 99, 100, 101, MAX_RESULT_BYTES] {
            let (cut, truncated) = bounded(&long, max);
            assert!(truncated);
            assert!(cut.len() <= max, "{} > {max}", cut.len());
        }
        let (cut, _) = bounded(&long, MAX_RESULT_BYTES);
        assert!(cut.starts_with("start "));
        assert!(cut.ends_with("VERDICT: PASS abc"));
    }
}
