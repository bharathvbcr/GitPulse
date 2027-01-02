// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the dashboard's cards read besides Git: tasks and agents.

use super::LiveSession;
use serde::{Deserialize, Serialize};

/// One page of a list in the task store. `total` counts all of it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TaskPage<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub has_more: bool,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

impl<T> TaskPage<T> {
    pub fn whole(items: Vec<T>) -> Self {
        Self {
            total: items.len(),
            items,
            has_more: false,
            next_cursor: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RegisteredRepository {
    pub id: String,
    /// `local:` and the common Git directory.
    pub identity_key: String,
    pub name: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Backlog,
    Ready,
    InProgress,
    Review,
    Done,
}

impl TaskStatus {
    pub fn label(self) -> &'static str {
        match self {
            TaskStatus::Backlog => "Backlog",
            TaskStatus::Ready => "Ready",
            TaskStatus::InProgress => "In progress",
            TaskStatus::Review => "Review",
            TaskStatus::Done => "Done",
        }
    }
}

/// The parts of a task the dashboard shows.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TaskCard {
    pub id: String,
    pub title: String,
    pub status: TaskStatus,
    pub priority: i64,
    pub owner: Option<String>,
    pub due_at: Option<i64>,
    pub position: i64,
    pub archived: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GitIdentity {
    pub name: Option<String>,
    pub email: Option<String>,
}

/// Running sessions found in the agents' own registries.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveSessionFacet {
    /// Every kind was read in full. Otherwise `sessions` is a lower bound.
    pub ok: bool,
    pub sessions: u32,
    pub kinds: Vec<LiveKindStatus>,
    pub worktrees: Vec<LiveWorktree>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveKindStatus {
    pub kind: String,
    pub ok: bool,
    pub error: String,
    pub sessions: u32,
    pub unverified: u32,
    pub truncated: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LiveWorktree {
    pub path: String,
    pub sessions: Vec<LiveSession>,
}

/// The agents of one repository. A plane that was not read says why in
/// `unread`: an empty list alone means that no agent is here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentsNow {
    /// Agents of this app's terminals, nested ones flattened.
    pub rows: Vec<AgentRow>,
    /// Conversations that are open now.
    pub threads: Vec<ThreadRow>,
    pub live: Option<LiveSessionFacet>,
    pub unread: Option<String>,
    /// A new read is running.
    pub scanning: bool,
    /// When `live` was read, in seconds.
    pub read_at: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentRow {
    pub id: String,
    pub kind: String,
    pub launcher: Option<String>,
    /// The terminal's title, or the name of the session.
    pub title: String,
    pub checkout: String,
    pub origin: AgentOrigin,
    pub presence: AgentPresence,
    /// The reasons as the agent plane names them.
    pub attention: Vec<String>,
    pub attention_label: String,
    /// When it asked or last wrote, in seconds.
    pub at: Option<i64>,
    pub fully_idle: bool,
    /// The running terminal to bring forward.
    pub terminal: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentOrigin {
    #[default]
    Terminal,
    Checkout,
    Task,
    /// A process below another session, which already has its row.
    Session,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentPresence {
    Live,
    Exited,
    #[default]
    OnDisk,
    Missing,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThreadRow {
    pub key: String,
    pub conversation_id: String,
    pub title: String,
    pub presence: String,
    pub status: String,
    pub needs_action: bool,
    pub attention: String,
    pub last_activity_at: Option<i64>,
}
