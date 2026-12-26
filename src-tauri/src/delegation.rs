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

/// Mavi's permission modes, from the least authority to the most. A child never
/// runs further along this list than its parent does now.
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
            (DelegateBackend::Claude | DelegateBackend::Codex, Some(_)) => {
                return Err("launcher_id is only for a custom ACP agent.".into())
            }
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

fn mode_rank(mode: &str) -> Option<usize> {
    MODES.iter().position(|known| *known == mode)
}

/// Whether `mode` lets an agent do more than `limit` does. A mode nobody knows
/// is taken for more.
pub fn allows_more(mode: &str, limit: &str) -> bool {
    match (mode_rank(mode), mode_rank(limit)) {
        (Some(mode), Some(limit)) => mode > limit,
        _ => true,
    }
}

/// The mode of the two that allows less.
pub fn narrower<'a>(a: &'a str, b: &'a str) -> &'a str {
    if mode_rank(a) <= mode_rank(b) {
        a
    } else {
        b
    }
}

fn known_child_mode(mode: &str) -> Result<usize, String> {
    if mode == "bypass" {
        return Err("A delegated thread never runs in bypass.".into());
    }
    mode_rank(mode).ok_or_else(|| {
        let known: Vec<&str> = MODES.into_iter().filter(|m| *m != "bypass").collect();
        format!("Unknown permission mode; use one of {}.", known.join(", "))
    })
}

/// The mode a child runs in, from the parent's mode now. Without a request it is
/// the parent's own, except that a parent in bypass gives `auto_review`. A mode
/// broader than the parent's is refused, not lowered: the caller would otherwise
/// believe it got what it asked for.
pub fn child_mode(parent: &str, requested: Option<&str>) -> Result<String, String> {
    let limit = mode_rank(parent).ok_or_else(|| {
        "The parent thread's permission mode is not one Waylode knows.".to_owned()
    })?;
    match requested.map(str::trim).filter(|mode| !mode.is_empty()) {
        None if parent == "bypass" => Ok("auto_review".to_owned()),
        None => Ok(parent.to_owned()),
        Some(mode) => {
            if known_child_mode(mode)? > limit {
                return Err(format!(
                    "A delegated thread cannot do more than its parent: this thread runs in {parent}, and {mode} allows more."
                ));
            }
            Ok(mode.to_owned())
        }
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

    #[test]
    fn a_child_never_gets_a_mode_beyond_its_parents() {
        for (parent_rank, parent) in MODES.iter().enumerate() {
            for (rank, mode) in MODES.iter().enumerate() {
                let got = child_mode(parent, Some(mode));
                if *mode == "bypass" || rank > parent_rank {
                    assert!(got.is_err(), "{parent} -> {mode}: {got:?}");
                } else {
                    assert_eq!(got.as_deref(), Ok(*mode), "{parent}");
                }
            }
            let inherited = child_mode(parent, None).unwrap();
            assert_eq!(
                inherited,
                if *parent == "bypass" {
                    "auto_review"
                } else {
                    parent
                }
            );
            assert_eq!(child_mode(parent, Some("  ")).unwrap(), inherited);
        }
        assert!(child_mode("ask", Some("yolo")).is_err());
        assert!(child_mode("yolo", None).is_err(), "an unknown parent mode");
    }

    #[test]
    fn the_narrower_mode_allows_less_and_an_unknown_one_counts_as_more() {
        assert_eq!(narrower("edit", "ask"), "ask");
        assert_eq!(narrower("inspect", "ask"), "inspect");
        assert!(allows_more("edit", "ask"));
        assert!(!allows_more("ask", "ask") && !allows_more("inspect", "ask"));
        assert!(allows_more("odd", "bypass") && allows_more("inspect", "odd"));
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
