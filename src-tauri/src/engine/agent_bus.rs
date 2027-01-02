// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Lock-free/atomic multi-agent worktree coordination bus and 3-layer collision radar.
//!
//! Coordinates parallel coding agents working across sibling Git worktrees without
//! writing anything into working trees or Git refs. State lives exclusively under
//! `<git-common-dir>/gitpulse/lanes/`:
//! - `claims.json`: bounded registry of active agent lanes, sparse cones, and
//!   pre-edit file/symbol intent claims (`MAX_ACTIVE_LANES = 128`).
//! - `messages.json`: bounded monotonic ring of agent-to-agent handoff, contract-change,
//!   and blocker messages (`MAX_BUS_MESSAGES = 256`, `MAX_MESSAGE_BODY_BYTES = 16 KiB`).
//! - `split_groups.json`: which terminal panes share a split group ([`split_groups`]).
//!
//! [`scan_parallel_agent_radar`] combines three orthogonal conflict detectors:
//! 1. **Intent Claim Overlaps**: pre-edit file/directory and symbol claim collisions.
//! 2. **Semantic `RoaringBitmap` + 1-Hop CSR Neighborhood Collisions**: detects both
//!    direct symbol-node collisions and cross-file caller/callee hazards (e.g. Agent A
//!    mutates `src/callee.rs` while Agent B edits its caller in `src/caller.rs`) over
//!    the zero-copy `CsrGraphReader`.
//! 3. **Quarantined ODB 3-Way `git merge-tree` Conflicts**: detects committed textual
//!    merge conflicts across worktree `HEAD`s in an isolated scratch object store.

use crate::codeintel::worktree_overlay::{
    compute_ref_dirty_nodes, compute_worktree_dirty_nodes_with, map_candidate_scope_to_csr_nodes,
    open_worktree_or_anchor_csr, AnchorIndex, DirtyNodeScan,
};
use crate::engine::git_cli::{resolve_git_common_dir, validate_repo, validate_repo_git_safe};
use crate::engine::object_quarantine::{MergeCandidate, UNRELATED_HISTORIES};
use crate::engine::worktree::{
    admit_worktree_pair_git_safe, head_branch_from_metadata, list_worktrees_lite, StatusRead,
    WorktreeInfo,
};
use crate::engine::worktree_move::Relocated;
use crate::insights::change_brief::ChangeBrief;
use crate::ipc_error::CommandError;
use devmap_query::RoaringBitmap;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, TryLockError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod asks;
mod extras;
pub mod identity;
pub mod remote;
pub(crate) mod restack_hold;
pub(crate) mod run_siblings;
pub mod split_groups;

pub use asks::{
    answer_open_ask, post_persons_reply, withdraw_open_ask, AskAnswer, AskWithdrawal, PersonsReply,
    ReplyEnds,
};
use identity::{
    acts_for, answers_to_callsign, answers_to_id, callsign_from, derived_callsign, fill_callsigns,
    first_free, fitted_peer_id, identity_token, is_sender, is_session_form, job_id_from,
    name_clash, names_on_rows, reserved_selector, role_sender_note, HeldAs, NameUse,
    MAX_FORMER_IDS, MAX_ROLE_LEN,
};
pub use identity::{
    is_group_selector, job_id_for_task, live_peers_except, resolve_peer_class, selector_class_of,
    MessageLabels, SelectorClass,
};

pub const MAX_ACTIVE_LANES: usize = 128;
pub const MAX_PEER_RECORDS: usize = 256;
pub const MAX_CLAIMED_ITEMS: usize = 128;
pub const MAX_BUS_MESSAGES: usize = 256;
pub const MAX_PINNED_OPEN_ASKS: usize = 64;
pub const MAX_PINNED_OPEN_HANDOFFS: usize = 64;
pub const MAX_HANDOFFS: usize = 128;
pub const MAX_DELIVERY_RECEIPTS: usize = 512;
pub const HANDOFF_DEFAULT_TTL_MS: u64 = 24 * 60 * 60 * 1000;
pub const MAX_MESSAGE_BODY_BYTES: usize = 16 * 1024;
/// Most unread direct messages kept past the row cap for one recipient, so one chatty
/// pair cannot push a quiet peer's message out.
pub const MAX_PINNED_UNREAD_PER_RECIPIENT: usize = 8;
/// Most unread direct messages kept past the row cap across all recipients.
pub const MAX_PINNED_UNREAD_DIRECT: usize = 64;
/// Most of those that may come from other hosts: their host still has them until it is told they
/// arrived, and what one sends must not crowd this clone's own messages out.
const MAX_PINNED_UNREAD_REMOTE: usize = 16;
pub const MAX_READ_BY_ENTRIES: usize = 64;
pub const DEFAULT_MAX_HOPS: u32 = 6;
pub const MAX_ODB_RADAR_PAIRS: usize = 512;
pub const MAX_RADAR_CONFLICTS_PER_LAYER: usize = 128;
pub const LANE_CLAIM_TTL_MS: u64 = 4 * 60 * 60 * 1000;
const PEER_HEARTBEAT_WRITE_MIN_MS: u64 = 30_000;
const STALE_LANE_TEMP_AGE: Duration = Duration::from_secs(60);
/// Least time between two sweeps of one lanes directory for abandoned temporary files.
const STALE_LANE_TEMP_SWEEP_EVERY: Duration = Duration::from_secs(60);
/// Its modification time is when that directory was last swept, by any process.
const TEMP_SWEEP_STAMP_FILE: &str = ".last-temp-sweep";
const RADAR_TOTAL_BUDGET: Duration = Duration::from_secs(25);
const RADAR_OVERLAY_BUDGET: Duration = Duration::from_secs(10);
const RADAR_ODB_BUDGET: Duration = Duration::from_secs(15);

const LANES_SUBDIR: &str = "gitpulse/lanes";
const CLAIMS_FILE: &str = "claims.json";
const MESSAGES_FILE: &str = "messages.json";
const HANDOFFS_FILE: &str = "handoffs.json";
const RECEIPTS_FILE: &str = "receipts.json";
/// Largest `messages.json` any write leaves behind and any read accepts.
const MESSAGES_FILE_CAP: u64 = 8 * 1024 * 1024;
/// Largest `messages.json` a write will load so an over-cap file (written by an older build
/// that counted body bytes, not stored bytes) can be compacted instead of failing forever.
const MESSAGES_WRITE_CEILING: u64 = 4 * MESSAGES_FILE_CAP;
const PEERS_FILE: &str = "peers.json";
/// Largest claims, peers or handoffs file a read accepts.
const STATE_FILE_CAP: u64 = 4 * 1024 * 1024;
const AGENT_BUS_SCHEMA_VERSION: u32 = 1;

fn default_bus_schema_version() -> u32 {
    AGENT_BUS_SCHEMA_VERSION
}

fn check_bus_schema_version(
    value: &serde_json::Value,
    path: &Path,
    shape_hint: &str,
) -> Result<(), CommandError> {
    if let Some(raw_version) = value.get("version") {
        let Some(version) = raw_version.as_u64() else {
            return Err(CommandError::from(format!(
                "coordination state {} has invalid schema version field{shape_hint}",
                path.display()
            )));
        };
        if version > u64::from(AGENT_BUS_SCHEMA_VERSION) {
            return Err(CommandError::from(format!(
                "coordination state {} uses schema version {version}, which is newer than this build supports ({AGENT_BUS_SCHEMA_VERSION}). Update Waylode.{shape_hint}",
                path.display()
            )));
        }
        if version == 0 {
            return Err(CommandError::from(format!(
                "coordination state {} has unsupported schema version 0{shape_hint}",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Registration and intent-claim record for one parallel agent lane.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentLaneClaim {
    pub agent_id: String,
    pub branch: String,
    pub worktree_path: Option<String>,
    pub sparse_cone: Vec<String>,
    pub claimed_files: Vec<String>,
    pub claimed_symbols: Vec<String>,
    /// Per-file symbol claims mapping normalized repo-relative path to the
    /// symbols claimed within that specific file. Absent on legacy records,
    /// which fall back to `claimed_symbols` only for single-file claims.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub file_symbols: BTreeMap<String, Vec<String>>,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_proc_start_ns: Option<u64>,
    /// The owner's creation identity (see [`crate::workbench::process_birth::Stamp`]), recorded
    /// with `owner_pid` and `owner_proc_start_ns` from one observation. It is the kernel's name
    /// for the process, so a clock step cannot make a live owner read as a PID reuse. Absent on
    /// records written before it existed, which fall back to the start stamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_proc_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The claimed files another agent's transfer put here since the lane was last registered.
    /// The lane's branch says nothing about them, so a kickoff may take them to any branch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handed_over_files: Vec<String>,
    /// [`Self::handed_over_files`] for symbols.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handed_over_symbols: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ClaimsState {
    #[serde(default = "default_bus_schema_version")]
    version: u32,
    lanes: Vec<AgentLaneClaim>,
}

impl Default for ClaimsState {
    fn default() -> Self {
        Self {
            version: AGENT_BUS_SCHEMA_VERSION,
            lanes: Vec::new(),
        }
    }
}

/// Runtime delivery and gating capabilities advertised by a registered or discovered peer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerCapabilities {
    #[serde(default)]
    pub supports_idle_wake: bool,
    #[serde(default)]
    pub ungated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gating_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_wake_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_continuations: Option<u32>,
}

/// Persisted peer identity and session state in `<git-common-dir>/gitpulse/lanes/peers.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(remote = "Self")]
pub struct PeerRecord {
    pub peer_id: String,
    pub provider: String,
    pub surface: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub worktree_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// What the peer says it does. Several peers may share one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Unique nickname (see [`identity`]). Every record written by this build has one; a record
    /// an older build wrote has none until the next write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callsign: Option<String>,
    /// The job the peer says it is on: an opaque id, compared exactly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Ids this peer was registered under before it was renamed, newest last. Mail, handoffs and
    /// claims under one are still its own, and no other peer may take one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub former_ids: Vec<String>,
    pub turn_state: String,
    /// Why the session ended, in Claude Code's word for it (`clear`, `resume`, `logout`, ...), as
    /// its `SessionEnd` hook said. Only beside an `exited` turn state, and only the hook writes it:
    /// see [`outlives_its_session`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<String>,
    #[serde(default)]
    pub auto_wake: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_start_ns: Option<u64>,
    /// The process's creation identity, recorded with `pid` and `proc_start_ns` from one
    /// observation; see [`AgentLaneClaim::owner_proc_identity`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
    /// Short skill tokens the peer advertised (see [`PeerPresence`]); untrusted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<String>,
    /// One sanitized line of what the peer is doing, at most [`MAX_STATUS_NOTE_CHARS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_note: Option<String>,
    pub updated_at_ms: u64,
    /// What the peer's host can do (idle wake, gating). A file written before capabilities were
    /// an object (an array of skill tokens, or anything else) still loads: see the
    /// `Deserialize` impl below.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<PeerCapabilities>,
    /// Model the peer runs on, as the peer reported it (untrusted, display only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_task_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_dir: Option<String>,
}

impl Serialize for PeerRecord {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        PeerRecord::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for PeerRecord {
    /// `capabilities` is an object ([`PeerCapabilities`]). An array of strings is the older
    /// free-text form: it reads as default capabilities and the strings join `skills`. Any
    /// other shape reads as default capabilities too, so one odd record never fails the file.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut value = serde_json::Value::deserialize(deserializer)?;
        let mut legacy_skills: Vec<String> = Vec::new();
        if let Some(object) = value.as_object_mut() {
            match object.get("capabilities") {
                None | Some(serde_json::Value::Null) => {}
                Some(serde_json::Value::Object(_)) => {
                    let parsed = object
                        .get("capabilities")
                        .cloned()
                        .and_then(|v| serde_json::from_value::<PeerCapabilities>(v).ok());
                    match parsed {
                        Some(caps) => {
                            object.insert(
                                "capabilities".to_string(),
                                serde_json::to_value(caps).map_err(serde::de::Error::custom)?,
                            );
                        }
                        None => {
                            object.remove("capabilities");
                        }
                    }
                }
                Some(serde_json::Value::Array(tokens)) => {
                    legacy_skills = tokens
                        .iter()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect();
                    object.remove("capabilities");
                }
                Some(_) => {
                    object.remove("capabilities");
                }
            }
        }
        let mut record = PeerRecord::deserialize(value).map_err(serde::de::Error::custom)?;
        for token in legacy_skills {
            if !record.skills.contains(&token) {
                record.skills.push(token);
            }
        }
        Ok(record)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PeersState {
    #[serde(default = "default_bus_schema_version")]
    version: u32,
    peers: Vec<PeerRecord>,
}

impl Default for PeersState {
    fn default() -> Self {
        Self {
            version: AGENT_BUS_SCHEMA_VERSION,
            peers: Vec::new(),
        }
    }
}

/// Reconciled peer view combining `peers.json` with live OS/lock/transcript truth.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReconciledPeer {
    #[serde(flatten)]
    pub record: PeerRecord,
    /// `"live"` | `"dormant"` | `"resumable"` | `"exited"` | `"unknown"`. `dormant` is an
    /// Antigravity IDE conversation whose IDE process is up but which holds no presence lock of its
    /// own and was last active longer ago than [`IDE_ACTIVE_WINDOW_MS`]: reachable on the next
    /// human turn, never woken, and never a fan-out target.
    pub liveness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub liveness_reason: Option<String>,
    /// What the process scan saw of the peer's session, when it saw it. Beside the record, which
    /// stays as stored: without a hook only the agent itself updates that.
    #[serde(skip)]
    pub seen: Option<SeenSession>,
}

/// A session as the process scan found it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeenSession {
    /// The process (pid and start) Claude Code's own registry says the session runs in, when that
    /// is not the one the record holds: `--resume` gives a session another process.
    pub process: Option<(u32, Option<u64>)>,
    /// The Waylode terminal its process runs in.
    pub terminal_session_id: Option<String>,
    /// What Claude Code's registry says the agent is doing, when it says so: `working`, `idle`,
    /// `blocked` or `done`.
    pub turn_state: Option<&'static str>,
    /// The record says that its session ended, and its process runs on: `/clear` and `/resume` end
    /// a Claude Code session and start another in the same process.
    pub outlives_session: bool,
    /// Claude Code's registry shows the recorded process running another session, and no process
    /// running this one: nobody recorded that it ended.
    pub leftover: bool,
}

impl ReconciledPeer {
    /// The one process (pid and start) that is this peer's: the one its session is seen to run in,
    /// else the one its record holds. Never both, or a process that left the session would still
    /// pass as the peer beside the one that runs it now.
    #[must_use]
    pub fn process(&self) -> Option<(u32, Option<u64>)> {
        self.seen
            .as_ref()
            .and_then(|seen| seen.process)
            .or_else(|| self.record.pid.map(|pid| (pid, self.record.proc_start_ns)))
    }

    /// Whether the agent is there: its session is live, or its process went on to another one. Mail
    /// is addressed by `liveness`, since nobody reads an ended session's; who holds a name or a
    /// claim is asked here.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.liveness == "live" || self.seen.as_ref().is_some_and(|seen| seen.outlives_session)
    }

    /// Whether the record is only left over from a session its process no longer runs
    /// ([`SeenSession::leftover`]).
    #[must_use]
    pub fn is_leftover(&self) -> bool {
        self.seen.as_ref().is_some_and(|seen| seen.leftover)
    }

    /// The terminal the agent runs in: where it is seen, else what its record says.
    #[must_use]
    pub fn terminal(&self) -> Option<&str> {
        self.seen
            .as_ref()
            .and_then(|seen| seen.terminal_session_id.as_deref())
            .or(self.record.terminal_session_id.as_deref())
    }

    /// What the agent is doing, in the words of Claude Code's registry when that says so
    /// ([`SeenSession::turn_state`]), else what its record says. The registry is asked first: a
    /// record says what a hook or a registration last wrote, and neither runs when a turn is
    /// interrupted.
    #[must_use]
    pub fn turn_state(&self) -> &str {
        match self.seen.as_ref().and_then(|seen| seen.turn_state) {
            Some(state) => state,
            None => &self.record.turn_state,
        }
    }

    /// Whether the agent is known to be between turns. The registry is asked first, as in
    /// [`ReconciledPeer::turn_state`].
    #[must_use]
    pub fn is_idle(&self) -> bool {
        match self.seen.as_ref().and_then(|seen| seen.turn_state) {
            Some(state) => state_is_idle(state),
            None => self.record.turn_state == "idle",
        }
    }
}

/// Whether a turn state of Claude Code's registry ([`SeenSession::turn_state`]) is one between turns.
fn state_is_idle(state: &str) -> bool {
    matches!(state, "idle" | "done")
}

/// What an upsert does with a name that may not be used: one another peer answers to, a selector
/// word, or text a reader cannot see in full.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NamePolicy {
    /// Leave the name out, log it, and record the rest. For writers nobody would answer: a hook
    /// heartbeat, the app and managed runs, which must not lose a session over its label.
    #[default]
    Drop,
    /// Refuse the whole update with a [`PeerWriteError`] that names the holder. For a caller that
    /// chose the name and can choose another.
    Refuse,
}

/// Parameters to upsert a peer in `peers.json`.
///
/// `None` keeps what the record holds. For `role`, `callsign`, `job_id` and the current task an
/// empty string clears it; a cleared callsign goes back to the one derived from the peer id.
#[derive(Debug, Clone, Default)]
pub struct PeerUpsert {
    pub peer_id: Option<String>,
    pub provider: String,
    pub surface: String,
    pub provider_session_id: Option<String>,
    pub terminal_session_id: Option<String>,
    pub run_id: Option<String>,
    pub worktree_path: String,
    pub branch: Option<String>,
    pub role: Option<String>,
    pub callsign: Option<String>,
    pub job_id: Option<String>,
    pub names: NamePolicy,
    pub turn_state: Option<String>,
    pub auto_wake: Option<bool>,
    pub pid: Option<u32>,
    pub proc_start_ns: Option<u64>,
    /// Creation identity of `pid`, paired with `proc_start_ns`; `None` when the writer could
    /// not observe both together.
    pub proc_identity: Option<String>,
    pub transcript_path: Option<String>,
}

/// Extended peer registration/update parameters carrying rich runtime metadata and capabilities.
#[derive(Debug, Clone, Default)]
pub struct PeerRichUpsert {
    pub base: PeerUpsert,
    pub capabilities: Option<PeerCapabilities>,
    pub model: Option<String>,
    pub availability: Option<String>,
    pub current_task_id: Option<String>,
    pub current_task_summary: Option<String>,
    pub workspace_paths: Option<Vec<String>>,
    pub artifact_dir: Option<String>,
    /// [`PeerRecord::end_reason`], for the hook that reports an end. Goes with a `turn_state` of
    /// `exited`; anything that is not a short word is left out.
    pub end_reason: Option<String>,
    /// The surface of a new record when `base` names none. A stored record keeps its own.
    pub surface_if_new: Option<String>,
}

/// Lifecycle state of a durable agent work handoff persisted in `lanes/handoffs.json`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HandoffStatus {
    Offered,
    Accepted,
    Declined,
    InProgress,
    /// The addressee reported it cannot go on yet. Still open: it resumes through
    /// `in_progress`, or ends as `failed` or `cancelled`.
    Blocked,
    Completed,
    Failed,
    Cancelled,
}

impl HandoffStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offered => "offered",
            Self::Accepted => "accepted",
            Self::Declined => "declined",
            Self::InProgress => "in_progress",
            Self::Blocked => "blocked",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    #[must_use]
    pub fn is_open(self) -> bool {
        matches!(
            self,
            Self::Offered | Self::Accepted | Self::InProgress | Self::Blocked
        )
    }

    #[must_use]
    pub fn is_terminal(self) -> bool {
        !self.is_open()
    }

    #[must_use]
    pub fn can_transition_to(self, next: Self) -> bool {
        match self {
            Self::Offered => matches!(next, Self::Accepted | Self::Declined | Self::Cancelled),
            Self::Accepted => matches!(
                next,
                Self::InProgress | Self::Completed | Self::Failed | Self::Cancelled | Self::Blocked
            ),
            Self::InProgress => matches!(
                next,
                Self::Completed | Self::Failed | Self::Cancelled | Self::Blocked
            ),
            Self::Blocked => matches!(next, Self::InProgress | Self::Failed | Self::Cancelled),
            Self::Declined | Self::Completed | Self::Failed | Self::Cancelled => false,
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CommandError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "offered" => Ok(Self::Offered),
            "accepted" => Ok(Self::Accepted),
            "declined" => Ok(Self::Declined),
            "in_progress" => Ok(Self::InProgress),
            "blocked" => Ok(Self::Blocked),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" | "canceled" => Ok(Self::Cancelled),
            other => Err(CommandError::from(format!(
                "invalid handoff status '{other}'"
            ))),
        }
    }
}

/// `AgentWorkHandoff::closed_by` values.
pub const CLOSED_BY_AGENT_RESULT: &str = "agent_result";
pub const CLOSED_BY_PERSON: &str = "person";
pub const CLOSED_BY_AGENT_TRANSITION: &str = "agent_transition";
/// An offer nobody accepted before its `expires_at_ms`, closed as cancelled by the bus itself.
pub const CLOSED_BY_TTL: &str = "ttl";

/// What the result path's checks found about the closing head, as the record keeps it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResultCheck {
    pub verified: bool,
    pub commits_ahead: Option<u64>,
}

/// Durable structured work handoff persisted in `<git-common-dir>/gitpulse/lanes/handoffs.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentWorkHandoff {
    pub handoff_id: String,
    pub title: String,
    pub summary: String,
    pub from_peer: String,
    pub to_peer: String,
    pub status: HandoffStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_commit: Option<String>,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub symbols: Vec<String>,
    /// What the receiver must show for the work to count as done. Files written before the
    /// handoff tools were one call this `acceptance_criteria`.
    #[serde(default, alias = "acceptance_criteria")]
    pub acceptance: Vec<String>,
    #[serde(default)]
    pub verification_commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Ref holding the sender's uncommitted work as a commit, and that commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// The job this work belongs to: the offer's own, else its task's ([`job_id_for_task`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    /// How the handoff reached its terminal or blocked state: `agent_result` (a verified
    /// `waylode_agent_result` path), `person` (the desktop UI, which runs no authority or
    /// ancestry check), `agent_transition` (an agent's accept/decline/cancel/complete through
    /// the transition path) or `ttl` (an offer that lapsed, cancelled by the bus). Absent while the handoff is open and on records written before this
    /// field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<String>,
    /// Whether the closing head was checked to descend from the offer's base. `Some(false)` is
    /// "not verified", never "failed"; absent means nothing was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified: Option<bool>,
    /// `rev-list --count base..head` of a verified closing head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commits_ahead: Option<u64>,
    #[serde(default)]
    pub transfer_claims: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirty_files_warning: Vec<String>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    /// Set on what a read returns, never stored: the offer's time has passed and the next write
    /// closes it. A read does not change the file, so it says so instead.
    #[serde(skip_deserializing, skip_serializing_if = "std::ops::Not::not")]
    pub lapsed: bool,
    pub thread_key: String,
    pub seq: u64,
}

impl AgentWorkHandoff {
    /// Whether this is an offer nobody accepted in time. Only an offer lapses: work that was
    /// accepted goes on until it ends.
    fn has_lapsed(&self, now_ms: u64) -> bool {
        self.status == HandoffStatus::Offered && self.expires_at_ms.is_some_and(|at| at <= now_ms)
    }

    /// When the claim an open handoff has on its slot runs out: its expiry, or one lifetime past
    /// its last change if that is later (work in progress keeps changing).
    fn slot_until_ms(&self) -> u64 {
        self.expires_at_ms
            .unwrap_or(0)
            .max(self.updated_at_ms.saturating_add(HANDOFF_DEFAULT_TTL_MS))
    }

    /// The job the work belongs to: its own, else its task's for one recorded before handoffs
    /// named a job.
    pub(crate) fn job(&self) -> Option<String> {
        self.job_id
            .clone()
            .or_else(|| self.task_id.as_deref().and_then(job_id_for_task))
    }

    /// This record as a read at `now_ms` returns it.
    fn read_at(mut self, now_ms: u64) -> Self {
        self.lapsed = self.has_lapsed(now_ms);
        self
    }
}

/// What is left of a record that gave way to a newer one. Without it the offer row, which may
/// still be on the bus, would read as open again, and its id could be used a second time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DroppedHandoff {
    handoff_id: String,
    /// How it ended.
    status: HandoffStatus,
    /// Only the clock ended it: its addressee may still be on it, so its offer row stays.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    by_clock: bool,
}

impl DroppedHandoff {
    fn thread(&self) -> String {
        crate::engine::handoff::thread_key(&self.handoff_id)
    }
}

/// Dropped handoffs remembered. Each had an offer row, and the bus holds no more rows than this, so
/// past it at least one has no row left ([`HandoffsState::drop_record`]).
const MAX_DROPPED_HANDOFFS: usize = MAX_BUS_MESSAGES;

#[derive(Debug, Clone, Serialize)]
struct HandoffsState {
    version: u32,
    handoffs: Vec<AgentWorkHandoff>,
    /// The handoffs whose record made room, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dropped: Vec<DroppedHandoff>,
    /// Records of another build this one cannot read (a status it does not know), kept as they
    /// are and written back. One of them must not make every other handoff unreadable.
    #[serde(skip)]
    unread: Vec<serde_json::Value>,
    /// Threads whose offer row was on the bus when a write read this file, and only filled when the
    /// write could forget a dropped handoff: see [`load_handoffs_for_write`].
    #[serde(skip)]
    offers_on_bus: HashSet<String>,
}

impl Default for HandoffsState {
    fn default() -> Self {
        Self {
            version: AGENT_BUS_SCHEMA_VERSION,
            handoffs: Vec::new(),
            dropped: Vec::new(),
            unread: Vec::new(),
            offers_on_bus: HashSet::new(),
        }
    }
}

/// The id of a handoff record this build could not read.
fn unread_handoff_id(row: &serde_json::Value) -> Option<&str> {
    row.get("handoff_id")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.trim().is_empty())
}

impl<'de> Deserialize<'de> for HandoffsState {
    /// Row by row: a row that names its handoff but does not parse is set aside in `unread`. A
    /// row that names none is damage, and fails the file as it always did.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default = "default_bus_schema_version")]
            version: u32,
            handoffs: Vec<serde_json::Value>,
            #[serde(default)]
            dropped: Vec<serde_json::Value>,
        }
        let raw = Raw::deserialize(deserializer)?;
        let mut state = Self {
            version: raw.version,
            // One this build cannot read costs what it says, never the whole file.
            dropped: raw
                .dropped
                .iter()
                .filter_map(|row| DroppedHandoff::deserialize(row).ok())
                .collect(),
            ..Self::default()
        };
        for row in raw.handoffs {
            match AgentWorkHandoff::deserialize(&row) {
                Ok(handoff) => state.handoffs.push(handoff),
                Err(_) if unread_handoff_id(&row).is_some() => state.unread.push(row),
                Err(e) => return Err(serde::de::Error::custom(e)),
            }
        }
        Ok(state)
    }
}

impl HandoffsState {
    /// Whether `id` was used, also by a handoff whose record is gone.
    fn has_id(&self, id: &str) -> bool {
        self.handoffs.iter().any(|h| h.handoff_id == id)
            || self.has_unread(id)
            || self.dropped.iter().any(|d| d.handoff_id == id)
    }

    /// Takes the ended record at `index` out to make room, and remembers its id and how it ended.
    /// Past [`MAX_DROPPED_HANDOFFS`] the oldest is forgotten whose offer row is not on the bus: a
    /// row without what is remembered here would read as an open offer again.
    fn drop_record(&mut self, index: usize) -> AgentWorkHandoff {
        let gone = self.handoffs.remove(index);
        self.dropped.push(DroppedHandoff {
            handoff_id: gone.handoff_id.clone(),
            status: gone.status,
            by_clock: gone.ended_by_clock(),
        });
        while self.dropped.len() > MAX_DROPPED_HANDOFFS {
            let mut oldest = self.dropped.iter();
            let forget = oldest.position(|d| !self.offers_on_bus.contains(&d.thread()));
            self.dropped.remove(forget.unwrap_or(0));
        }
        gone
    }

    fn has_unread(&self, id: &str) -> bool {
        self.unread
            .iter()
            .any(|row| unread_handoff_id(row) == Some(id))
    }

    /// Why the handoff `id` cannot be moved or shown: another build recorded it, or nobody did.
    fn missing(&self, id: &str) -> CommandError {
        CommandError::from(if self.has_unread(id) {
            format!(
                "handoff_unreadable: handoff '{id}' was recorded by a newer Waylode in a form this build cannot read; update Waylode"
            )
        } else {
            format!("handoff '{id}' not found")
        })
    }
}

/// Reads the handoffs file for a write, under the bus lock. When the write could take what is
/// remembered of dropped handoffs past its bound, the bus is read too, for the offers it still has.
fn load_handoffs_for_write(lanes_dir: &Path) -> Result<HandoffsState, CommandError> {
    let mut state: HandoffsState =
        read_json_bounded(&lanes_dir.join(HANDOFFS_FILE), STATE_FILE_CAP)?;
    if state.dropped.len() + state.handoffs.len() >= MAX_DROPPED_HANDOFFS {
        // A bus that cannot be read is replaced by the next post, and its offers with it.
        if let Ok(bus) = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE)) {
            let offers = bus.messages.into_iter();
            state.offers_on_bus = offers
                .filter(|m| m.kind == crate::engine::handoff::HANDOFF_KIND)
                .filter_map(|m| m.thread_key)
                .collect();
        }
    }
    Ok(state)
}

/// Input parameters to offer a new structured work handoff.
#[derive(Debug, Clone, Default)]
pub struct WorkHandoffOffer {
    pub handoff_id: Option<String>,
    pub title: String,
    pub summary: String,
    pub from_peer: String,
    pub to_peer: String,
    pub worktree_path: Option<String>,
    pub branch: Option<String>,
    pub base_commit: Option<String>,
    pub head_commit: Option<String>,
    pub files: Vec<String>,
    pub symbols: Vec<String>,
    pub acceptance: Vec<String>,
    pub verification_commands: Vec<String>,
    pub steps: Vec<String>,
    pub notes: Option<String>,
    /// The commit the work starts from, as the offering worktree reports it. Left empty, the
    /// worktree's (or the repository's) HEAD is read.
    pub base_oid: Option<String>,
    /// The snapshot ref and commit of the sender's uncommitted work, when it was shared.
    pub work_ref: Option<String>,
    pub work_oid: Option<String>,
    pub repo_root: Option<String>,
    pub task_id: Option<String>,
    /// The job the work belongs to. Left empty, it is taken from `task_id`.
    pub job_id: Option<String>,
    pub transfer_claims: bool,
    pub expires_at_ms: Option<u64>,
    /// What the offerer had changed, to go with the offer row.
    pub change_brief: Option<ChangeBrief>,
}

/// Request payload for atomic non-nested file/symbol claim transfer between two peers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaimTransferRequest {
    pub repo_path: String,
    pub from_peer: String,
    pub to_peer: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub symbols: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_path: Option<String>,
}

/// Outcome of an atomic claim transfer across `lanes/claims.json` and `file-claims.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaimTransferResult {
    pub ok: bool,
    pub from_peer: String,
    pub to_peer: String,
    pub transferred_files: Vec<String>,
    pub transferred_symbols: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_worktree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_worktree: Option<String>,
    #[serde(default)]
    pub dirty_files_warning: Vec<String>,
    pub file_claims_updated: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_lane_remaining: Option<AgentLaneClaim>,
    pub to_lane: AgentLaneClaim,
}

/// Persistent delivery and read receipt for a bus message stored in `lanes/receipts.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerDeliveryReceipt {
    pub msg_id: String,
    pub recipient_peer: String,
    pub delivery_outcome: String,
    #[serde(default)]
    pub mailbox_deposited: bool,
    /// Every session whose mailbox was given a copy. The recipient's record names only the session
    /// it has now, and a copy left in an earlier one is still there to be taken back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mailbox_sessions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivered_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_by: Option<String>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReceiptsState {
    #[serde(default = "default_bus_schema_version")]
    version: u32,
    receipts: Vec<PeerDeliveryReceipt>,
}

impl Default for ReceiptsState {
    fn default() -> Self {
        Self {
            version: AGENT_BUS_SCHEMA_VERSION,
            receipts: Vec::new(),
        }
    }
}

/// Filter options for [`list_inbox_threads_filtered`].
#[derive(Debug, Clone, Default)]
pub struct InboxThreadFilter {
    pub agent_id: Option<String>,
    pub status: Option<String>,
    pub kind: Option<String>,
    pub peer: Option<String>,
    /// Only threads with a message on this job.
    pub job_id: Option<String>,
    pub thread_key: Option<String>,
    /// Only threads with a message somebody else wrote that this reader has not read. Blank is
    /// any reader: a message nobody has read.
    pub unread_by: Option<String>,
    pub limit: Option<usize>,
}

/// What [`list_inbox_threads_reporting`] found.
#[derive(Debug, Clone, Default)]
pub struct InboxThreadListing {
    pub threads: Vec<AgentInboxThread>,
    /// How many threads matched before `limit` cut the list.
    pub total: usize,
    /// Why the handoff records could not be read. The threads of handoffs are then given the
    /// standing their last row has, which may not be where the handoff stands.
    pub handoffs_error: Option<String>,
}

/// Filter options for [`list_work_handoffs_filtered`].
#[derive(Debug, Clone, Default)]
pub struct WorkHandoffFilter {
    pub peer: Option<String>,
    pub status: Option<HandoffStatus>,
    pub job_id: Option<String>,
}

/// Fail-closed peer target resolution error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerResolutionError {
    AmbiguousPeer {
        target: String,
        candidates: Vec<ReconciledPeer>,
    },
    NotFound {
        target: String,
    },
    /// A `provider:<name>` selector with no live peer of that provider besides the sender.
    NoLiveProviderPeers {
        target: String,
        provider: String,
    },
    /// A `role:<name>` selector with no live peer in that role besides the sender.
    NoLiveRolePeers {
        target: String,
        role: String,
    },
    /// A `job:<id>` selector with no live peer on that job besides the sender.
    NoLiveJobPeers {
        target: String,
        job_id: String,
    },
    /// The target is a peer this repository knows, and nothing can be handed to it: it has
    /// exited, or whether it runs could not be judged. Never answered with another peer that
    /// happens to have the same role or branch.
    Unreachable {
        target: String,
        peer: Box<ReconciledPeer>,
    },
    /// A group selector that matches more live peers than one fan-out may reach.
    TooManyTargets {
        target: String,
        matched: usize,
        cap: usize,
    },
    Bus(CommandError),
}

impl PeerResolutionError {
    pub fn into_command_error(self) -> CommandError {
        match self {
            Self::AmbiguousPeer { target, candidates } => {
                let ids: Vec<String> = candidates
                    .iter()
                    .map(|c| {
                        format!(
                            "{} (provider={}, branch={}, session={})",
                            c.record.peer_id,
                            c.record.provider,
                            c.record.branch.as_deref().unwrap_or("-"),
                            c.record.provider_session_id.as_deref().unwrap_or("-")
                        )
                    })
                    .collect();
                CommandError::from(format!(
                    "ambiguous_peer: target '{target}' matched {} live sessions [{}]; pass an explicit peer_id or provider_session_id",
                    candidates.len(),
                    ids.join(", ")
                ))
            }
            Self::NotFound { target } => CommandError::from(format!(
                "peer_not_found: no live or resumable peer of this clone matched '{target}'; an agent of another clone or host is written to as <callsign>@<host>, once a packet from it was imported"
            )),
            Self::NoLiveProviderPeers { target, provider } => CommandError::from(format!(
                "no_live_provider_peers: '{target}' matched no live '{provider}' peer other than the sender; nothing was sent"
            )),
            Self::NoLiveRolePeers { target, role } => CommandError::from(format!(
                "no_live_role_peers: '{target}' matched no live peer with role '{role}' other than the sender; nothing was sent"
            )),
            Self::NoLiveJobPeers { target, job_id } => CommandError::from(format!(
                "no_live_job_peers: '{target}' matched no live peer on job '{job_id}' other than the sender; nothing was sent"
            )),
            Self::Unreachable { target, peer } => CommandError::from(format!(
                "peer_unreachable: '{target}' is peer {}, which is {}{}; nothing was sent",
                peer.record.peer_id,
                peer.liveness,
                peer.liveness_reason
                    .as_deref()
                    .map(|why| format!(" ({why})"))
                    .unwrap_or_default()
            )),
            Self::TooManyTargets {
                target,
                matched,
                cap,
            } => CommandError::from(format!(
                "too_many_targets: '{target}' matched {matched} live peers, more than the fan-out cap of {cap}; nothing was sent, name peers explicitly"
            )),
            Self::Bus(err) => err,
        }
    }
}

/// Structured agent-to-agent coordination message stored under `<git-common-dir>/gitpulse/lanes/`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentBusMessage {
    pub seq: u64,
    pub from_agent: String,
    pub to_agent: Option<String>,
    pub kind: String,
    pub body: String,
    pub branch: Option<String>,
    pub created_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_by: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hop: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_hops: Option<u32>,
    /// The job the message is about, as its sender gave it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// The role and callsign the sender had when it wrote this. `from_agent` is who it is; these
    /// are what it calls itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_callsign: Option<String>,
    /// What the sender had changed, when it asked for that to go with the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change_brief: Option<ChangeBrief>,
    /// Set when the message came in a packet from another host: where from, and what it was there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote: Option<remote::RemoteOrigin>,
    /// The seqs of the asks this row ended on its thread, settled when it was stored: roles change
    /// afterwards, and who withdrew is not on the row. Read by [`asks::open_asks`]. A row that ends
    /// asks and lacks this is an earlier build's, and ended every ask open on its thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closes: Option<Vec<u64>>,
    /// The same on every copy that one send put on a thread for several agents, made by this
    /// server and never given by a caller. The copies are one turn of the thread, with one hop and
    /// one ceiling. The copies of an ask are one ask: none replaces another, and what ends the ask
    /// ends them all. The part before the dot ([`asks::send_group`]) stays the same when the send
    /// is repeated; the rest does not, so a repeat is a turn of its own. A row without it, an
    /// earlier build's included, is a message of its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub send_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct MessagesState {
    #[serde(default = "default_bus_schema_version")]
    version: u32,
    next_seq: u64,
    dropped_before_seq: u64,
    messages: Vec<AgentBusMessage>,
}

impl Default for MessagesState {
    fn default() -> Self {
        Self {
            version: AGENT_BUS_SCHEMA_VERSION,
            next_seq: 0,
            dropped_before_seq: 0,
            messages: Vec::new(),
        }
    }
}

/// Bounded inbox page returned to an agent reading the coordination bus.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentInboxPage {
    pub messages: Vec<AgentBusMessage>,
    pub latest_seq: u64,
    pub dropped_before_seq: u64,
    /// Seqs of the rows in this page that sit below `dropped_before_seq`. Eviction spares
    /// pinned rows (open asks, unread direct messages), so one can outlive later evictions;
    /// this names them so "everything below `dropped_before_seq` was dropped" is never read
    /// as covering a row the reader was just handed. Bounded by the pin caps.
    #[serde(default)]
    pub pinned_below_dropped_before_seq: Vec<u64>,
}

/// Seqs of the retained `rows` that are below `dropped_before_seq`, oldest first.
fn seqs_below_dropped(rows: &[AgentBusMessage], dropped_before_seq: u64) -> Vec<u64> {
    rows.iter()
        .map(|m| m.seq)
        .filter(|seq| *seq < dropped_before_seq)
        .collect()
}

/// Grouped conversation thread and structured ask status modeled on Vespin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentInboxThread {
    pub thread_key: String,
    pub title: String,
    pub status: String,
    pub ask_type: Option<String>,
    pub latest_msg: AgentBusMessage,
    pub messages: Vec<AgentBusMessage>,
    pub from_agent: String,
    pub to_agent: Option<String>,
    pub updated_at_ms: u64,
    /// The seqs of the asks that still wait on it.
    #[serde(default)]
    pub open_asks: Vec<u64>,
}

/// Pre-edit file or symbol claim collision between two parallel agent lanes.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClaimConflict {
    pub agent_a: String,
    pub branch_a: String,
    pub agent_b: String,
    pub branch_b: String,
    pub overlapping_files: Vec<String>,
    pub overlapping_symbols: Vec<String>,
}

/// Cross-worktree semantic graph collision detected via `WorktreeOverlay` `RoaringBitmap`
/// and 1-hop `CsrGraphReader` caller/callee adjacency.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SemanticLaneConflict {
    pub worktree_a: String,
    pub branch_a: Option<String>,
    pub worktree_b: String,
    pub branch_b: Option<String>,
    /// `"same_csr_node"` or `"caller_callee_1hop"`
    pub relation: String,
    pub direct_dirty_node_overlap: usize,
    /// Calls from code one lane edits to code the other edits, leaving out a called function
    /// whose declaration is known to be unchanged.
    pub caller_callee_linked_nodes: usize,
}

/// Quarantined 3-way committed merge conflict between two sibling worktrees.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OdbPairConflict {
    pub worktree_a: String,
    pub branch_a: Option<String>,
    pub worktree_b: String,
    pub branch_b: Option<String>,
    /// `"conflict"` or `"unknown"`
    pub state: String,
    pub paths: Vec<String>,
    pub paths_total: usize,
    pub reason: Option<String>,
}

/// A radar layer that could not run for one worktree, with the reason. A worktree
/// listed here is in `worktrees_unscanned`, never in `worktrees_scanned`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RadarScanError {
    pub worktree: String,
    pub error: String,
}

/// Per-layer conflict breakdown inside a [`RadarGateVerdict`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RadarLayerCounts {
    pub claim: usize,
    pub semantic: usize,
    pub odb: usize,
}

impl RadarLayerCounts {
    pub fn total(&self) -> usize {
        self.claim + self.semantic + self.odb
    }
}

/// Final gate decision recorded by `waylode-worktree radar` for a configured
/// `--fail-on` layer policy and `--fail-on-incomplete` flag.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RadarGateDecision {
    Pass,
    Fail,
    Incomplete,
}

/// Precomputed policy verdict embedded in [`ParallelAgentRadarReport`] so
/// repo-free publishers (`waylode-worktree radar-publish`) publish the exact
/// conclusion decided by `waylode-worktree radar` without duplicating `--fail-on`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RadarGateVerdict {
    pub fail_on: Vec<String>,
    #[serde(default)]
    pub fail_on_incomplete: bool,
    #[serde(default)]
    pub failed_layers: Vec<String>,
    pub blocking_conflicts: usize,
    pub advisory_conflicts: usize,
    #[serde(default)]
    pub blocking_by_layer: RadarLayerCounts,
    #[serde(default)]
    pub advisory_by_layer: RadarLayerCounts,
    #[serde(default)]
    pub incomplete: bool,
    pub decision: RadarGateDecision,
}

/// Unified 3-layer parallel agent radar report.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ParallelAgentRadarReport {
    pub worktrees_scanned: usize,
    pub worktrees_unscanned: usize,
    pub lanes_registered: usize,
    pub csr_graph_available: bool,
    pub csr_generation: Option<u64>,
    pub claim_conflicts: Vec<ClaimConflict>,
    pub semantic_conflicts: Vec<SemanticLaneConflict>,
    pub odb_merge_conflicts: Vec<OdbPairConflict>,
    /// Any layer was capped: a conflict list, the ODB pair budget, or a
    /// worktree's changed-file list.
    pub truncated: bool,
    /// Why each unscanned worktree (or skipped layer) produced no answer. A
    /// locked worktree whose directory is missing is unscanned without an entry
    /// here; an unlocked one is gone and is not counted at all.
    #[serde(default)]
    pub scan_errors: Vec<RadarScanError>,
    /// Set when the symbol-level (semantic) layer was not run although there is
    /// a code map: it is in another format, damaged or otherwise unreadable. An
    /// empty `semantic_conflicts` then says nothing. It holds no launch or
    /// publish by itself; `fail_on_incomplete` counts it as incomplete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_unchecked: Option<String>,
    /// Optional precomputed gate verdict produced by `waylode-worktree radar`.
    /// Absent on legacy reports, which fall back to all-layer failure in publishers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_verdict: Option<RadarGateVerdict>,
}

pub use crate::engine::scope_inference::PreflightScopeSource;

/// Input parameters for [`evaluate_launch_preflight`], shared across desktop handoff,
/// Wave Launch, and MCP launch surfaces.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchPreflightRequest {
    pub repo_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkout_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_branch: Option<String>,
    #[serde(default)]
    pub candidate_files: Vec<String>,
    #[serde(default)]
    pub candidate_symbols: Vec<String>,
    /// Optional per-file symbol map for candidate launch scope. Files omitted
    /// from this map are treated as unscoped (whole-file) claims.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub candidate_file_symbols: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub scope_source: PreflightScopeSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_run_id: Option<String>,
    #[serde(default)]
    pub isolate_worktree: bool,
}

/// Layer 1 claim collision found during pre-execution preflight.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightClaimHit {
    pub holder: String,
    pub branch: String,
    pub overlapping_files: Vec<String>,
    pub overlapping_symbols: Vec<String>,
}

/// Uncommitted dirty worktree paths that collide with a planned launch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightDirtyHit {
    pub worktree: String,
    pub branch: Option<String>,
    pub paths: Vec<String>,
}

/// Layer 2 DevMap CSR semantic collision (direct node overlap or 1-hop caller/callee).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightSemanticHit {
    pub worktree_a: String,
    pub branch_a: Option<String>,
    pub worktree_b: String,
    pub branch_b: Option<String>,
    pub relation: String,
    pub direct_dirty_node_overlap: usize,
    pub caller_callee_linked_nodes: usize,
}

/// Layer 3 quarantined ODB 3-way merge conflict found during preflight.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightOdbHit {
    pub worktree_a: String,
    pub branch_a: Option<String>,
    pub worktree_b: String,
    pub branch_b: Option<String>,
    pub state: String,
    pub paths: Vec<String>,
    pub paths_total: usize,
    pub reason: Option<String>,
}

/// Divergence and quarantined merge-tree status for a requested target branch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreflightBranchDivergence {
    pub branch: String,
    pub base_branch: String,
    pub ahead: usize,
    pub behind: usize,
    pub merge_conflicts: Vec<String>,
}

/// Deterministic 3-layer pre-execution conflict verdict returned to desktop UI,
/// workbench preparation, Wave Launch, and MCP launch tools.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LaunchPreflightVerdict {
    pub ok: bool,
    pub blocked: bool,
    pub degraded: bool,
    #[serde(default)]
    pub scope_source: PreflightScopeSource,
    pub summary: String,
    pub offending_paths: Vec<String>,
    pub holding_lanes: Vec<String>,
    pub claim_hits: Vec<PreflightClaimHit>,
    pub dirty_hits: Vec<PreflightDirtyHit>,
    pub semantic_hits: Vec<PreflightSemanticHit>,
    pub odb_hits: Vec<PreflightOdbHit>,
    pub branch_divergence: Option<PreflightBranchDivergence>,
    pub csr_graph_available: bool,
    pub worktrees_scanned: usize,
    pub worktrees_unscanned: usize,
    pub truncated: bool,
    pub scan_errors: Vec<RadarScanError>,
    /// The radar's [`ParallelAgentRadarReport::semantic_unchecked`]. Shown to
    /// the person launching; it does not degrade the verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_unchecked: Option<String>,
    #[serde(default)]
    pub inferred_files: Vec<String>,
    #[serde(default)]
    pub inferred_symbols: Vec<String>,
    #[serde(default)]
    pub policy_decision: crate::preflight_policy::PreflightGateDecision,
    #[serde(default)]
    pub policy_reason: Option<String>,
}

/// Maximum number of ranked candidates evaluated by the conflict-graph wave
/// batch planner (matches `waveLaunch.ts`'s top-20 candidate slice).
pub const MAX_WAVE_PLANNER_CANDIDATES: usize = 20;

/// One queued candidate task submitted to [`plan_wave_batch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaveBatchCandidate {
    pub id: String,
    pub title: String,
    pub rank: usize,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub symbols: Vec<String>,
}

/// Input parameters for [`plan_wave_batch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaveBatchPlanRequest {
    pub repo_path: String,
    pub max_batch_size: usize,
    #[serde(default)]
    pub candidates: Vec<WaveBatchCandidate>,
}

/// One conflict edge between two queued candidates in the wave conflict graph.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaveBatchConflictEdge {
    pub from_id: String,
    pub to_id: String,
    pub kind: String,
    pub detail: String,
}

/// A queued candidate deferred from wave 1 because it conflicts with a chosen
/// wave-1 task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaveBatchDeferred {
    pub id: String,
    pub title: String,
    pub blocked_by_id: String,
    pub blocked_by_title: String,
    pub kind: String,
    pub reason: String,
}

/// One conflict-free wave in the ordered batch partition.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaveBatchWave {
    pub wave_index: usize,
    pub candidate_ids: Vec<String>,
}

/// Deterministic conflict-graph schedule returned by [`plan_wave_batch`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WaveBatchPlanResult {
    pub chosen_ids: Vec<String>,
    pub waves: Vec<WaveBatchWave>,
    pub deferred: Vec<WaveBatchDeferred>,
    pub edges: Vec<WaveBatchConflictEdge>,
    pub csr_graph_available: bool,
    pub degraded: bool,
    pub degraded_notice: Option<String>,
}

/// Per-worktree dirty-node scan results, tallied so a failed scan is never counted as done.
#[derive(Default)]
struct OverlayScan {
    scanned: usize,
    unscanned: usize,
    truncated: bool,
    errors: Vec<RadarScanError>,
    overlays: Vec<(String, Option<String>, RoaringBitmap)>,
    /// [`DirtyNodeScan::signature_changed_nodes`] by the path in `overlays`.
    signature_changed: HashMap<String, RoaringBitmap>,
}

#[cfg(test)]
fn scan_worktree_overlays(
    worktrees: &[&WorktreeInfo],
    scan: impl FnMut(&WorktreeInfo) -> Result<DirtyNodeScan, CommandError>,
) -> OverlayScan {
    scan_worktree_overlays_within(worktrees, None, scan)
}

fn scan_worktree_overlays_within(
    worktrees: &[&WorktreeInfo],
    deadline: Option<Instant>,
    mut scan: impl FnMut(&WorktreeInfo) -> Result<DirtyNodeScan, CommandError>,
) -> OverlayScan {
    let mut out = OverlayScan::default();
    let mut deadline_logged = false;
    for wt in worktrees {
        if deadline.is_some_and(|d| Instant::now() >= d) {
            out.unscanned += 1;
            out.truncated = true;
            if !deadline_logged {
                deadline_logged = true;
                out.errors.push(RadarScanError {
                    worktree: wt.path.clone(),
                    error: "overlay scan budget (10s) exhausted".to_string(),
                });
            }
            continue;
        }
        if !Path::new(&wt.path).is_dir() {
            out.unscanned += 1;
            continue;
        }
        match scan(wt) {
            Ok(found) => {
                out.scanned += 1;
                out.truncated |= found.truncated;
                if !found.dirty_nodes.is_empty() {
                    out.signature_changed
                        .insert(wt.path.clone(), found.signature_changed_nodes);
                    out.overlays
                        .push((wt.path.clone(), wt.branch.clone(), found.dirty_nodes));
                }
            }
            Err(err) => {
                // The listing's `dirty_files` count says the worktree has changes, not
                // that its nodes were scanned; a failed scan is unscanned.
                out.unscanned += 1;
                out.errors.push(RadarScanError {
                    worktree: wt.path.clone(),
                    error: err.message().to_string(),
                });
            }
        }
    }
    out
}

pub(crate) fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const BUS_LOCK_FILE: &str = ".bus.lock";
const BUS_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

thread_local! {
    /// Set by [`waiting_for_bus_until`].
    static BUS_WAIT_UNTIL: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

/// Runs `f`, in which no call on this thread waits for the bus lock past `until`: for a reader
/// that has to answer in time. The lock is still taken where it is free, and one that is not in
/// time is the error it always was.
pub(crate) fn waiting_for_bus_until<T>(until: Instant, f: impl FnOnce() -> T) -> T {
    struct Restore(Option<Instant>);
    impl Drop for Restore {
        fn drop(&mut self) {
            BUS_WAIT_UNTIL.set(self.0);
        }
    }
    let _restore = Restore(BUS_WAIT_UNTIL.replace(Some(until)));
    f()
}

/// How long to wait for the bus lock now.
fn bus_lock_wait() -> Duration {
    BUS_WAIT_UNTIL.get().map_or(BUS_LOCK_TIMEOUT, |until| {
        until
            .saturating_duration_since(Instant::now())
            .min(BUS_LOCK_TIMEOUT)
    })
}

/// The part of the bus lock that holds off the other threads of this process. It is waited for
/// without a limit, except within [`waiting_for_bus_until`].
fn lock_in_process(lock: &Mutex<()>) -> Result<MutexGuard<'_, ()>, CommandError> {
    if BUS_WAIT_UNTIL.get().is_none() {
        return Ok(lock.lock().unwrap_or_else(PoisonError::into_inner));
    }
    loop {
        match lock.try_lock() {
            Ok(held) => return Ok(held),
            Err(TryLockError::Poisoned(poisoned)) => return Ok(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        if bus_lock_wait().is_zero() {
            return Err(CommandError::from(
                "timed out waiting for the coordination bus, which this process is using",
            ));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn bus_lock_for(common_dir: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map_mutex = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = map_mutex.lock().unwrap_or_else(PoisonError::into_inner);
    Arc::clone(
        map.entry(common_dir.to_path_buf())
            .or_insert_with(|| Arc::new(Mutex::new(()))),
    )
}

/// An exclusive advisory lock on a file (`flock(2)` on unix, `LockFileEx` on
/// Windows, both through the standard library) held until dropped.
pub(crate) struct AdvisoryFileLock {
    file: fs::File,
}

impl Drop for AdvisoryFileLock {
    fn drop(&mut self) {
        // Closing the file releases the lock too; this says so first.
        let _ = self.file.unlock();
    }
}

/// Opens `path` for locking: read and write, created when `create`, and
/// private (mode 0600) where the platform has modes.
fn open_lock_file(path: &Path, create: bool) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn owned_privately_dir(meta: &fs::Metadata, dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = dir;
        // SAFETY: geteuid has no preconditions and cannot fail.
        meta.uid() == unsafe { libc::geteuid() }
    }
    #[cfg(windows)]
    {
        let _ = meta;
        crate::win_private::sys::of_path(dir).is_some_and(|security| security.owned_by_me())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (meta, dir);
        true
    }
}

/// Ensures `lanes_dir` is a real, non-symlink, user-owned directory.
/// When `create` is true, tightens permissions to `0700` (private ACL on Windows).
/// When `create` is false, fails closed only on group/world-writable modes without mutating disk permissions,
/// and returns `Ok(())` if `lanes_dir` does not exist yet.
fn ensure_private_lanes_dir(lanes_dir: &Path, create: bool) -> Result<(), CommandError> {
    match fs::symlink_metadata(lanes_dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(CommandError::from(format!(
                    "lanes directory {} must be a real directory, not a symlink",
                    lanes_dir.display()
                )));
            }
            if !owned_privately_dir(&meta, lanes_dir) {
                return Err(CommandError::from(format!(
                    "lanes directory {} is not owned by this user",
                    lanes_dir.display()
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if !create {
                    if meta.mode() & 0o022 != 0 {
                        return Err(CommandError::from(format!(
                            "lanes directory {} is writable by group or others ({:o}); refusing untrusted bus state",
                            lanes_dir.display(),
                            meta.mode() & 0o777
                        )));
                    }
                } else if meta.mode() & 0o077 != 0 {
                    fs::set_permissions(lanes_dir, fs::Permissions::from_mode(0o700)).map_err(
                        |e| {
                            CommandError::from(format!(
                                "cannot tighten permissions on {}: {e}",
                                lanes_dir.display()
                            ))
                        },
                    )?;
                    let after = fs::symlink_metadata(lanes_dir).map_err(|e| {
                        CommandError::from(format!("cannot inspect {}: {e}", lanes_dir.display()))
                    })?;
                    if after.file_type().is_symlink()
                        || !after.is_dir()
                        || after.mode() & 0o077 != 0
                    {
                        return Err(CommandError::from(format!(
                            "lanes directory {} is not private (0700)",
                            lanes_dir.display()
                        )));
                    }
                }
            }
            #[cfg(windows)]
            {
                use crate::win_private::sys;
                let security = sys::of_path(lanes_dir).ok_or_else(|| {
                    CommandError::from(format!(
                        "lanes directory {} security descriptor is unreadable",
                        lanes_dir.display()
                    ))
                })?;
                if create && !security.private_to_me() {
                    sys::make_private(lanes_dir).map_err(|e| {
                        CommandError::from(format!(
                            "cannot tighten permissions on {}: {e}",
                            lanes_dir.display()
                        ))
                    })?;
                }
            }
            Ok(())
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                || (!create && e.kind() == std::io::ErrorKind::NotADirectory) =>
        {
            if !create {
                return Ok(());
            }
            if let Some(parent) = lanes_dir.parent() {
                fs::create_dir_all(parent).map_err(|err| {
                    CommandError::from(format!("cannot create {}: {err}", parent.display()))
                })?;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                match fs::DirBuilder::new().mode(0o700).create(lanes_dir) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(err) => {
                        return Err(CommandError::from(format!(
                            "cannot create {}: {err}",
                            lanes_dir.display()
                        )))
                    }
                }
            }
            #[cfg(not(unix))]
            {
                fs::create_dir_all(lanes_dir).map_err(|err| {
                    CommandError::from(format!("cannot create {}: {err}", lanes_dir.display()))
                })?;
            }
            // Re-verify after creation (never follow a racing symlink).
            let meta = fs::symlink_metadata(lanes_dir).map_err(|err| {
                CommandError::from(format!("cannot inspect {}: {err}", lanes_dir.display()))
            })?;
            if meta.file_type().is_symlink()
                || !meta.is_dir()
                || !owned_privately_dir(&meta, lanes_dir)
            {
                return Err(CommandError::from(format!(
                    "lanes directory {} is not a private directory of this user",
                    lanes_dir.display()
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                if meta.mode() & 0o077 != 0 {
                    fs::set_permissions(lanes_dir, fs::Permissions::from_mode(0o700)).map_err(
                        |err| {
                            CommandError::from(format!(
                                "cannot set 0700 on {}: {err}",
                                lanes_dir.display()
                            ))
                        },
                    )?;
                }
            }
            #[cfg(windows)]
            {
                use crate::win_private::sys;
                let security = sys::of_path(lanes_dir).ok_or_else(|| {
                    CommandError::from(format!(
                        "lanes directory {} is not private to this user",
                        lanes_dir.display()
                    ))
                })?;
                if !security.private_to_me() {
                    sys::make_private(lanes_dir).map_err(|err| {
                        CommandError::from(format!(
                            "cannot make {} private: {err}",
                            lanes_dir.display()
                        ))
                    })?;
                }
            }
            Ok(())
        }
        Err(e) => Err(CommandError::from(format!(
            "cannot inspect {}: {e}",
            lanes_dir.display()
        ))),
    }
}

fn acquire_bus_file_lock(
    lanes_dir: &Path,
    create_dir: bool,
) -> Result<Option<AdvisoryFileLock>, CommandError> {
    ensure_private_lanes_dir(lanes_dir, create_dir)?;
    let lock_path = lanes_dir.join(BUS_LOCK_FILE);
    let file = match open_lock_file(&lock_path, create_dir) {
        Ok(f) => f,
        Err(e) if !create_dir && e.kind() == std::io::ErrorKind::NotFound => {
            // Windows says "not found" below a regular file, too, where Unix says "not a
            // directory": that state cannot be read, which is not state never written.
            if let Some(blocker) = crate::insights::claims::file_in_the_way(&lock_path) {
                return Err(CommandError::from(format!(
                    "cannot open coordination lock {}: {} is not a directory",
                    lock_path.display(),
                    blocker.display()
                )));
            }
            return Ok(None);
        }
        Err(e) => {
            return Err(CommandError::from(format!(
                "cannot open coordination lock {}: {e}",
                lock_path.display()
            )))
        }
    };
    lock_exclusive_within(file, &lock_path, bus_lock_wait(), "coordination bus").map(Some)
}

/// Takes an exclusive lock on the already-open `file`, retrying with backoff
/// (1-25 ms) until `timeout`. `what` names the lock in errors.
fn lock_exclusive_within(
    file: fs::File,
    lock_path: &Path,
    timeout: std::time::Duration,
    what: &str,
) -> Result<AdvisoryFileLock, CommandError> {
    let deadline = std::time::Instant::now() + timeout;
    let mut backoff_ms = 1u64;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(AdvisoryFileLock { file }),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(err))
                if err.kind() == std::io::ErrorKind::Interrupted =>
            {
                continue;
            }
            Err(std::fs::TryLockError::Error(err)) => {
                return Err(CommandError::from(format!(
                    "cannot lock {what} {}: {err}",
                    lock_path.display()
                )));
            }
        }
        if std::time::Instant::now() >= deadline {
            return Err(CommandError::from(format!(
                "timed out after {:.1}s waiting for {what} lock {}",
                timeout.as_secs_f64(),
                lock_path.display()
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(backoff_ms));
        backoff_ms = (backoff_ms * 2).min(25);
    }
}

/// An exclusive advisory lock on `lock_path`, created (private, with its
/// directory) when missing, waited for up to `timeout`. Another process
/// holding it is waited out; anything else is an error. `what` names the lock
/// in errors.
pub(crate) fn exclusive_file_lock(
    lock_path: &Path,
    timeout: std::time::Duration,
    what: &str,
) -> Result<AdvisoryFileLock, CommandError> {
    if let Some(dir) = lock_path.parent() {
        fs::create_dir_all(dir)
            .map_err(|e| CommandError::from(format!("cannot create {}: {e}", dir.display())))?;
    }
    let file = open_lock_file(lock_path, true)
        .map_err(|e| format!("cannot open {what} lock {}: {e}", lock_path.display()))?;
    lock_exclusive_within(file, lock_path, timeout, what)
}

fn parse_lane_temp_pid(file_name: &str) -> Option<u32> {
    let without_tmp = file_name.strip_suffix(".tmp")?;
    let (rest, seq_str) = without_tmp.rsplit_once('.')?;
    if seq_str.is_empty() || !seq_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (stem, pid_str) = rest.rsplit_once('.')?;
    if stem.is_empty() || pid_str.is_empty() {
        return None;
    }
    pid_str.parse::<u32>().ok()
}

fn is_pid_dead(pid: u32) -> bool {
    #[cfg(unix)]
    {
        let Ok(native_pid) = i32::try_from(pid) else {
            return true;
        };
        if native_pid <= 0 {
            return true;
        }
        // SAFETY: `kill(pid, 0)` performs only an existence/permission check and sends no signal.
        let rc = unsafe { libc::kill(native_pid, 0) };
        if rc == -1 {
            std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        } else {
            false
        }
    }
    // Gone only when no process holds the pid or it has exited; a refused or
    // unreadable answer stays "not dead", so a live writer's temp is kept.
    #[cfg(windows)]
    {
        !crate::sysload::winproc::sys::process_exists(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

/// Removes the temporary files dead or stuck writers left in `lanes_dir`, at most once per
/// [`STALE_LANE_TEMP_SWEEP_EVERY`] across processes; in between it costs one `stat`. It needs no
/// lock: it touches only a dead process's file or one no live write takes that long to rename.
fn sweep_stale_lane_temps(lanes_dir: &Path) {
    let now = SystemTime::now();
    let stamp = lanes_dir.join(TEMP_SWEEP_STAMP_FILE);
    // A stamp from the future (a clock that moved back) counts as due.
    let swept_recently = fs::symlink_metadata(&stamp)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|at| now.duration_since(at).ok())
        .is_some_and(|age| age < STALE_LANE_TEMP_SWEEP_EVERY);
    if swept_recently {
        return;
    }
    let Ok(entries) = fs::read_dir(lanes_dir) else {
        return;
    };
    // Best effort: without a stamp the next caller sweeps again.
    let _ = write_ephemeral_atomic(&stamp, b"");
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(pid) = parse_lane_temp_pid(name) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let stale_mtime = meta
            .modified()
            .ok()
            .and_then(|mtime| now.duration_since(mtime).ok())
            .is_some_and(|age| age > STALE_LANE_TEMP_AGE);
        if is_pid_dead(pid) || stale_mtime {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Non-fsynced atomic write-and-rename for ephemeral heartbeat registries (`peers.json`).
fn write_ephemeral_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_0600_inner(path, bytes, false)
}

/// Fsynced `0600` atomic write-and-rename for durable coordination state (`handoffs.json`, `receipts.json`).
pub(crate) fn write_durable_atomic_0600(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_0600_inner(path, bytes, true)
}

fn write_atomic_0600_inner(path: &Path, bytes: &[u8], fsync: bool) -> std::io::Result<()> {
    use std::io::Write;
    static NEXT_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Some(parent) = path.parent() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "state path has no parent",
        ));
    };
    fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("state");
    let seq = NEXT_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp_path = parent.join(format!("{file_name}.{}.{seq}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let write_result = (|| -> std::io::Result<()> {
        let mut file = options.open(&tmp_path)?;
        file.write_all(bytes)?;
        if fsync {
            file.sync_all()?;
        }
        drop(file);
        fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

fn with_bus_lock<T>(
    lanes_dir: &Path,
    create_dir: bool,
    f: impl FnOnce() -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    let lock = bus_lock_for(lanes_dir);
    let _in_proc = lock_in_process(&lock)?;
    let _cross_proc = acquire_bus_file_lock(lanes_dir, create_dir)?;
    if create_dir {
        sweep_stale_lane_temps(lanes_dir);
    }
    f()
}

/// The lanes directory of a repository a person approved. The bus is Waylode
/// state under the repository's `.git` (claims, peers, messages), so every
/// writer, and every reader that acknowledges, resolves it here.
fn lanes_dir_for_repo(repo_path: &str) -> Result<(PathBuf, PathBuf), CommandError> {
    lanes_dir_admitted(validate_repo(repo_path)?)
}

/// [`lanes_dir_for_repo`] for a view that only reads the bus: an inert
/// repository is admitted too.
fn lanes_dir_for_repo_git_safe(repo_path: &str) -> Result<(PathBuf, PathBuf), CommandError> {
    lanes_dir_admitted(validate_repo_git_safe(repo_path)?)
}

fn lanes_dir_admitted(repo: PathBuf) -> Result<(PathBuf, PathBuf), CommandError> {
    let common = resolve_git_common_dir(&repo)?;
    let dir = LANES_SUBDIR
        .split('/')
        .fold(common.clone(), |acc, part| acc.join(part));
    Ok((repo, dir))
}

fn read_json_bounded<T: for<'de> Deserialize<'de> + Default>(
    path: &Path,
    cap_bytes: u64,
) -> Result<T, CommandError> {
    read_json_bounded_hint(path, cap_bytes, "", "")
}

/// [`read_json_bounded`] whose over-cap and damaged-JSON errors end with `hint` and whose
/// valid-JSON-of-another-shape error ends with `shape_hint`, so a reader that cannot repair
/// the file can say who will, and not promise a repair that a write refuses.
fn read_json_bounded_hint<T: for<'de> Deserialize<'de> + Default>(
    path: &Path,
    cap_bytes: u64,
    hint: &str,
    shape_hint: &str,
) -> Result<T, CommandError> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => {
            return Err(CommandError::from(format!(
                "cannot open {}: {e}",
                path.display()
            )))
        }
    };
    let mut buf = Vec::new();
    file.take(cap_bytes + 1)
        .read_to_end(&mut buf)
        .map_err(|e| CommandError::from(format!("cannot read {}: {e}", path.display())))?;
    if buf.len() as u64 > cap_bytes {
        return Err(CommandError::from(format!(
            "coordination state {} exceeds {} byte cap{hint}",
            path.display(),
            cap_bytes
        )));
    }
    if buf.is_empty() {
        return Ok(T::default());
    }
    let value: serde_json::Value = serde_json::from_slice(&buf).map_err(|e| {
        CommandError::from(format!(
            "corrupt coordination state {}: {e}{hint}",
            path.display()
        ))
    })?;
    check_bus_schema_version(&value, path, shape_hint)?;
    serde_json::from_value(value).map_err(|e| {
        CommandError::from(format!(
            "coordination state {} is valid JSON in a shape this build cannot read: {e}{shape_hint}",
            path.display()
        ))
    })
}

fn sanitize_token(label: &str, val: &str, max_len: usize) -> Result<String, CommandError> {
    let trimmed = val.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(CommandError::from(format!("{label} must not be empty")));
    }
    if trimmed.len() > max_len {
        return Err(CommandError::from(format!(
            "{label} exceeds maximum length of {max_len} bytes"
        )));
    }
    Ok(trimmed.to_string())
}

fn lexical_clean_claim_path(raw: &str, label: &str) -> Result<Option<String>, CommandError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Ok(None);
    }
    let slash_norm = trimmed.replace('\\', "/");
    // Claims are repo-relative strings. Dropping empty segments would turn
    // `/etc/passwd` into a plausible `etc/passwd`, so an absolute or
    // drive-qualified path is refused instead of silently rewritten.
    let drive_qualified = {
        let b = slash_norm.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    };
    if slash_norm.starts_with('/') || drive_qualified {
        return Err(CommandError::from(format!(
            "{label} must be repo-relative, not absolute or drive-qualified"
        )));
    }
    let mut parts = Vec::new();
    for seg in slash_norm.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(CommandError::from(format!(
                "{label} must not contain '..' path traversal"
            )));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let cleaned = parts.join("/");
    if cleaned.len() > 512 {
        return Err(CommandError::from(format!(
            "{label} entry exceeds 512 bytes"
        )));
    }
    Ok(Some(cleaned))
}

/// Resolves intra-worktree symlinks along `rel` inside `canon_root`.
///
/// Two symlinked paths pointing at the same target file collapse to the same
/// canonical relative path so they collide cleanly on the radar; any symlink
/// (including a dangling one or an intermediate directory symlink) that escapes
/// `canon_root` or loops fails closed.
fn resolve_claim_path_in_root(
    rel: &str,
    label: &str,
    canon_root: &Path,
) -> Result<String, CommandError> {
    use std::collections::VecDeque;

    const MAX_SYMLINK_HOPS: usize = 40;
    let mut queue: VecDeque<String> = rel.split('/').map(str::to_string).collect();
    let mut cur = canon_root.to_path_buf();
    let mut hops = 0usize;
    let mut missing_tail = false;

    while let Some(seg) = queue.pop_front() {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if cur == canon_root {
                return Err(CommandError::from(format!(
                    "{label} entry '{rel}' escapes worktree root via symlink"
                )));
            }
            cur.pop();
            continue;
        }
        if missing_tail {
            cur.push(&seg);
            continue;
        }
        let candidate = cur.join(&seg);
        match std::fs::symlink_metadata(&candidate) {
            Ok(meta) if meta.file_type().is_symlink() => {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return Err(CommandError::from(format!(
                        "{label} entry '{rel}' exceeds symlink resolution limit"
                    )));
                }
                match std::fs::canonicalize(&candidate) {
                    Ok(resolved) => {
                        let Ok(inside) = resolved.strip_prefix(canon_root) else {
                            return Err(CommandError::from(format!(
                                "{label} entry '{rel}' resolves outside worktree root via symlink"
                            )));
                        };
                        cur = canon_root.join(inside);
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        let target = std::fs::read_link(&candidate).map_err(|e| {
                            CommandError::from(format!(
                                "{label} entry '{rel}' symlink could not be read: {e}"
                            ))
                        })?;
                        if target.is_absolute() {
                            let Ok(inside) = target.strip_prefix(canon_root) else {
                                return Err(CommandError::from(format!(
                                    "{label} entry '{rel}' symlink target escapes worktree root"
                                )));
                            };
                            cur = canon_root.to_path_buf();
                            let mut prepended = inside
                                .components()
                                .filter_map(|c| match c {
                                    std::path::Component::Normal(s) => {
                                        Some(s.to_string_lossy().into_owned())
                                    }
                                    _ => None,
                                })
                                .collect::<VecDeque<_>>();
                            prepended.extend(queue);
                            queue = prepended;
                        } else {
                            let mut prepended = VecDeque::new();
                            for comp in target.components() {
                                match comp {
                                    std::path::Component::CurDir => {}
                                    std::path::Component::ParentDir => {
                                        prepended.push_back("..".to_string());
                                    }
                                    std::path::Component::Normal(s) => {
                                        prepended.push_back(s.to_string_lossy().into_owned());
                                    }
                                    std::path::Component::RootDir
                                    | std::path::Component::Prefix(_) => {
                                        return Err(CommandError::from(format!(
                                            "{label} entry '{rel}' symlink target escapes worktree root"
                                        )));
                                    }
                                }
                            }
                            prepended.extend(queue);
                            queue = prepended;
                        }
                    }
                    Err(err) => {
                        return Err(CommandError::from(format!(
                            "{label} entry '{rel}' could not be resolved: {err}"
                        )));
                    }
                }
            }
            Ok(_) => {
                cur = candidate;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                missing_tail = true;
                cur = candidate;
            }
            Err(err) => {
                return Err(CommandError::from(format!(
                    "{label} entry '{rel}' could not be inspected: {err}"
                )));
            }
        }
    }

    let Ok(rel_resolved) = cur.strip_prefix(canon_root) else {
        return Err(CommandError::from(format!(
            "{label} entry '{rel}' resolves outside worktree root"
        )));
    };
    let normalized = rel_resolved
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    if normalized.len() > 512 {
        return Err(CommandError::from(format!(
            "{label} entry exceeds 512 bytes"
        )));
    }
    Ok(if normalized.is_empty() {
        rel.to_string()
    } else {
        normalized
    })
}

/// Lexically cleaned, repo-relative claim paths with no worktree to resolve
/// symlinks against (handoff offers and file claims named without a lane).
fn sanitize_claim_paths(items: &[String], label: &str) -> Result<Vec<String>, CommandError> {
    sanitize_claim_paths_in_root(items, label, None)
}

fn sanitize_claim_paths_in_root(
    items: &[String],
    label: &str,
    worktree_root: Option<&Path>,
) -> Result<Vec<String>, CommandError> {
    if items.len() > MAX_CLAIMED_ITEMS {
        return Err(CommandError::from(format!(
            "{label} exceeds maximum of {MAX_CLAIMED_ITEMS} items"
        )));
    }
    let canon_root = worktree_root
        .map(std::fs::canonicalize)
        .transpose()
        .map_err(|e| CommandError::from(format!("{label} worktree root unreadable: {e}")))?;
    let mut set = BTreeSet::new();
    for raw in items {
        let Some(cleaned) = lexical_clean_claim_path(raw, label)? else {
            continue;
        };
        let resolved = match canon_root.as_deref() {
            Some(root) => resolve_claim_path_in_root(&cleaned, label, root)?,
            None => cleaned,
        };
        set.insert(resolved);
    }
    Ok(set.into_iter().collect())
}

fn sanitize_claim_symbols(items: &[String], label: &str) -> Result<Vec<String>, CommandError> {
    if items.len() > MAX_CLAIMED_ITEMS {
        return Err(CommandError::from(format!(
            "{label} exceeds maximum of {MAX_CLAIMED_ITEMS} items"
        )));
    }
    let mut set = BTreeSet::new();
    for raw in items {
        let cleaned = raw.trim();
        if cleaned.is_empty() || cleaned.contains('\0') {
            continue;
        }
        if cleaned.len() > 512 {
            return Err(CommandError::from(format!(
                "{label} entry exceeds 512 bytes"
            )));
        }
        set.insert(cleaned.to_string());
    }
    Ok(set.into_iter().collect())
}

fn canonicalize_best_effort(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    crate::engine::process::canonicalize_plain(Path::new(trimmed))
        .map(|p| crate::engine::process::plain_path_text(&p.to_string_lossy()))
        .unwrap_or_else(|_| crate::engine::process::plain_path_text(trimmed))
}

fn uuid_suffix_if_canonical(token: &str) -> Option<String> {
    if crate::workbench::terminal_command::is_canonical_uuid(token) {
        return Some(token.to_ascii_lowercase());
    }
    token
        .split_once(':')
        .map(|(_, rest)| rest)
        .filter(|rest| crate::workbench::terminal_command::is_canonical_uuid(rest))
        .map(|rest| rest.to_ascii_lowercase())
}

fn find_peer_for_selector<'a>(peers: &'a [PeerRecord], selector: &str) -> Option<&'a PeerRecord> {
    let clean = selector.trim();
    if clean.is_empty() {
        return None;
    }
    let clean_uuid = uuid_suffix_if_canonical(clean);
    // The id a peer has now is asked first, so a record that only used to have it, or that
    // names it as its terminal, cannot stand in for the one it belongs to.
    peers.iter().find(|p| p.peer_id == clean).or_else(|| {
        peers.iter().find(|p| {
            answers_to_id(p, clean)
                || (clean_uuid.is_some()
                    && p.provider_session_id
                        .as_deref()
                        .map(|s| s.to_ascii_lowercase())
                        == clean_uuid)
        })
    })
}

/// What `peers.json` knows of a lane owner: the process (pid, start, identity as recorded,
/// one unit) and the session.
struct LaneOwnerFromPeer {
    pid: Option<u32>,
    start_ns: Option<u64>,
    identity: Option<String>,
    session_id: Option<String>,
}

/// Whether an end reason is one after which Claude Code starts another session in the same process.
fn goes_on_after(reason: &str) -> bool {
    matches!(reason, "clear" | "resume")
}

/// Whether the process `peer` records is seen in `peers` to hold more than one Claude Code session:
/// two are there at once, or it went on after one ended for good. One that starts its sessions as
/// direct children is recorded for all of them (see `ancestor_agent_identity`). The records alone
/// cannot tell that from a session whose end no hook could write.
fn process_holds_several_sessions(peers: &[PeerRecord], peer: &PeerRecord) -> bool {
    let beside = || {
        peers.iter().filter(|p| {
            canonical_provider(&p.provider) == "claude"
                && p.pid == peer.pid
                && p.proc_start_ns == peer.proc_start_ns
        })
    };
    let running: BTreeSet<&str> = beside()
        .filter(|p| p.turn_state != "exited")
        .filter_map(|p| p.provider_session_id.as_deref())
        .collect();
    running.len() > 1
        || beside().any(|p| {
            p.end_reason
                .as_deref()
                .is_some_and(|why| !goes_on_after(why))
        })
}

/// Whether the process of a Claude Code peer whose session has ended is known to run on as the same
/// agent: `/clear` and `/resume` end the session and start another there. After any other end, or
/// one nobody gave a reason for, the agent is gone, whatever its process does. So it is where the
/// process holds several sessions, as those of the other hosts do: which of them replaced this one
/// cannot be told. One that holds several and shows a single one passes for that one. `runs_one` is
/// whether Claude Code's registry shows that process itself running a session: then only that one
/// runs there, whatever the other records say.
fn outlives_its_session(
    peers: &[PeerRecord],
    peer: &PeerRecord,
    runs_one: bool,
    alive_probe: &dyn Fn(u32, u128) -> crate::workbench::process_birth::Liveness,
) -> bool {
    use crate::workbench::process_birth::{recorded_liveness, Liveness};
    peer.turn_state == "exited"
        && peer.end_reason.as_deref().is_some_and(goes_on_after)
        && canonical_provider(&peer.provider) == "claude"
        && (runs_one || !process_holds_several_sessions(peers, peer))
        && peer
            .pid
            .zip(peer.proc_start_ns)
            .is_some_and(|(pid, start_ns)| {
                matches!(
                    recorded_liveness(pid, start_ns, peer.proc_identity.as_deref(), alive_probe),
                    Liveness::Alive
                )
            })
}

/// Whether a peer is over: it said so, or its recorded process is gone. Asked under the bus lock,
/// where no scan may run, so an ended session is judged by the records alone.
fn peer_has_ended(peers: &[PeerRecord], peer: &PeerRecord) -> bool {
    if peer.turn_state == "exited" {
        let running_since = &crate::workbench::process_birth::running_since;
        return !outlives_its_session(peers, peer, false, running_since);
    }
    recorded_process_is_gone(peer)
}

fn recorded_process_is_gone(peer: &PeerRecord) -> bool {
    use crate::workbench::process_birth::{recorded_liveness, running_since, Liveness};
    peer.pid.is_some_and(|pid| match peer.proc_start_ns {
        Some(start_ns) => matches!(
            recorded_liveness(pid, start_ns, peer.proc_identity.as_deref(), &running_since),
            Liveness::Gone
        ),
        None => is_pid_dead(pid),
    })
}

/// The owner of new claims for `agent_id`. A name whose last holder has ended is as free as one
/// nobody registered: bound to that process, the claims would end before the next one starts.
fn resolve_lane_owner_from_peers(peers: &[PeerRecord], agent_id: &str) -> LaneOwnerFromPeer {
    let nobody = |session_id| LaneOwnerFromPeer {
        pid: None,
        start_ns: None,
        identity: None,
        session_id,
    };
    match find_peer_for_selector(peers, agent_id) {
        Some(peer) if peer_has_ended(peers, peer) => nobody(None),
        Some(peer) => LaneOwnerFromPeer {
            pid: peer.pid,
            start_ns: peer.proc_start_ns,
            identity: peer.proc_identity.clone(),
            session_id: peer.provider_session_id.clone(),
        },
        None => nobody(uuid_suffix_if_canonical(agent_id)),
    }
}

/// The creation identity a peer record keeps after `update`. pid, start and identity are one
/// observation: the previous identity survives only when the update leaves the process it
/// names untouched. An update that moves the pid or the start without supplying an identity
/// clears it, so a stale identity can never be paired with a different process (that would
/// read a live agent as gone).
fn merged_proc_identity(prev: &PeerRecord, update: &PeerUpsert) -> Option<String> {
    if let Some(identity) = update.proc_identity.clone() {
        return Some(identity);
    }
    let same_pid = update.pid.is_none() || update.pid == prev.pid;
    let same_start = update.proc_start_ns.is_none() || update.proc_start_ns == prev.proc_start_ns;
    (same_pid && same_start)
        .then(|| prev.proc_identity.clone())
        .flatten()
}

/// The owner process a lane claim records: an explicit pid wins, else the peer's. Start and
/// identity are bound with the pid they were observed for, never mixed across sources.
fn bind_lane_owner(
    owner_pid: Option<u32>,
    owner_proc_start_ns: Option<u64>,
    peer: &LaneOwnerFromPeer,
) -> (Option<u32>, Option<u64>, Option<String>) {
    match (owner_pid, owner_proc_start_ns) {
        // The caller named the pid and the start: no identity was observed for that pair.
        (Some(pid), Some(start)) => (Some(pid), Some(start), None),
        (Some(pid), None) => match crate::workbench::process_birth::stamp(pid) {
            Some(stamp) => (Some(pid), Some(stamp.start_ns), Some(stamp.identity)),
            None => (Some(pid), None, None),
        },
        (None, Some(start)) => (peer.pid, Some(start), None),
        (None, None) => (peer.pid, peer.start_ns, peer.identity.clone()),
    }
}

/// Registers or updates an agent lane's active worktree, sparse cone, and pre-edit
/// file/symbol claims inside `<git-common-dir>/gitpulse/lanes/claims.json`, returning
/// both the persisted claim record and any immediate claim overlaps involving `agent_id`.
pub fn register_or_update_lane_with_conflicts(
    repo_path: &str,
    agent_id: &str,
    branch: &str,
    worktree_path: Option<&str>,
    sparse_cone: &[String],
    claimed_files: &[String],
    claimed_symbols: &[String],
) -> Result<(AgentLaneClaim, Vec<ClaimConflict>), CommandError> {
    register_or_update_lane_with_owner(
        repo_path,
        agent_id,
        branch,
        worktree_path,
        sparse_cone,
        claimed_files,
        claimed_symbols,
        None,
        None,
        None,
    )
}

/// [`register_or_update_lane_with_conflicts`] with explicit per-file symbol claims.
#[allow(clippy::too_many_arguments)]
pub fn register_or_update_lane_with_file_symbols(
    repo_path: &str,
    agent_id: &str,
    branch: &str,
    worktree_path: Option<&str>,
    sparse_cone: &[String],
    claimed_files: &[String],
    claimed_symbols: &[String],
    file_symbols: &BTreeMap<String, Vec<String>>,
) -> Result<(AgentLaneClaim, Vec<ClaimConflict>), CommandError> {
    register_or_update_lane_with_owner_and_file_symbols(
        repo_path,
        agent_id,
        branch,
        worktree_path,
        sparse_cone,
        claimed_files,
        claimed_symbols,
        file_symbols,
        None,
        None,
        None,
    )
}

/// [`register_or_update_lane_with_conflicts`] with explicit owner process/session binding.
/// Any `None` owner fields fall back to `peers.json` when a matching peer record exists.
#[allow(clippy::too_many_arguments)]
pub fn register_or_update_lane_with_owner(
    repo_path: &str,
    agent_id: &str,
    branch: &str,
    worktree_path: Option<&str>,
    sparse_cone: &[String],
    claimed_files: &[String],
    claimed_symbols: &[String],
    owner_pid: Option<u32>,
    owner_proc_start_ns: Option<u64>,
    session_id: Option<&str>,
) -> Result<(AgentLaneClaim, Vec<ClaimConflict>), CommandError> {
    register_or_update_lane_with_owner_and_file_symbols(
        repo_path,
        agent_id,
        branch,
        worktree_path,
        sparse_cone,
        claimed_files,
        claimed_symbols,
        &BTreeMap::new(),
        owner_pid,
        owner_proc_start_ns,
        session_id,
    )
}

#[allow(clippy::too_many_arguments)]
fn register_or_update_lane_with_owner_and_file_symbols(
    repo_path: &str,
    agent_id: &str,
    branch: &str,
    worktree_path: Option<&str>,
    sparse_cone: &[String],
    claimed_files: &[String],
    claimed_symbols: &[String],
    file_symbols: &BTreeMap<String, Vec<String>>,
    owner_pid: Option<u32>,
    owner_proc_start_ns: Option<u64>,
    session_id: Option<&str>,
) -> Result<(AgentLaneClaim, Vec<ClaimConflict>), CommandError> {
    let agent = sanitize_token("agent_id", agent_id, 128)?;
    require_agent_sender(&agent)?;
    let branch_clean = sanitize_token("branch", branch, 256)?;
    let (repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let claim_root = worktree_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or(repo);
    let cone_clean = sanitize_claim_paths_in_root(sparse_cone, "sparse_cone", Some(&claim_root))?;
    let mut files_set: BTreeSet<String> =
        sanitize_claim_paths_in_root(claimed_files, "claimed_files", Some(&claim_root))?
            .into_iter()
            .collect();
    let mut symbols_set: BTreeSet<String> =
        sanitize_claim_symbols(claimed_symbols, "claimed_symbols")?
            .into_iter()
            .collect();
    let mut file_symbols_clean: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (raw_file, raw_syms) in file_symbols {
        let mut clean_paths = sanitize_claim_paths_in_root(
            std::slice::from_ref(raw_file),
            "file_symbols",
            Some(&claim_root),
        )?;
        let Some(clean_path) = clean_paths.pop() else {
            continue;
        };
        files_set.insert(clean_path.clone());
        let clean_syms = sanitize_claim_symbols(raw_syms, "file_symbols")?;
        if !clean_syms.is_empty() {
            symbols_set.extend(clean_syms.iter().cloned());
            let entry = file_symbols_clean.entry(clean_path).or_default();
            let merged: BTreeSet<String> = entry.drain(..).chain(clean_syms).collect();
            *entry = merged.into_iter().collect();
        }
    }
    let files_clean: Vec<String> = files_set.into_iter().collect();
    let symbols_clean: Vec<String> = symbols_set.into_iter().collect();
    if file_symbols_clean.is_empty() && files_clean.len() == 1 && !symbols_clean.is_empty() {
        file_symbols_clean.insert(files_clean[0].clone(), symbols_clean.clone());
    }
    let explicit_sid = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("session_id", s, 128))
        .transpose()?
        .map(|s| {
            if crate::workbench::terminal_command::is_canonical_uuid(&s) {
                s.to_ascii_lowercase()
            } else {
                s
            }
        });
    with_bus_lock(&lanes_dir, true, || {
        restack_hold::refuse_held(&lanes_dir, Some(&branch_clean), worktree_path)?;
        let claims_path = lanes_dir.join(CLAIMS_FILE);
        let mut state: ClaimsState = read_json_bounded(&claims_path, 4 * 1024 * 1024)?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let now = now_epoch_ms();
        state.lanes = filter_live_lanes_with_peers(
            std::mem::take(&mut state.lanes),
            &peers_state.peers,
            now,
            &resolve_live_sessions_for_lanes,
        );

        let peer_owner = resolve_lane_owner_from_peers(&peers_state.peers, &agent);
        let (bound_pid, bound_start, bound_identity) =
            bind_lane_owner(owner_pid, owner_proc_start_ns, &peer_owner);
        let bound_sid = explicit_sid.or(peer_owner.session_id);

        let record = AgentLaneClaim {
            agent_id: agent.clone(),
            branch: branch_clean,
            worktree_path: worktree_path
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            sparse_cone: cone_clean,
            claimed_files: files_clean,
            claimed_symbols: symbols_clean,
            file_symbols: file_symbols_clean,
            updated_at_ms: now,
            expires_at_ms: Some(now.saturating_add(LANE_CLAIM_TTL_MS)),
            owner_pid: bound_pid,
            owner_proc_start_ns: bound_start,
            owner_proc_identity: bound_identity,
            session_id: bound_sid,
            handed_over_files: Vec::new(),
            handed_over_symbols: Vec::new(),
        };

        if let Some(existing) = state.lanes.iter_mut().find(|l| l.agent_id == agent) {
            *existing = record.clone();
        } else {
            let max_active_lanes = crate::tool_config::fleet_limits().max_active_lanes;
            if state.lanes.len() >= max_active_lanes {
                return Err(CommandError::from(format!(
                    "parallel agent lane cap ({max_active_lanes}) reached; release finished lanes first"
                )));
            }
            state.lanes.push(record.clone());
        }
        state.lanes.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));

        let conflicts = compute_claim_conflicts(&state.lanes)
            .into_iter()
            .filter(|c| c.agent_a == agent || c.agent_b == agent)
            .collect();

        let bytes = extras::encode(&claims_path, STATE_FILE_CAP, &state, None)?;
        write_durable_atomic_0600(&claims_path, &bytes).map_err(|e| {
            CommandError::from(format!("cannot write {}: {e}", claims_path.display()))
        })?;

        Ok((record, conflicts))
    })
}

/// Registers or updates an agent lane's active worktree, sparse cone, and pre-edit
/// file/symbol claims inside `<git-common-dir>/gitpulse/lanes/claims.json`.
pub fn register_or_update_lane(
    repo_path: &str,
    agent_id: &str,
    branch: &str,
    worktree_path: Option<&str>,
    sparse_cone: &[String],
    claimed_files: &[String],
    claimed_symbols: &[String],
) -> Result<AgentLaneClaim, CommandError> {
    register_or_update_lane_with_conflicts(
        repo_path,
        agent_id,
        branch,
        worktree_path,
        sparse_cone,
        claimed_files,
        claimed_symbols,
    )
    .map(|(record, _)| record)
}

/// Removes an agent lane's claim record when its task completes or tears down.
pub fn release_lane(repo_path: &str, agent_id: &str) -> Result<bool, CommandError> {
    let agent = sanitize_token("agent_id", agent_id, 128)?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let (removed_target, pruned_ids) = with_bus_lock(&lanes_dir, false, || {
        let claims_path = lanes_dir.join(CLAIMS_FILE);
        if !claims_path.is_file() {
            return Ok((false, vec![agent.clone()]));
        }
        let mut state: ClaimsState = read_json_bounded(&claims_path, 4 * 1024 * 1024)?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        // A claim made before the peer was renamed is still the peer's to release.
        let former: Vec<String> = peers_state
            .peers
            .iter()
            .find(|p| p.peer_id == agent)
            .map(|p| p.former_ids.clone())
            .unwrap_or_default();
        let before_ids: Vec<String> = state.lanes.iter().map(|l| l.agent_id.clone()).collect();
        let before = state.lanes.len();
        state
            .lanes
            .retain(|l| l.agent_id != agent && !former.contains(&l.agent_id));
        let removed_target = state.lanes.len() != before;
        let after_target = state.lanes.len();
        state.lanes = filter_live_lanes_with_peers(
            std::mem::take(&mut state.lanes),
            &peers_state.peers,
            now_epoch_ms(),
            &resolve_live_sessions_for_lanes,
        );
        let compacted = state.lanes.len() != after_target;
        let kept_ids: HashSet<&str> = state.lanes.iter().map(|l| l.agent_id.as_str()).collect();
        let mut pruned: Vec<String> = before_ids
            .into_iter()
            .filter(|id| !kept_ids.contains(id.as_str()))
            .collect();
        if !pruned.iter().any(|id| id == &agent) {
            pruned.push(agent.clone());
        }
        if removed_target || compacted {
            let bytes = extras::encode(&claims_path, STATE_FILE_CAP, &state, None)?;
            write_durable_atomic_0600(&claims_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", claims_path.display()))
            })?;
        }
        Ok((removed_target, pruned))
    })?;
    prune_watchdog_lane_files(&lanes_dir, &pruned_ids);
    Ok(removed_target)
}

/// Releases any registered lane claims matching `worktree_path` or `branch`
/// during worktree removal / merge teardown so `MAX_ACTIVE_LANES` slots never leak.
pub(crate) fn release_lanes_matching(
    repo_path: &str,
    worktree_path: Option<&Path>,
    branch: Option<&str>,
) -> Result<usize, CommandError> {
    let branch_clean = branch.map(str::trim).filter(|b| !b.is_empty());
    let wt_candidates: Vec<PathBuf> = worktree_path
        .into_iter()
        .flat_map(|p| {
            let mut v = vec![p.to_path_buf()];
            if let Ok(canon) = fs::canonicalize(p) {
                if canon != p {
                    v.push(canon);
                }
            }
            v
        })
        .collect();
    if wt_candidates.is_empty() && branch_clean.is_none() {
        return Ok(0);
    }

    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let (removed, pruned_ids) = with_bus_lock(&lanes_dir, false, || {
        let claims_path = lanes_dir.join(CLAIMS_FILE);
        if !claims_path.is_file() {
            return Ok((0, Vec::new()));
        }
        let mut state: ClaimsState = read_json_bounded(&claims_path, 4 * 1024 * 1024)?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let before_ids: Vec<String> = state.lanes.iter().map(|l| l.agent_id.clone()).collect();
        let before = state.lanes.len();
        state.lanes.retain(|lane| {
            if let Some(target_branch) = branch_clean {
                if lane.branch == target_branch {
                    return false;
                }
            }
            if let Some(lw) = lane.worktree_path.as_deref() {
                let lw_path = Path::new(lw);
                let lw_canon = fs::canonicalize(lw_path).ok();
                for cand in &wt_candidates {
                    if lw_path == cand || lw_canon.as_deref() == Some(cand.as_path()) {
                        return false;
                    }
                }
            }
            true
        });
        let removed = before.saturating_sub(state.lanes.len());
        let after_match = state.lanes.len();
        state.lanes = filter_live_lanes_with_peers(
            std::mem::take(&mut state.lanes),
            &peers_state.peers,
            now_epoch_ms(),
            &resolve_live_sessions_for_lanes,
        );
        let compacted = state.lanes.len() != after_match;
        let kept_ids: HashSet<&str> = state.lanes.iter().map(|l| l.agent_id.as_str()).collect();
        let pruned: Vec<String> = before_ids
            .into_iter()
            .filter(|id| !kept_ids.contains(id.as_str()))
            .collect();
        if removed > 0 || compacted {
            let bytes = extras::encode(&claims_path, STATE_FILE_CAP, &state, None)?;
            write_durable_atomic_0600(&claims_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", claims_path.display()))
            })?;
        }
        Ok((removed, pruned))
    })?;
    prune_watchdog_lane_files(&lanes_dir, &pruned_ids);
    Ok(removed)
}

/// The lane bus of one repository, held for writing. Every write to it prunes
/// the claims of worktrees whose folder is gone, so whoever moves one holds the
/// bus from before the folder leaves until [`HeldLanes::follow`] is done.
pub(crate) struct HeldLanes<'a> {
    dir: &'a Path,
}

/// Runs `f` while nothing else writes the lane bus of `repo_path`.
pub(crate) fn with_lanes_held<T>(
    repo_path: &str,
    f: impl FnOnce(&HeldLanes<'_>) -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || f(&HeldLanes { dir: &lanes_dir }))
}

impl HeldLanes<'_> {
    /// Gives the claims, agents and handoffs of a moved worktree its new place.
    /// All three are tried; the first failure is returned.
    pub(crate) fn follow(&self, moved: &Relocated) -> Result<(), CommandError> {
        let claims = self.rewrite(CLAIMS_FILE, |state: &mut ClaimsState| {
            let mut changed = false;
            for path in state.lanes.iter_mut().flat_map(|l| &mut l.worktree_path) {
                changed |= moved.carry(path);
            }
            changed
        });
        let peers = self.rewrite(PEERS_FILE, |state: &mut PeersState| {
            let mut changed = false;
            for peer in &mut state.peers {
                changed |= moved.carry(&mut peer.worktree_path);
                for path in &mut peer.workspace_paths {
                    changed |= moved.carry(path);
                }
            }
            changed
        });
        let handoffs = self.rewrite(HANDOFFS_FILE, |state: &mut HandoffsState| {
            let mut changed = false;
            for path in state.handoffs.iter_mut().flat_map(|h| &mut h.worktree_path) {
                changed |= moved.carry(path);
            }
            changed
        });
        claims.and(peers).and(handoffs)
    }

    fn rewrite<S: for<'de> Deserialize<'de> + extras::BusState + Default>(
        &self,
        file: &str,
        change: impl FnOnce(&mut S) -> bool,
    ) -> Result<(), CommandError> {
        let path = self.dir.join(file);
        if !path.is_file() {
            return Ok(());
        }
        let mut state: S = read_json_bounded(&path, 4 * 1024 * 1024)?;
        if !change(&mut state) {
            return Ok(());
        }
        let bytes = extras::encode(&path, STATE_FILE_CAP, &state, None)?;
        write_durable_atomic_0600(&path, &bytes)
            .map_err(|e| CommandError::from(format!("cannot write {}: {e}", path.display())))
    }
}

/// Explicitly prunes expired, deleted-worktree, and dead-owner claims from `lanes/claims.json`,
/// returning the removed `agent_id`s.
pub fn expire_dead_owner_lanes(repo_path: &str) -> Result<Vec<String>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let removed = with_bus_lock(&lanes_dir, false, || {
        let claims_path = lanes_dir.join(CLAIMS_FILE);
        if !claims_path.is_file() {
            return Ok(Vec::new());
        }
        let state: ClaimsState = read_json_bounded(&claims_path, 4 * 1024 * 1024)?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let before_ids: Vec<String> = state.lanes.iter().map(|l| l.agent_id.clone()).collect();
        let filtered = filter_live_lanes_with_peers(
            state.lanes,
            &peers_state.peers,
            now_epoch_ms(),
            &resolve_live_sessions_for_lanes,
        );
        let kept_ids: HashSet<&str> = filtered.iter().map(|l| l.agent_id.as_str()).collect();
        let removed: Vec<String> = before_ids
            .into_iter()
            .filter(|id| !kept_ids.contains(id.as_str()))
            .collect();
        if !removed.is_empty() {
            let next_state = ClaimsState {
                version: AGENT_BUS_SCHEMA_VERSION,
                lanes: filtered,
            };
            let bytes = extras::encode(&claims_path, STATE_FILE_CAP, &next_state, None)?;
            write_durable_atomic_0600(&claims_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", claims_path.display()))
            })?;
        }
        Ok(removed)
    })?;
    prune_watchdog_lane_files(&lanes_dir, &removed);
    Ok(removed)
}

#[inline]
fn prune_watchdog_lane_files(lanes_dir: &Path, agent_ids: &[String]) {
    #[cfg(feature = "research-watchdog")]
    {
        watchdog::prune_lane_telemetry(lanes_dir, agent_ids);
    }
    #[cfg(not(feature = "research-watchdog"))]
    {
        let _ = (lanes_dir, agent_ids);
    }
}

fn is_lane_structurally_live_with_peers(lane: &AgentLaneClaim, peers: &[PeerRecord]) -> bool {
    if let Some(wt) = lane
        .worktree_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !Path::new(wt).is_dir() {
            return false;
        }
    }
    if let Some(pid) = lane.owner_pid {
        if let Some(start_ns) = lane.owner_proc_start_ns {
            if matches!(
                crate::workbench::process_birth::recorded_liveness(
                    pid,
                    start_ns,
                    lane.owner_proc_identity.as_deref(),
                    &crate::workbench::process_birth::running_since,
                ),
                crate::workbench::process_birth::Liveness::Gone
            ) {
                return false;
            }
        } else if is_pid_dead(pid) {
            return false;
        }
    } else if let Some(ref sid) = lane.session_id {
        if let Some(peer) = peers.iter().find(|p| {
            p.provider_session_id
                .as_deref()
                .is_some_and(|ps| ps.eq_ignore_ascii_case(sid))
        }) {
            if let (Some(pid), Some(start_ns)) = (peer.pid, peer.proc_start_ns) {
                if matches!(
                    crate::workbench::process_birth::recorded_liveness(
                        pid,
                        start_ns,
                        peer.proc_identity.as_deref(),
                        &crate::workbench::process_birth::running_since,
                    ),
                    crate::workbench::process_birth::Liveness::Gone
                ) {
                    return false;
                }
            }
        }
    }
    true
}

fn resolve_live_sessions_for_lanes(
    worktree_paths: &[String],
) -> (HashSet<String>, HashSet<String>) {
    if worktree_paths.is_empty() {
        return (HashSet::new(), HashSet::new());
    }
    let obs = crate::insights::live_sessions::observe();
    let facet = crate::insights::live_sessions::attribute(&obs, worktree_paths);
    let mut sids = HashSet::new();
    let mut wts = HashSet::new();
    for wt in facet.worktrees {
        if !wt.sessions.is_empty() {
            wts.insert(wt.path.clone());
            if let Ok(canon) = fs::canonicalize(&wt.path) {
                wts.insert(crate::engine::process::plain_path_text(
                    &canon.to_string_lossy(),
                ));
            }
            for s in wt.sessions {
                if let Some(sid) = s.session_id {
                    sids.insert(sid.to_ascii_lowercase());
                }
            }
        }
    }
    (sids, wts)
}

type LiveSessionResolver = dyn Fn(&[String]) -> (HashSet<String>, HashSet<String>);

fn filter_live_lanes_with_peers(
    lanes: Vec<AgentLaneClaim>,
    peers: &[PeerRecord],
    now_ms: u64,
    resolve_sessions: &LiveSessionResolver,
) -> Vec<AgentLaneClaim> {
    let mut live = Vec::new();
    let mut needs_session_check = Vec::new();
    let mut check_wts = BTreeSet::new();
    for lane in lanes {
        if !is_lane_structurally_live_with_peers(&lane, peers) {
            continue;
        }
        let effective_expires = lane
            .expires_at_ms
            .unwrap_or_else(|| lane.updated_at_ms.saturating_add(LANE_CLAIM_TTL_MS));
        if now_ms <= effective_expires {
            live.push(lane);
        } else {
            if let Some(wt) = lane
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                check_wts.insert(wt.to_string());
            }
            needs_session_check.push(lane);
        }
    }
    if !needs_session_check.is_empty() {
        let wt_list: Vec<String> = check_wts.into_iter().collect();
        let (live_sids, live_wts) = resolve_sessions(&wt_list);
        for lane in needs_session_check {
            let sid_live = lane
                .session_id
                .as_deref()
                .is_some_and(|s| live_sids.contains(&s.to_ascii_lowercase()));
            let wt_live = lane.worktree_path.as_deref().is_some_and(|w| {
                live_wts.contains(w)
                    || fs::canonicalize(w).ok().is_some_and(|c| {
                        live_wts.contains(&crate::engine::process::plain_path_text(
                            &c.to_string_lossy(),
                        ))
                    })
            });
            if sid_live || wt_live {
                live.push(lane);
            }
        }
    }
    live
}

/// Lists all registered parallel agent lanes in this repository family (raw persisted rows).
pub fn list_lanes(repo_path: &str) -> Result<Vec<AgentLaneClaim>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: ClaimsState = read_json_bounded(&lanes_dir.join(CLAIMS_FILE), 4 * 1024 * 1024)?;
        Ok(state.lanes)
    })
}

/// Pure read-only view of live parallel agent lanes, excluding expired, dead-PID, and
/// deleted-worktree claims without mutating `claims.json`.
pub fn list_live_lanes(repo_path: &str) -> Result<Vec<AgentLaneClaim>, CommandError> {
    list_live_lanes_at(repo_path, now_epoch_ms())
}

pub(crate) fn list_live_lanes_at(
    repo_path: &str,
    now_ms: u64,
) -> Result<Vec<AgentLaneClaim>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)?;
    let (lanes, peers) = with_bus_lock(&lanes_dir, false, || {
        let state: ClaimsState = read_json_bounded(&lanes_dir.join(CLAIMS_FILE), 4 * 1024 * 1024)?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        Ok((state.lanes, peers_state.peers))
    })?;
    Ok(filter_live_lanes_with_peers(
        lanes,
        &peers,
        now_ms,
        &resolve_live_sessions_for_lanes,
    ))
}

struct BusClaimTransferOutcome {
    from_worktree: Option<String>,
    to_worktree: String,
    from_holders: Vec<String>,
    to_session_id: Option<String>,
    from_lane_remaining: Option<AgentLaneClaim>,
    to_lane: AgentLaneClaim,
}

fn lane_matches_peer(
    lane: &AgentLaneClaim,
    peer_selector: &str,
    peer_record: Option<&PeerRecord>,
) -> bool {
    if lane.agent_id == peer_selector {
        return true;
    }
    if let Some(rec) = peer_record {
        if lane.agent_id == rec.peer_id || rec.former_ids.contains(&lane.agent_id) {
            return true;
        }
        if let (Some(lsid), Some(psid)) = (&lane.session_id, &rec.provider_session_id) {
            if lsid.eq_ignore_ascii_case(psid) {
                return true;
            }
        }
    }
    false
}

/// A claim transfer that was checked and not written yet.
struct PlannedClaimTransfer {
    claims_path: PathBuf,
    bytes: Vec<u8>,
    outcome: BusClaimTransferOutcome,
}

impl PlannedClaimTransfer {
    /// Moves the claims, inside the same `.bus.lock` the transfer was planned in.
    fn write(self) -> Result<BusClaimTransferOutcome, CommandError> {
        write_durable_atomic_0600(&self.claims_path, &self.bytes).map_err(|e| {
            CommandError::from(format!("cannot write {}: {e}", self.claims_path.display()))
        })?;
        Ok(self.outcome)
    }
}

/// The main checkout when `repo_path` is a linked worktree, which goes when its agent is done, else
/// `repo_path` itself. `lanes_dir` is in the Git directory that all worktrees share.
fn lasting_checkout(lanes_dir: &Path, repo_path: &str) -> String {
    let is_linked = Path::new(repo_path).join(".git").is_file();
    lanes_dir
        .ancestors()
        .nth(LANES_SUBDIR.split('/').count())
        .filter(|common| is_linked && common.file_name().is_some_and(|name| name == ".git"))
        .and_then(Path::parent)
        .filter(|main| main.is_dir())
        .map_or_else(
            || repo_path.to_string(),
            |main| crate::engine::process::plain_path_text(&main.to_string_lossy()),
        )
}

/// Step 1 of atomic claim transfer, executed strictly inside `.bus.lock`. Whatever can refuse it
/// has done so when this returns, and nothing is written before [`PlannedClaimTransfer::write`].
///
/// `repo_path` is the checkout of the caller: the receiver's, or that of the giver or the person.
/// `worktree_path` is where the files are to be worked on. With `moves_lane`, the receiver's lane
/// goes there with the claims it already has. Without, a lane that names a worktree stays there,
/// and any other lane of a running receiver goes where that one is registered: the path counts only
/// for a new lane of one that has no running process on record. Such a lane, or one that names no
/// worktree, can also go where the receiver accepts a handoff.
#[allow(clippy::too_many_arguments)]
fn plan_lanes_claims_transfer_locked(
    lanes_dir: &Path,
    repo_path: &str,
    repo_is_receivers: bool,
    from_peer: &str,
    to_peer: &str,
    files_clean: &[String],
    symbols_clean: &[String],
    worktree_path: Option<&str>,
    moves_lane: bool,
    now: u64,
) -> Result<PlannedClaimTransfer, CommandError> {
    let claims_path = lanes_dir.join(CLAIMS_FILE);
    let mut state: ClaimsState = read_json_bounded(&claims_path, 4 * 1024 * 1024)?;
    let peers_state: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
    state.lanes = filter_live_lanes_with_peers(
        std::mem::take(&mut state.lanes),
        &peers_state.peers,
        now,
        &resolve_live_sessions_for_lanes,
    );

    let from_record = find_peer_for_selector(&peers_state.peers, from_peer);
    let to_record = find_peer_for_selector(&peers_state.peers, to_peer);

    // A lane can match by its session alone, and an id that is no UUID may be a session of another
    // provider too: a lane under the id of such a peer, or one it had before, is that peer's.
    let had_id = |p: &PeerRecord, id: &String| p.former_ids.contains(id) || is_session_form(p, id);
    let is_anothers = |lane: &AgentLaneClaim, record: Option<&PeerRecord>| {
        record.is_some_and(|own| {
            let id = &lane.agent_id;
            let is_own = own.peer_id == *id || had_id(own, id);
            peers_state.peers.iter().any(|p| {
                (p.peer_id == *id || (!is_own && had_id(p, id)))
                    && p.peer_id != own.peer_id
                    && !own
                        .provider_session_id
                        .as_deref()
                        .is_some_and(|sid| is_session_of(p, &own.provider, sid))
            })
        })
    };

    let mut from_holders = vec![from_peer.to_string(), format!("lane:{from_peer}")];
    if let Some(sid) = uuid_suffix_if_canonical(from_peer) {
        from_holders.push(sid);
    }
    if let Some(rec) = from_record {
        from_holders.push(rec.peer_id.clone());
        from_holders.push(format!("lane:{}", rec.peer_id));
        for former in &rec.former_ids {
            from_holders.push(former.clone());
            from_holders.push(format!("lane:{former}"));
        }
        if let Some(ref sid) = rec.provider_session_id {
            from_holders.push(sid.clone());
        }
        if let Some(ref rid) = rec.run_id {
            from_holders.push(rid.clone());
        }
    }

    let mut from_wt = from_record
        .map(|r| r.worktree_path.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut from_lane_wts: Vec<String> = Vec::new();

    // A renamed peer can have a lane under each of its ids, and any of them may hold the items.
    let mut remaining: Vec<AgentLaneClaim> = Vec::new();
    state.lanes.retain_mut(|lane| {
        if !lane_matches_peer(lane, from_peer, from_record) || is_anothers(lane, from_record) {
            return true;
        }
        from_holders.push(lane.agent_id.clone());
        from_holders.push(format!("lane:{}", lane.agent_id));
        if let Some(ref sid) = lane.session_id {
            from_holders.push(sid.clone());
        }
        from_lane_wts.extend(
            lane.worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        );
        if from_wt.is_none() {
            from_wt = lane
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        let file_set: HashSet<&str> = files_clean.iter().map(String::as_str).collect();
        let sym_set: HashSet<&str> = symbols_clean.iter().map(String::as_str).collect();
        lane.claimed_files
            .retain(|f| !file_set.contains(f.as_str()));
        lane.claimed_symbols
            .retain(|s| !sym_set.contains(s.as_str()));
        lane.handed_over_files
            .retain(|f| !file_set.contains(f.as_str()));
        lane.handed_over_symbols
            .retain(|s| !sym_set.contains(s.as_str()));
        lane.updated_at_ms = now;
        let keeps = !(lane.claimed_files.is_empty()
            && lane.claimed_symbols.is_empty()
            && lane.sparse_cone.is_empty());
        if keeps {
            remaining.push(lane.clone());
        }
        keeps
    });
    // The answer has room for one: the lane under the id the peer has now, when that is left.
    let from_id = from_record.map_or(from_peer, |r| r.peer_id.as_str());
    let from_lane_remaining = remaining
        .iter()
        .find(|l| l.agent_id == from_id)
        .or_else(|| remaining.first())
        .cloned();

    let to_idx = state
        .lanes
        .iter()
        .position(|l| lane_matches_peer(l, to_peer, to_record) && !is_anothers(l, to_record));
    let existing_to_wt = to_idx
        .and_then(|i| state.lanes[i].worktree_path.clone())
        .filter(|s| !s.trim().is_empty());
    // One that is not there would drop the lane with its next reading, and every claim in it.
    let is_there = |s: &&str| !s.is_empty() && Path::new(s).is_dir();
    let given_wt = worktree_path
        .map(str::trim)
        .filter(is_there)
        .map(str::to_string);
    // The next agent under the name of one that has ended may work somewhere else.
    let registered_wt = |has_it: fn(&PeerRecord) -> bool| {
        to_record
            .filter(|r| has_it(r) && !peer_has_ended(&peers_state.peers, r))
            .map(|r| r.worktree_path.trim())
            .filter(is_there)
            .map(str::to_string)
    };
    // A record without a process may have been made by another agent, for a worker that is still to
    // come, and then it names the worktree of that agent. So the path says more than such a record.
    let process_wt = registered_wt(|r| r.pid.is_some());
    let recorded_wt = registered_wt(|_| true);
    // But not when it is one of the giver's own, which is no place that was chosen for the receiver,
    // and the recorded one is not.
    let is_givers = |worktree: &String| {
        let mut givers = from_wt.iter().chain(&from_lane_wts);
        givers.any(|own| same_worktree_path(own, worktree))
    };
    // The receiver of a handoff says where it works when it accepts, unless it repeats the checkout
    // that the offer came from.
    let accepted_in = repo_is_receivers.then(|| repo_path.trim().to_string());
    let best_of = |places: [Option<String>; 3]| {
        let mut places = places.into_iter().flatten();
        let first = places.next()?;
        if is_givers(&first) {
            places.find(|place| !is_givers(place)).or(Some(first))
        } else {
            Some(first)
        }
    };
    let is_moved = given_wt.as_ref().is_some_and(|given| {
        let is_same = |own: &String| same_worktree_path(own, given);
        moves_lane && !existing_to_wt.as_ref().is_some_and(is_same)
    });
    // A lane that names no worktree does not get this one, but the files go there all the same,
    // unless its agent is known to work somewhere else.
    let named_wt = given_wt.clone().filter(|given| !is_givers(given));
    let has_a_place = existing_to_wt.is_some() || process_wt.is_some();
    // Once the lease is over, a lane is kept only while its agent is seen in the worktree it names,
    // and one whose worktree is removed goes with it. So a running receiver's own worktree comes
    // before the giver's, and before none at all.
    let lane_wt = if moves_lane {
        given_wt.or(existing_to_wt)
    } else {
        existing_to_wt.or_else(|| process_wt.clone()).or_else(|| {
            let given_wt = given_wt.filter(|_| to_idx.is_none());
            best_of([given_wt, recorded_wt.clone(), accepted_in])
        })
    }
    .or(process_wt)
    .or(recorded_wt);
    // One that repeats the giver's checkout although the offer names another does not work there, and
    // its lane with all that it holds is not to go with that worktree.
    let is_repeated = !has_a_place && named_wt.is_some() && lane_wt.as_ref().is_some_and(is_givers);
    let to_wt = lane_wt
        .clone()
        .filter(|_| !is_repeated)
        .or(named_wt)
        .or_else(|| {
            to_record
                .map(|r| r.worktree_path.trim())
                .filter(is_there)
                .map(str::to_string)
        })
        .unwrap_or_else(|| lasting_checkout(lanes_dir, repo_path.trim()));
    let lane_wt = lane_wt.map(|own| match is_repeated {
        true => lasting_checkout(lanes_dir, &own),
        false => own,
    });

    let LaneOwnerFromPeer {
        pid: to_pid,
        start_ns: to_start,
        identity: to_identity,
        session_id: to_sid,
    } = resolve_lane_owner_from_peers(&peers_state.peers, to_peer);
    let to_agent_id = to_record
        .map(|r| r.peer_id.clone())
        .unwrap_or_else(|| to_peer.to_string());
    // A lane is released with the branch it names, so that is the one of the worktree it is in.
    let head = |worktree: &String| head_branch_from_metadata(Path::new(worktree));
    let to_branch = to_idx
        .filter(|_| !is_moved)
        .map(|i| state.lanes[i].branch.clone())
        // A record can have the branch of another checkout: hooks write it, and not the worktree.
        .or_else(|| head(&to_wt))
        .or_else(|| {
            to_record
                .filter(|r| same_worktree_path(&r.worktree_path, &to_wt))
                .and_then(|r| r.branch.clone())
        })
        .unwrap_or_else(|| "main".to_string());
    restack_hold::refuse_held(lanes_dir, Some(&to_branch), Some(&to_wt))?;
    if let Some(moved) = to_idx.filter(|_| is_moved) {
        restack_hold::refuse_held(lanes_dir, Some(&state.lanes[moved].branch), None)?;
    }

    let to_lane = if let Some(idx) = to_idx {
        let lane = &mut state.lanes[idx];
        let mut merged_files: BTreeSet<String> = lane.claimed_files.iter().cloned().collect();
        merged_files.extend(files_clean.iter().cloned());
        if merged_files.len() > MAX_CLAIMED_ITEMS {
            return Err(CommandError::from(format!(
                "claimed_files exceeds maximum of {MAX_CLAIMED_ITEMS} items for {to_agent_id}"
            )));
        }
        let mut merged_syms: BTreeSet<String> = lane.claimed_symbols.iter().cloned().collect();
        merged_syms.extend(symbols_clean.iter().cloned());
        if merged_syms.len() > MAX_CLAIMED_ITEMS {
            return Err(CommandError::from(format!(
                "claimed_symbols exceeds maximum of {MAX_CLAIMED_ITEMS} items for {to_agent_id}"
            )));
        }
        lane.claimed_files = merged_files.into_iter().collect();
        lane.claimed_symbols = merged_syms.into_iter().collect();
        for (handed, given) in [
            (&mut lane.handed_over_files, files_clean),
            (&mut lane.handed_over_symbols, symbols_clean),
        ] {
            handed.extend(given.iter().cloned());
            handed.sort();
            handed.dedup();
        }
        lane.worktree_path = lane_wt;
        lane.branch = to_branch;
        lane.updated_at_ms = now;
        lane.expires_at_ms = Some(now.saturating_add(LANE_CLAIM_TTL_MS));
        if lane.owner_pid.is_none() {
            lane.owner_pid = to_pid;
            lane.owner_proc_start_ns = to_start;
            lane.owner_proc_identity = to_identity.clone();
        }
        if lane.session_id.is_none() {
            lane.session_id = to_sid.clone();
        }
        lane.clone()
    } else {
        let max_active_lanes = crate::tool_config::fleet_limits().max_active_lanes;
        if state.lanes.len() >= max_active_lanes {
            return Err(CommandError::from(format!(
                "parallel agent lane cap ({max_active_lanes}) reached; release finished lanes first"
            )));
        }
        let lane = AgentLaneClaim {
            agent_id: to_agent_id,
            branch: to_branch,
            worktree_path: Some(to_wt.clone()),
            sparse_cone: Vec::new(),
            claimed_files: files_clean.to_vec(),
            claimed_symbols: symbols_clean.to_vec(),
            file_symbols: BTreeMap::new(),
            updated_at_ms: now,
            expires_at_ms: Some(now.saturating_add(LANE_CLAIM_TTL_MS)),
            owner_pid: to_pid,
            owner_proc_start_ns: to_start,
            owner_proc_identity: to_identity,
            session_id: to_sid.clone(),
            handed_over_files: files_clean.to_vec(),
            handed_over_symbols: symbols_clean.to_vec(),
        };
        state.lanes.push(lane.clone());
        lane
    };

    state.lanes.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
    let bytes = extras::encode(&claims_path, STATE_FILE_CAP, &state, None)?;
    Ok(PlannedClaimTransfer {
        claims_path,
        bytes,
        outcome: BusClaimTransferOutcome {
            from_worktree: from_wt,
            to_worktree: to_wt,
            from_holders,
            to_session_id: to_sid,
            from_lane_remaining,
            to_lane,
        },
    })
}

fn parse_porcelain_z_dirty_matches(porcelain_z: &str, files: &[String]) -> Vec<String> {
    let mut dirty = BTreeSet::new();
    let mut parts = porcelain_z.split('\0');
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let status_bytes = entry.as_bytes();
        let path_part = &entry[3..];
        if status_bytes[0] == b'R' || status_bytes[0] == b'C' {
            let _old = parts.next();
        }
        let rel = path_part.trim().replace('\\', "/");
        if rel.is_empty() {
            continue;
        }
        for target in files {
            if paths_overlap(&rel, target) {
                dirty.insert(rel.clone());
            }
        }
    }
    dirty.into_iter().collect()
}

/// The entries of `files` with uncommitted changes in `worktree_path`, or one
/// line saying that they could not be checked: a status that failed is not
/// "nothing changed".
fn check_dirty_files_in_worktree(worktree_path: &str, files: &[String]) -> Vec<String> {
    let wt = Path::new(worktree_path.trim());
    if !wt.is_dir() || files.is_empty() {
        return Vec::new();
    }
    let text = match crate::engine::gix_status::porcelain_v1_z(wt, None) {
        Ok(crate::engine::gix_status::GixStatus::Porcelain(s)) => s,
        Ok(crate::engine::gix_status::GixStatus::Fallback(_)) | Err(_) => {
            match crate::engine::git_cli::git_text_shared(wt, crate::engine::git_cli::STATUS_ARGV) {
                Ok(s) => s,
                Err(error) => {
                    return vec![format!(
                        "Uncommitted changes in {} could not be checked: {}",
                        wt.display(),
                        error.message()
                    )]
                }
            }
        }
    };
    parse_porcelain_z_dirty_matches(&text, files)
}

/// The part of a claim transfer that runs after the lanes are written: which of the files hold
/// uncommitted changes, and how many entries of the file-claims log moved.
fn finish_claim_transfer_unlocked(
    repo: &Path,
    bus_outcome: BusClaimTransferOutcome,
    files_clean: &[String],
    now: u64,
) -> (Vec<String>, Result<usize, CommandError>) {
    let dirty_files_warning = match bus_outcome.from_worktree.as_deref() {
        Some(from_wt)
            if !files_clean.is_empty()
                && canonicalize_best_effort(from_wt)
                    != canonicalize_best_effort(&bus_outcome.to_worktree) =>
        {
            check_dirty_files_in_worktree(from_wt, files_clean)
        }
        _ => Vec::new(),
    };
    let file_claims_updated = if files_clean.is_empty() {
        Ok(0)
    } else {
        crate::insights::claims::transfer_file_claims_with_holders(
            repo,
            &bus_outcome.from_holders,
            &bus_outcome.to_lane.agent_id,
            bus_outcome.to_session_id.as_deref(),
            Path::new(&bus_outcome.to_worktree),
            files_clean,
            now,
        )
        .map_err(CommandError::from)
    };
    (dirty_files_warning, file_claims_updated)
}

/// Atomically transfers `files` and `symbols` from `from_peer` to `to_peer` following
/// strict non-nested lock ordering:
/// 1. Under `.bus.lock`: update `lanes/claims.json`, then release `.bus.lock`.
/// 2. Check `gix_status` on transferred files in `from_peer.worktree_path` when
///    `from_peer.worktree_path != to_peer.worktree_path` to populate `dirty_files_warning`.
/// 3. Under `file-claims.jsonl` lock (never nested): revoke `from_peer`'s claims and
///    record `to_peer`'s `Declared` claims.
///
/// Only the person may move the receiver's lane to `worktree_path` (`moves_lane`): a lane whose
/// worktree is not there is dropped, with every claim in it.
pub fn transfer_claims_atomic(
    repo_path: &str,
    from_peer: &str,
    to_peer: &str,
    files: &[String],
    symbols: &[String],
    worktree_path: Option<&str>,
    moves_lane: bool,
) -> Result<ClaimTransferResult, CommandError> {
    let from_clean = sanitize_token("from_peer", from_peer, 128)?;
    let to_clean = sanitize_token("to_peer", to_peer, 128)?;
    require_agent_sender(&from_clean)?;
    require_agent_sender(&to_clean)?;
    if from_clean == to_clean {
        return Err(CommandError::from(
            "from_peer and to_peer must be distinct for claim transfer",
        ));
    }
    let files_clean = sanitize_claim_paths(files, "files")?;
    let symbols_clean = sanitize_claim_symbols(symbols, "symbols")?;
    if files_clean.is_empty() && symbols_clean.is_empty() {
        return Err(CommandError::from(
            "claim transfer requires at least one file or symbol",
        ));
    }

    let (repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let now = now_epoch_ms();
    // Step 1: acquire `.bus.lock`, update `lanes/claims.json`, and release `.bus.lock`.
    let bus_outcome = with_bus_lock(&lanes_dir, true, || {
        plan_lanes_claims_transfer_locked(
            &lanes_dir,
            repo_path,
            false,
            &from_clean,
            &to_clean,
            &files_clean,
            &symbols_clean,
            worktree_path,
            moves_lane,
            now,
        )?
        .write()
    })?;

    // Steps 2 & 3 (strictly outside `.bus.lock`): dirty-file check + `file-claims.jsonl`.
    let from_wt_out = bus_outcome.from_worktree.clone();
    let to_wt_out = Some(bus_outcome.to_worktree.clone());
    let from_remaining_out = bus_outcome.from_lane_remaining.clone();
    let to_lane_out = bus_outcome.to_lane.clone();
    let (dirty_files_warning, file_claims_updated) =
        finish_claim_transfer_unlocked(&repo, bus_outcome, &files_clean, now);
    let file_claims_updated = file_claims_updated?;

    Ok(ClaimTransferResult {
        ok: true,
        from_peer: from_clean,
        to_peer: to_lane_out.agent_id.clone(),
        transferred_files: files_clean,
        transferred_symbols: symbols_clean,
        from_worktree: from_wt_out,
        to_worktree: to_wt_out,
        dirty_files_warning,
        file_claims_updated,
        from_lane_remaining: from_remaining_out,
        to_lane: to_lane_out,
    })
}

/// Struct-input convenience wrapper around [`transfer_claims_atomic`], for the person: it moves the
/// receiver's lane.
pub fn execute_claim_transfer(
    req: ClaimTransferRequest,
) -> Result<ClaimTransferResult, CommandError> {
    transfer_claims_atomic(
        &req.repo_path,
        &req.from_peer,
        &req.to_peer,
        &req.files,
        &req.symbols,
        req.worktree_path.as_deref(),
        true,
    )
}

/// Returns `<git-common-dir>/gitpulse/lanes/messages.json` (ensuring `lanes/` exists
/// with private `0700` permissions when `create_dir` is true) so MCP waiters can watch
/// it via `notify`.
pub fn lanes_messages_path(repo_path: &str, create_dir: bool) -> Result<PathBuf, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    ensure_private_lanes_dir(&lanes_dir, create_dir)?;
    Ok(lanes_dir.join(MESSAGES_FILE))
}

/// Canonical bus sender identity reserved exclusively for GitPulse's in-process
/// Manvi system steward (`harness::steward`, [`MessageOrigin::SystemSteward`]).
pub const STEWARD_SENDER: &str = "manvi-steward";
/// Canonical bus thread key for Manvi system steward operational directives.
pub const STEWARD_THREAD_KEY: &str = "manvi-system-steward";
/// Canonical bus message kind for Manvi system steward operational directives.
pub const STEWARD_MESSAGE_KIND: &str = "system-advisory";

/// Who a bus message comes from, decided by the entry point that accepted it and never by
/// the sender name the caller supplied.
///
/// Only the app's own Tauri commands (a person using the UI) pass [`MessageOrigin::Person`],
/// and only the app's in-process steward (`harness::steward`) passes
/// [`MessageOrigin::SystemSteward`]. Every MCP tool, CLI and hook passes
/// [`MessageOrigin::Agent`], and only [`remote::import_packet`] passes
/// [`MessageOrigin::RemoteAgent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageOrigin {
    /// A person acting in the GitPulse UI. Hop 0, and exempt from the hop limit.
    Person,
    /// GitPulse's in-process Manvi system steward (`harness::steward`). Hop 0,
    /// and the only origin permitted to post under [`STEWARD_SENDER`] or
    /// [`STEWARD_MESSAGE_KIND`].
    SystemSteward,
    /// An agent, whatever name it gives itself. Hop at least 1, and the hop limit applies.
    Agent,
    /// An agent of another host, whose message came in a packet. An agent in every respect, and
    /// the only origin permitted to post under [`remote::REMOTE_PREFIX`].
    RemoteAgent,
}

impl MessageOrigin {
    /// The hop this origin may carry: a person's or system steward's message is hop 0,
    /// an agent's is never below 1.
    #[must_use]
    pub fn effective_hop(self, requested: u32) -> u32 {
        match self {
            Self::Person | Self::SystemSteward => 0,
            Self::Agent | Self::RemoteAgent => requested.max(1),
        }
    }
}

/// Sender names the UI uses for a person. An agent may not post under one, because the
/// receiving agent and the inbox view read them as "the person using GitPulse".
pub(crate) fn is_reserved_person_name(name: &str) -> bool {
    let name = name.trim();
    ["developer", "human", "human-dev", "user"]
        .iter()
        .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// Sender names reserved for GitPulse's Manvi system steward, including `prefix:id`
/// peer forms, so no untrusted agent can spoof a host-governor directive on the bus.
fn is_reserved_steward_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    let head = lower.split(':').next().unwrap_or(lower.as_str());
    matches!(
        head,
        "manvi-steward"
            | "system-steward"
            | "manvi-system-steward"
            | "gitpulse-steward"
            | "waylode-steward"
    )
}

/// The sender name GitPulse itself uses for notices it leaves in a mailbox (the overflow
/// notice). The mailbox trusts it, so `require_agent_sender` keeps agents from using it.
pub const GITPULSE_SENDER_NAME: &str = "gitpulse";

/// Sender of a delivery notice (`post_delivery_notice`): a peer-id form, so it is not caught by the
/// exact-name rule below, but reserved by [`require_agent_sender`] all the same.
pub const DELIVERY_NOTICE_SENDER: &str = "gitpulse:delivery";
/// Kind of a delivery notice. Reserved for [`post_delivery_notice`], and skipped when a thread's
/// hop and ceiling are derived, so a notice can never reset or lower what an agent has climbed.
pub const DELIVERY_NOTICE_KIND: &str = "delivery_expired";

/// The names the app itself sends under, in its present name and its former one: a recipient
/// reads both as the app, whichever a notice carries. Only the exact name is reserved, not
/// `waylode:<x>`, because peer ids may use that form; the exceptions are the delivery notice
/// senders.
fn is_reserved_gitpulse_name(name: &str) -> bool {
    let name = name.trim();
    [
        GITPULSE_SENDER_NAME,
        DELIVERY_NOTICE_SENDER,
        "waylode",
        "waylode:delivery",
    ]
    .iter()
    .any(|reserved| name.eq_ignore_ascii_case(reserved))
}

/// Message kinds reserved for [`MessageOrigin::SystemSteward`].
fn is_reserved_steward_kind(kind: &str) -> bool {
    let lower = kind.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "system-advisory" | "system_steward")
}

/// Thread keys reserved for [`MessageOrigin::SystemSteward`] so untrusted agents
/// cannot inject messages into or withdraw the system steward thread.
fn is_reserved_steward_thread_key(thread_key: &str) -> bool {
    let lower = thread_key.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "manvi-system-steward" | "system-steward")
}

/// Refuses a sender name reserved for a person or GitPulse's Manvi system steward.
/// Every agent entry point calls this before it acts on the name, and
/// [`post_peer_message`] calls it again for the posts it owns. A name with a hidden or control
/// character is refused first: the reader is shown the name without it, which may be one of
/// these or another agent's.
pub fn require_agent_sender(from_agent: &str) -> Result<(), CommandError> {
    if identity::has_unseen_character(from_agent) {
        return Err(CommandError::from(
            "from_agent must not contain hidden or control characters",
        ));
    }
    if is_reserved_person_name(from_agent) {
        return Err(CommandError::from(
            "from_agent is a name reserved for the person using GitPulse; an agent must send as its own peer id",
        ));
    }
    if is_reserved_steward_name(from_agent) {
        return Err(CommandError::from(
            "from_agent is reserved for GitPulse's Manvi system steward; an agent must send as its own peer id",
        ));
    }
    if is_reserved_gitpulse_name(from_agent) {
        return Err(CommandError::from(
            "from_agent is reserved for GitPulse itself; an agent must send as its own peer id",
        ));
    }
    if from_agent
        .trim()
        .to_ascii_lowercase()
        .starts_with(remote::REMOTE_PREFIX)
    {
        return Err(CommandError::from(
            "from_agent starts with 'remote:', which names an agent of another host; an agent must send as its own peer id",
        ));
    }
    Ok(())
}

/// A peer's role is a description ("developer", "reviewer"), never shown as a
/// sender, so the person's names stay usable; only the steward's are refused,
/// so no peer can present itself as the host governor.
pub fn require_role_not_steward(role: &str) -> Result<(), CommandError> {
    if identity::has_unseen_character(role) {
        return Err(CommandError::from(
            "role must not contain hidden or control characters",
        ));
    }
    if is_reserved_steward_name(role) {
        return Err(CommandError::from(
            "role is reserved for GitPulse's Manvi system steward",
        ));
    }
    Ok(())
}

/// Posts a bounded agent-to-agent coordination message with an optional thread key.
///
/// The post is flat: an agent's row is stored at hop 1 and is no turn of the conversation. It
/// takes the ceiling the thread already has, and never lowers what a later
/// [`post_peer_message`] derives from the thread.
#[allow(clippy::too_many_arguments)]
pub fn post_thread_message(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    thread_key: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
) -> Result<AgentBusMessage, CommandError> {
    post_message_locked(
        repo_path,
        origin,
        from_agent,
        to_agent,
        thread_key,
        kind,
        body,
        branch,
        None,
        None,
        1,
        DEFAULT_MAX_HOPS,
        false,
        false,
        MessageLabels::default(),
        None,
        None,
    )
}

/// Posts a bounded peer message with explicit `msg_id`, `hop`, and `max_hops`.
///
/// `origin` fixes the hop (see [`MessageOrigin::effective_hop`]), and an
/// [`MessageOrigin::Agent`] post is refused when `from_agent` is a name reserved for a person.
#[allow(clippy::too_many_arguments)]
pub fn post_peer_message(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    thread_key: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
    explicit_msg_id: Option<&str>,
    hop: u32,
    max_hops: u32,
) -> Result<AgentBusMessage, CommandError> {
    post_peer_message_in_reply_to(
        repo_path,
        origin,
        from_agent,
        to_agent,
        thread_key,
        kind,
        body,
        branch,
        explicit_msg_id,
        None,
        hop,
        max_hops,
    )
}

/// [`post_peer_message`] for a post that answers `in_reply_to` (a `msg_id`).
///
/// The bus owns the hop and the ceiling, derived under its lock so a concurrent post cannot read
/// a stale thread. An agent's stored hop is the largest of the explicit hop, one past the
/// highest retained row of `thread_key` since a person last wrote on it, one past the
/// `in_reply_to` row, and 1. The stored `max_hops` is the request (clamped to 1..=32) lowered to
/// the smallest ceiling any of those rows chose, so a reply can lower a thread's ceiling but
/// never raise it. Rows that are no turn of the conversation count for neither ([`ThreadHops`]). An exact retry still returns the
/// stored row unchanged. An `in_reply_to` that names no retained row is refused under the lock
/// (a row evicted after the caller read it must not silently restart the hop count).
#[allow(clippy::too_many_arguments)]
pub fn post_peer_message_in_reply_to(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    thread_key: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
    explicit_msg_id: Option<&str>,
    in_reply_to: Option<&str>,
    hop: u32,
    max_hops: u32,
) -> Result<AgentBusMessage, CommandError> {
    post_labelled_message(
        repo_path,
        origin,
        from_agent,
        to_agent,
        thread_key,
        kind,
        body,
        branch,
        explicit_msg_id,
        in_reply_to,
        hop,
        max_hops,
        MessageLabels::default(),
    )
}

/// [`post_peer_message_in_reply_to`] with the job the message is about and what its sender calls
/// itself. `from_agent` stays who sent it: the labels are shown beside it and never looked up,
/// and a retry of the same `msg_id` returns the stored row whatever labels it carries.
#[allow(clippy::too_many_arguments)]
pub fn post_labelled_message(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    thread_key: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
    explicit_msg_id: Option<&str>,
    in_reply_to: Option<&str>,
    hop: u32,
    max_hops: u32,
    labels: MessageLabels,
) -> Result<AgentBusMessage, CommandError> {
    post_message_with_brief(
        repo_path,
        origin,
        from_agent,
        to_agent,
        thread_key,
        kind,
        body,
        branch,
        explicit_msg_id,
        in_reply_to,
        hop,
        max_hops,
        labels,
        None,
        None,
    )
}

/// [`post_labelled_message`] with what the sender had changed, as this server read it, and what the
/// copies of one send have in common ([`AgentBusMessage::send_id`]).
#[allow(clippy::too_many_arguments)]
pub(crate) fn post_message_with_brief(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    thread_key: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
    explicit_msg_id: Option<&str>,
    in_reply_to: Option<&str>,
    hop: u32,
    max_hops: u32,
    labels: MessageLabels,
    change_brief: Option<ChangeBrief>,
    send_id: Option<&str>,
) -> Result<AgentBusMessage, CommandError> {
    post_message_locked(
        repo_path,
        origin,
        from_agent,
        to_agent,
        thread_key,
        kind,
        body,
        branch,
        explicit_msg_id,
        in_reply_to,
        hop,
        max_hops,
        true,
        false,
        labels,
        change_brief,
        send_id,
    )
}

/// Validates and prepares a bus message payload before acquiring `.bus.lock`.
#[derive(Clone)]
struct PreparedBusMessage {
    origin: MessageOrigin,
    from: String,
    to: Option<String>,
    t_key: Option<String>,
    msg_kind: String,
    trimmed_body: String,
    msg_branch: Option<String>,
    caller_msg_id: Option<String>,
    reply_to_id: Option<String>,
    hop: u32,
    effective_max_hops: u32,
    derive_hops: bool,
    labels: MessageLabels,
    /// Set after the checks here, like `remote`: the server or [`remote`] made it, not the caller.
    /// It is no part of what makes a retry the same message, because the checkout moves between
    /// two tries; the row keeps the first.
    change_brief: Option<ChangeBrief>,
    /// Set by [`remote::import_packet`] after the checks here.
    remote: Option<remote::RemoteOrigin>,
    /// [`AgentBusMessage::send_id`], set after the checks here. Only on a row with a thread.
    send_id: Option<String>,
    /// The asks the row ends, when [`asks`] has settled that. Else [`asks::closed_by`] says.
    closes: Option<Vec<u64>>,
}

/// Bytes of a message body as the file stores it: escaped, without its two quotes.
fn stored_body_len(body: &str) -> usize {
    serde_json::to_string(body).map_or(usize::MAX, |json| json.len() - 2)
}

#[allow(clippy::too_many_arguments)]
fn prepare_bus_message(
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    thread_key: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
    explicit_msg_id: Option<&str>,
    in_reply_to: Option<&str>,
    hop: u32,
    max_hops: u32,
    derive_hops: bool,
    system_notice: bool,
    labels: MessageLabels,
) -> Result<PreparedBusMessage, CommandError> {
    // Checked before the reserved names below compare them: a hidden character would let
    // "user\u{200b}" past every one and still be shown as "user".
    let from = identity_token("from_agent", from_agent, 128)?;
    let to = match to_agent.map(str::trim).filter(|s| !s.is_empty()) {
        Some(target) => Some(identity_token("to_agent", target, 128)?),
        None => None,
    };
    let t_key = match thread_key.map(str::trim).filter(|s| !s.is_empty()) {
        Some(k) => Some(identity_token("thread_key", k, 80)?),
        None => None,
    };
    let msg_kind = identity_token("kind", kind, 64)?;
    let labels = labels.checked()?;
    let from_agent_origin = matches!(origin, MessageOrigin::Agent | MessageOrigin::RemoteAgent);
    if from_agent_origin && !system_notice {
        if origin == MessageOrigin::Agent {
            require_agent_sender(&from)?;
        } else if !remote::is_remote_peer_id(&from) {
            return Err(CommandError::from(
                "RemoteAgent origin requires a from_agent that names an agent of another host",
            ));
        }
        if is_reserved_steward_kind(&msg_kind) {
            return Err(CommandError::from(
                "kind is reserved for GitPulse's Manvi system steward",
            ));
        }
        if msg_kind.eq_ignore_ascii_case(DELIVERY_NOTICE_KIND) {
            return Err(CommandError::from(
                "kind is reserved for GitPulse's delivery notices",
            ));
        }
        if let Some(tk) = t_key.as_deref() {
            if is_reserved_steward_thread_key(tk) {
                return Err(CommandError::from(
                    "thread_key is reserved for GitPulse's Manvi system steward",
                ));
            }
        }
    }
    let hop = origin.effective_hop(hop);
    if origin == MessageOrigin::SystemSteward && from != STEWARD_SENDER {
        return Err(CommandError::from(format!(
            "SystemSteward origin requires from_agent = '{STEWARD_SENDER}'"
        )));
    }
    if origin == MessageOrigin::SystemSteward && msg_kind != STEWARD_MESSAGE_KIND {
        return Err(CommandError::from(format!(
            "SystemSteward origin requires kind = '{STEWARD_MESSAGE_KIND}'"
        )));
    }
    let normalized_body = crate::agent_mailbox::normalize_crlf(body);
    let trimmed_body = normalized_body.trim();
    if trimmed_body.is_empty() || trimmed_body.contains('\0') {
        return Err(CommandError::from("message body must not be empty"));
    }
    if crate::agent_mailbox::has_disallowed_control(trimmed_body) {
        return Err(CommandError::from(
            "message body cannot contain control characters other than line breaks and tabs",
        ));
    }
    // The file stores the body JSON-escaped (a quote or backslash is two bytes), so the cap
    // counts the stored form: counting raw bytes let a quote-heavy body double its footprint.
    let stored_len = stored_body_len(trimmed_body);
    if stored_len > MAX_MESSAGE_BODY_BYTES {
        return Err(CommandError::from(format!(
            "message body exceeds maximum of {MAX_MESSAGE_BODY_BYTES} bytes: {} bytes raw, {stored_len} bytes as stored (JSON-escaped)",
            trimmed_body.len()
        )));
    }
    // Git allows hidden characters in a branch name. The branch is a note beside the message, so
    // one that a reader could not see in full is left out rather than failing the message.
    let msg_branch = match branch
        .map(str::trim)
        .filter(|s| !s.is_empty() && !identity::has_unseen_character(s))
    {
        Some(b) => Some(sanitize_token("branch", b, 256)?),
        None => None,
    };
    let caller_msg_id = match explicit_msg_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            if !crate::agent_mailbox::valid_request_id(id) {
                return Err(CommandError::from(
                    "msg_id must be 1 to 64 ASCII letters, digits, '-' or '_'",
                ));
            }
            // An imported message's receipt is looked up by its id, so no other row may have one
            // that reads like it.
            if origin != MessageOrigin::RemoteAgent && id.starts_with(remote::LOCAL_ID_PREFIX) {
                return Err(CommandError::from(
                    "msg_id starts with 'rmt-', which names a message from another host; choose another id",
                ));
            }
            Some(id.to_string())
        }
        None => None,
    };
    let effective_max_hops = max_hops.clamp(1, 32);
    let reply_to_id = match in_reply_to.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            if !crate::agent_mailbox::valid_request_id(id) {
                return Err(CommandError::from(
                    "in_reply_to must be 1 to 64 ASCII letters, digits, '-' or '_'",
                ));
            }
            Some(id.to_string())
        }
        None => None,
    };
    Ok(PreparedBusMessage {
        origin,
        from,
        to,
        t_key,
        msg_kind,
        trimmed_body: trimmed_body.to_string(),
        msg_branch,
        caller_msg_id,
        reply_to_id,
        hop,
        effective_max_hops,
        derive_hops,
        labels,
        change_brief: None,
        remote: None,
        send_id: None,
        closes: None,
    })
}

/// Where a thread stands on the hop climb, read from its retained rows in seq order.
///
/// A delivery notice is no turn of the conversation and counts for nothing. A handoff's own updates
/// are posted flat and the state machine bounds them, so together they take one hop at the most and
/// leave the rest to its result. An agent may also send that kind as an ordinary message; those
/// climb from each other as any other turn does. A flat post ([`post_thread_message`]) is stored at
/// hop 1 beside rows that have climbed past it; it cannot take the thread back, and its ceiling is
/// a default nobody chose, so it lowers nothing either.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ThreadHops {
    /// Highest hop since a person last wrote on the thread. A person's message starts the climb
    /// again; nothing an agent posts does.
    highest: u32,
    /// Smallest ceiling a turn of the thread chose, when any did.
    ceiling: Option<u32>,
}

impl ThreadHops {
    fn of<'a>(rows: impl Iterator<Item = &'a AgentBusMessage>) -> Self {
        let mut at = Self::default();
        for row in rows {
            if row.kind == DELIVERY_NOTICE_KIND {
                continue;
            }
            let hop = row.hop.unwrap_or(0);
            // Nothing on a flat update says whether the state machine or an agent wrote it.
            if row.kind == crate::engine::handoff::HANDOFF_UPDATE_KIND && hop <= 1 {
                at.highest = at.highest.max(hop);
                // The state machine states the thread's ceiling or the default, so one below the
                // default was chosen on this thread.
                let chosen = |max: &u32| hop == 1 && *max < DEFAULT_MAX_HOPS;
                if let Some(max) = row.max_hops.filter(chosen) {
                    at.lower_ceiling(max);
                }
                continue;
            }
            if row.hop == Some(0) {
                // The steward's directives are hop 0 too, and are nobody's turn.
                if row.from_agent != STEWARD_SENDER {
                    at.highest = 0;
                }
                continue;
            }
            // Every derived row is past the ones before it, so hop 1 here was posted flat.
            let flat = hop <= 1 && at.highest >= 1;
            at.highest = at.highest.max(hop);
            if let Some(max) = row.max_hops.filter(|_| !flat) {
                at.lower_ceiling(max);
            }
        }
        at
    }

    fn lower_ceiling(&mut self, max: u32) {
        self.ceiling = Some(self.ceiling.map_or(max, |c| c.min(max)).max(1));
    }
}

/// What every refusal of a `msg_id` that is taken by another message says. It never succeeds on a
/// retry.
pub(crate) const ANOTHER_PAYLOAD: &str = "already exists with a different payload";

/// Appends a [`PreparedBusMessage`] to `messages.json` under an already-held `.bus.lock`.
fn append_bus_message_in_lock(
    lanes_dir: &Path,
    prepared: PreparedBusMessage,
) -> Result<AgentBusMessage, CommandError> {
    let messages_path = lanes_dir.join(MESSAGES_FILE);
    let mut state = load_messages_for_write(lanes_dir, &messages_path)?;

    if let Some(ref want_id) = prepared.caller_msg_id {
        if let Some(existing) = state
            .messages
            .iter()
            .find(|m| m.msg_id.as_deref() == Some(want_id.as_str()))
        {
            // A retry is the same message only when every field that routes or threads it
            // matches. A reused id aimed at another recipient, kind or thread would otherwise
            // be reported as the first message while the caller believes it went elsewhere.
            let mut differs: Vec<&str> = Vec::new();
            if existing.body != prepared.trimmed_body {
                differs.push("body");
            }
            // Earlier builds stored the role or callsign a sender gave, and no labels beside it.
            // The same sender's retry now carries its peer id.
            let labels = &prepared.labels;
            let same_sender = existing.from_agent == prepared.from
                || (existing.from_callsign.is_none()
                    && existing.from_role.is_none()
                    && [&labels.from_role, &labels.from_callsign]
                        .iter()
                        .any(|name| name.as_deref() == Some(existing.from_agent.as_str())));
            if !same_sender {
                differs.push("from_agent");
            }
            if existing.to_agent != prepared.to {
                differs.push("to_agent");
            }
            if existing.kind != prepared.msg_kind {
                differs.push("kind");
            }
            if existing.thread_key != prepared.t_key {
                differs.push("thread_key");
            }
            if differs.is_empty() {
                return Ok(existing.clone());
            }
            return Err(CommandError::from(format!(
                "msg_id '{want_id}' {ANOTHER_PAYLOAD} (mismatched: {})",
                differs.join(", ")
            )));
        }
    }

    if let Some(ref want_id) = prepared.caller_msg_id {
        if let Some(legacy) = state
            .messages
            .iter()
            .find(|m| m.msg_id.is_none() && *want_id == format!("msg-{}", m.seq))
        {
            return Err(CommandError::from(format!(
                "msg_id '{want_id}' is the effective id of a retained legacy message (seq {}); \
                 reusing it would make acknowledgements and lookups ambiguous, so choose another id",
                legacy.seq
            )));
        }
    }

    // The copies this send, or an earlier try of it, has on the thread.
    let copies: Vec<&AgentBusMessage> = state
        .messages
        .iter()
        .filter(|m| {
            asks::one_send(m.send_id.as_deref(), prepared.send_id.as_deref())
                && m.from_agent == prepared.from
                && m.thread_key == prepared.t_key
                && m.kind == prepared.msg_kind
        })
        .collect();
    if prepared.msg_kind == "ask" {
        // A repeated send may name other agents each time.
        let copies = copies.len();
        if copies >= MAX_FANOUT_TARGETS {
            return Err(CommandError::from(format!(
                "too_many_targets: this ask already went to {copies} agents, the most one send may reach; send another with a new msg_id"
            )));
        }
    }
    // A copy stored after its ask has ended would open the ask again, and nobody would end it.
    if let Some(key) = prepared
        .t_key
        .as_ref()
        .filter(|_| prepared.msg_kind == "ask" && !copies.is_empty())
    {
        let open = asks::open_asks(state.messages.iter().filter(|m| thread_of(m) == *key));
        if !copies
            .iter()
            .all(|copy| open.iter().any(|ask| ask.seq == copy.seq))
        {
            return Err(CommandError::from(format!(
                "ask_ended: the ask on thread '{key}' was answered, withdrawn or replaced before this copy was stored, so it was not sent; to ask again, send it with a new msg_id"
            )));
        }
    }
    // One send is one turn, however many it reaches: each copy after the first takes its hop.
    let turn = copies
        .iter()
        .find(|m| m.send_id == prepared.send_id)
        .and_then(|m| Some((m.hop?, m.max_hops?)));

    // The hop and the ceiling come from the rows as they are now, under the lock.
    let mut hop_floor = 0u32;
    let mut ceiling = prepared.effective_max_hops;
    if let Some(id) = prepared
        .reply_to_id
        .as_deref()
        .filter(|_| prepared.derive_hops)
    {
        // Checked here, under the lock: a row evicted since the caller looked it up would
        // otherwise be skipped silently and the reply would restart the hop count at 1. Another
        // host cannot know what this bus still holds; its message carries the count itself.
        let row = message_index_by_id(&state.messages, id).map(|idx| &state.messages[idx]);
        if row.is_none() && prepared.origin != MessageOrigin::RemoteAgent {
            return Err(CommandError::from(format!(
                "in_reply_to '{id}' names no message on the bus; it may have been evicted, so send without in_reply_to or name a retained msg_id"
            )));
        }
        if let Some(row) = row {
            hop_floor = row.hop.unwrap_or(0).saturating_add(1);
            // A person's or the steward's row is hop 0 and carries a default ceiling nobody chose.
            if let Some(row_max) = row.max_hops.filter(|_| row.hop != Some(0)) {
                ceiling = ceiling.min(row_max.max(1));
            }
        }
    }
    if let Some(tk) = prepared.t_key.as_ref() {
        let thread = ThreadHops::of(state.messages.iter().filter(|m| thread_of(m) == *tk));
        if prepared.derive_hops {
            hop_floor = hop_floor.max(thread.highest.saturating_add(1));
            ceiling = ceiling.min(thread.ceiling.unwrap_or(ceiling));
        } else if prepared.origin == MessageOrigin::Agent {
            // A flat post states the ceiling the thread has, so that it reads the same after
            // the rows that chose it are gone.
            ceiling = thread.ceiling.unwrap_or(ceiling);
        }
    }
    let stored_hop = match prepared.origin {
        MessageOrigin::Agent | MessageOrigin::RemoteAgent => prepared.hop.max(hop_floor).max(1),
        MessageOrigin::Person | MessageOrigin::SystemSteward => prepared.hop,
    };
    let (stored_hop, ceiling) = turn.unwrap_or((stored_hop, ceiling));

    let ends_or_opens = prepared.msg_kind == "ask" || closes_open_ask(&prepared.msg_kind);
    let thread_key = prepared.t_key.as_deref().filter(|_| ends_or_opens);
    let closes = prepared.closes.clone().or_else(|| {
        let key = thread_key?;
        // Without the registry a name is only itself.
        let peers: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP).unwrap_or_default();
        let rows = state.messages.iter().filter(|m| thread_of(m) == key);
        asks::closed_by(rows, &peers.peers, &prepared)
    });

    let seq = state.next_seq.saturating_add(1);
    if seq > MAX_JSON_SAFE_SEQ {
        return Err(CommandError::from(format!(
            "the message sequence in {} is exhausted (it would pass {MAX_JSON_SAFE_SEQ}, the largest integer readers keep exactly); move messages.json aside by hand to start a fresh bus",
            messages_path.display()
        )));
    }
    state.next_seq = seq;
    let created_at_ms = now_epoch_ms();
    let msg_id = prepared
        .caller_msg_id
        .unwrap_or_else(|| format!("msg-{seq}-{created_at_ms}"));

    let msg = AgentBusMessage {
        seq,
        from_agent: prepared.from,
        to_agent: prepared.to,
        kind: prepared.msg_kind,
        body: prepared.trimmed_body,
        branch: prepared.msg_branch,
        created_at_ms,
        thread_key: prepared.t_key,
        msg_id: Some(msg_id),
        read_by: Vec::new(),
        hop: Some(stored_hop),
        // Another host's ceiling is not a choice made here, so the row states none: a reply is
        // held to its sender's own, and no packet can lower it.
        max_hops: (prepared.origin != MessageOrigin::RemoteAgent).then_some(ceiling),
        job_id: prepared.labels.job_id,
        from_role: prepared.labels.from_role,
        from_callsign: prepared.labels.from_callsign,
        change_brief: prepared.change_brief,
        remote: prepared.remote,
        closes,
        send_id: prepared.send_id,
    };
    state.messages.push(msg.clone());
    let bytes = compact_messages_for_write(&mut state, &messages_path, Some(seq))?;
    let bytes = with_carried_fields(&state, &messages_path, bytes);
    devmap_query::write_atomic(&messages_path, &bytes).map_err(|e| {
        CommandError::from(format!("cannot write {}: {e}", messages_path.display()))
    })?;

    Ok(msg)
}

/// The one writer behind [`post_thread_message`] and [`post_peer_message_in_reply_to`].
/// `derive_hops` is the `gitpulse_agent_send` rule (see [`post_peer_message_in_reply_to`]);
/// without it the row is flat: the stored hop is the caller's, and the ceiling the thread's.
#[allow(clippy::too_many_arguments)]
fn post_message_locked(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    thread_key: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
    explicit_msg_id: Option<&str>,
    in_reply_to: Option<&str>,
    hop: u32,
    max_hops: u32,
    derive_hops: bool,
    system_notice: bool,
    labels: MessageLabels,
    change_brief: Option<ChangeBrief>,
    send_id: Option<&str>,
) -> Result<AgentBusMessage, CommandError> {
    let mut prepared = prepare_bus_message(
        origin,
        from_agent,
        to_agent,
        thread_key,
        kind,
        body,
        branch,
        explicit_msg_id,
        in_reply_to,
        hop,
        max_hops,
        derive_hops,
        system_notice,
        labels,
    )?;
    prepared.change_brief = change_brief;
    prepared.send_id = send_id
        .filter(|_| prepared.t_key.is_some())
        .map(str::to_string);

    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        append_bus_message_in_lock(&lanes_dir, prepared)
    })
    .inspect(|stored| show_in_app_inbox(&lanes_dir, stored))
}

/// Adds a stored row to the app's own inbox: an ask opens an entry, and what ends the last ask of
/// a thread removes it. Call it after the bus lock is released.
fn show_in_app_inbox(lanes_dir: &Path, persisted: &AgentBusMessage) {
    #[cfg(all(not(test), feature = "gui"))]
    crate::workbench::notifications::sync_graft_inbox_message(
        persisted,
        asks::still_waiting(lanes_dir, persisted)
            .as_ref()
            .map(|(ask, ended_newer)| (ask, *ended_newer)),
    );
    #[cfg(any(test, not(feature = "gui")))]
    let _ = (lanes_dir, persisted);
}

/// Reads `messages.json` for a path that cannot repair it. An over-cap or corrupt file is
/// refused, and the error says the next write (a post or an acknowledgement) moves it aside.
fn read_messages_readonly(path: &Path) -> Result<MessagesState, CommandError> {
    read_json_bounded_hint(
        path,
        MESSAGES_FILE_CAP,
        "; the next write repairs it (a post, or an acknowledgement that names a message): it moves it aside as messages.json.oversized-<unix> or messages.json.corrupt-<unix> (the two newest are kept, so up to twice the old file's size stays on disk) and starts a fresh bus whose seq continues above the old one, but the unread messages in the old file are not carried over. A read is not a write: send one waylode_agent_send without thread_key or in_reply_to to a registered peer in this repository",
        "; it was written by a different Waylode version and no write will repair it. Upgrade or reinstall the Waylode binaries so every one on this machine is the same version, or move messages.json aside by hand (its unread messages are lost)",
    )
}

/// How much of the head of `messages.json` is read to recover `next_seq` from a file that
/// cannot be loaded.
const MESSAGES_SEQ_PROBE_BYTES: usize = 4096;
/// Most `messages.json.oversized-*` / `messages.json.corrupt-*` files left beside the bus.
const MESSAGES_ASIDE_KEEP: usize = 2;
const MESSAGES_REPAIR_TMP_PREFIX: &str = "messages.json.repair-";
const MESSAGES_ASIDE_PREFIXES: [&str; 2] = ["messages.json.oversized-", "messages.json.corrupt-"];

/// Largest seq the bus issues: 2^53 - 1, the largest integer JSON readers keep exactly.
const MAX_JSON_SAFE_SEQ: u64 = (1 << 53) - 1;
/// Headroom left under [`MAX_JSON_SAFE_SEQ`] when a seq is recovered from a damaged file, so the
/// fresh bus can still issue about a million messages.
const SEQ_RECOVERY_CEILING: u64 = MAX_JSON_SAFE_SEQ - (1 << 20);

/// The end of the JSON string that `text` starts with, past its closing quote.
fn json_string_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut at = 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'"' => return Some(at + 1),
            _ => at += 1,
        }
    }
    None
}

/// `next_seq` from the head of a `messages.json` that cannot be parsed, or `None`. The scalar
/// fields before the first list or object are read, in whatever order the writer had them: this
/// build writes `version` first. The search stops there, because a message body further on can
/// contain the same words. A number cut off by the end of the probe is not trusted.
fn prefix_next_seq(head: &[u8]) -> Option<u64> {
    let text = String::from_utf8_lossy(head);
    let mut rest = text.trim_start().strip_prefix('{')?.trim_start();
    loop {
        let end = json_string_end(rest)?;
        let name = &rest[..end];
        rest = rest[end..].trim_start().strip_prefix(':')?.trim_start();
        if name == "\"next_seq\"" {
            break;
        }
        let end = match rest.as_bytes().first()? {
            b'[' | b'{' => return None,
            b'"' => json_string_end(rest)?,
            _ => rest.find([',', '}'])?,
        };
        rest = rest[end..].trim_start().strip_prefix(',')?.trim_start();
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 || digits == rest.len() {
        return None;
    }
    // Clamped to the largest integer a JSON reader keeps exactly; a longer run of digits is a
    // number too big for u64, which is clamped the same way.
    Some(
        rest[..digits]
            .parse()
            .map_or(SEQ_RECOVERY_CEILING, |n: u64| n.min(SEQ_RECOVERY_CEILING)),
    )
}

/// The aside files among `entries`, each keyed by (unix seconds, collision counter). Names are
/// matched before the scan is bounded, so a directory full of other files cannot hide them.
fn messages_asides(entries: fs::ReadDir) -> Vec<((u64, u64), PathBuf)> {
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rest = MESSAGES_ASIDE_PREFIXES
                .iter()
                .find_map(|prefix| name.strip_prefix(prefix))?;
            let (secs, k) = rest.split_once('.').unwrap_or((rest, "0"));
            Some(((secs.parse().ok()?, k.parse().ok()?), entry.path()))
        })
        .take(4096)
        .collect()
}

/// The fresh bus that replaces an unusable one: nothing seen so far can be issued again.
fn fresh_messages_state(prior_next_seq: Option<u64>) -> MessagesState {
    let next_seq = prior_next_seq.unwrap_or(0).max(now_epoch_ms());
    MessagesState {
        version: AGENT_BUS_SCHEMA_VERSION,
        next_seq,
        dropped_before_seq: next_seq.saturating_add(1),
        messages: Vec::new(),
    }
}

/// Removes the oldest aside files beyond [`MESSAGES_ASIDE_KEEP`]. Best effort: a file that
/// cannot be removed stays and is tried again at the next repair.
fn prune_messages_aside(lanes_dir: &Path) {
    let Ok(entries) = fs::read_dir(lanes_dir) else {
        return;
    };
    let mut asides = messages_asides(entries);
    asides.sort();
    let excess = asides.len().saturating_sub(MESSAGES_ASIDE_KEEP);
    for (_, path) in asides.into_iter().take(excess) {
        let _ = fs::remove_file(path);
    }
    // Every repair holds the bus lock and renames its temp file away before it prunes, so a
    // `messages.json.repair-*` file seen here was left by a repair that died.
    if let Ok(entries) = fs::read_dir(lanes_dir) {
        for entry in entries.filter_map(Result::ok).take(4096) {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(MESSAGES_REPAIR_TMP_PREFIX)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Loads `messages.json` for a write, under the bus lock. A file over
/// [`MESSAGES_WRITE_CEILING`] or one that does not parse is moved aside
/// (`messages.json.oversized-<unix>` / `.corrupt-<unix>`, two newest kept) and replaced by an
/// empty bus whose `next_seq` is the larger of the old file's (when its first 4 KiB name it,
/// capped at 2^53 - 1) and the clock in milliseconds, so a seq a reader already saw is never
/// issued again. Only damage is repaired: valid JSON of another shape is refused and left in
/// place. The replacement is written before this returns, and a missing file beside an aside
/// file (a repair cut short) is seeded the same way.
fn load_messages_for_write(
    lanes_dir: &Path,
    messages_path: &Path,
) -> Result<MessagesState, CommandError> {
    let file = match fs::File::open(messages_path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // No file beside an aside file means a repair was cut short after the old file was
            // moved: the aside file still knows how far the seq had got.
            let newest = fs::read_dir(lanes_dir)
                .ok()
                .and_then(|entries| messages_asides(entries).into_iter().max());
            let Some((_, aside)) = newest else {
                return Ok(MessagesState::default());
            };
            let mut head = Vec::new();
            if let Ok(f) = fs::File::open(aside) {
                let _ = f
                    .take(MESSAGES_SEQ_PROBE_BYTES as u64)
                    .read_to_end(&mut head);
            }
            return Ok(fresh_messages_state(prefix_next_seq(&head)));
        }
        Err(e) => {
            return Err(CommandError::from(format!(
                "cannot open {}: {e}",
                messages_path.display()
            )))
        }
    };
    let len = file
        .metadata()
        .map_err(|e| CommandError::from(format!("cannot stat {}: {e}", messages_path.display())))?
        .len();
    let read_err = |e: std::io::Error| {
        CommandError::from(format!("cannot read {}: {e}", messages_path.display()))
    };
    let mut buf = Vec::new();
    let (kind, head) = if len > MESSAGES_WRITE_CEILING {
        let mut head = Vec::new();
        file.take(MESSAGES_SEQ_PROBE_BYTES as u64)
            .read_to_end(&mut head)
            .map_err(read_err)?;
        ("oversized", head)
    } else {
        file.take(MESSAGES_WRITE_CEILING + 1)
            .read_to_end(&mut buf)
            .map_err(read_err)?;
        if buf.is_empty() {
            return Ok(MessagesState::default());
        }
        match serde_json::from_slice::<serde_json::Value>(&buf) {
            Ok(value) => {
                check_bus_schema_version(
                    &value,
                    messages_path,
                    "; it was left in place, not repaired",
                )?;
                return serde_json::from_value::<MessagesState>(value).map_err(|e| {
                    CommandError::from(format!(
                        "coordination state {} is valid JSON in a shape this build cannot read ({e}); it was left in place, not repaired",
                        messages_path.display()
                    ))
                });
            }
            Err(_) => {
                buf.truncate(MESSAGES_SEQ_PROBE_BYTES);
                ("corrupt", buf)
            }
        }
    };

    let secs = now_epoch_ms() / 1000;
    let aside = (0..100u32)
        .find_map(|k| {
            let suffix = if k == 0 {
                secs.to_string()
            } else {
                format!("{secs}.{k}")
            };
            let free = MESSAGES_ASIDE_PREFIXES
                .iter()
                .all(|prefix| !lanes_dir.join(format!("{prefix}{suffix}")).exists());
            free.then(|| lanes_dir.join(format!("messages.json.{kind}-{suffix}")))
        })
        .ok_or_else(|| {
            CommandError::from(format!(
                "cannot name an aside file for {} in {}",
                messages_path.display(),
                lanes_dir.display()
            ))
        })?;
    let state = fresh_messages_state(prefix_next_seq(&head));
    let bytes = serde_json::to_vec_pretty(&state)
        .map_err(|e| CommandError::from(format!("cannot serialize messages: {e}")))?;
    // `messages.json` is never absent: the unusable file gets a second name (a hard link, so an
    // oversized file costs no I/O), then the fresh state is written to a temp file and renamed
    // over it. A crash or a full disk at any step leaves either the old file, which the next
    // write repairs again, or the new one, so the seq cannot restart at 1.
    if fs::hard_link(messages_path, &aside).is_err() {
        fs::copy(messages_path, &aside).map_err(|e| {
            // A partial copy is not a usable aside file, and would be counted as one.
            let _ = fs::remove_file(&aside);
            CommandError::from(format!(
                "cannot keep {} as {}: {e}",
                messages_path.display(),
                aside.display()
            ))
        })?;
    }
    let tmp = lanes_dir.join(format!(
        "{MESSAGES_REPAIR_TMP_PREFIX}{}",
        std::process::id()
    ));
    let written = (|| -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
        let mut f = opts.open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, messages_path)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(CommandError::from(format!(
            "cannot write {}: {e}",
            messages_path.display()
        )));
    }
    prune_messages_aside(lanes_dir);
    Ok(state)
}

/// The thread a row is on: its key, or for a row without one `msg-<seq>`, a thread of its own.
fn thread_of(message: &AgentBusMessage) -> String {
    message
        .thread_key
        .clone()
        .unwrap_or_else(|| format!("msg-{}", message.seq))
}

/// Whether a row of this kind can end an ask on its thread: a reply, an answer, a typed result
/// (the work the ask requested is done) or a withdrawal. Which asks it ended is
/// [`AgentBusMessage::closes`].
fn closes_open_ask(kind: &str) -> bool {
    matches!(
        kind,
        "reply" | "answer" | "result" | "withdraw" | "withdrawn"
    )
}

fn handoff_body_is_terminal(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| {
            v.get("status")
                .and_then(|s| s.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
        })
        .is_some_and(|st| {
            matches!(
                st.as_str(),
                "declined" | "completed" | "failed" | "cancelled" | "canceled"
            )
        })
}

/// Seqs of the rows an eviction must keep while it can: open asks (newest
/// `MAX_PINNED_OPEN_ASKS`, where an ask sent to several agents counts once until every open ask
/// has a place, and its other copies take the places left), open handoffs (newest `MAX_PINNED_OPEN_HANDOFFS`),
/// and unread direct messages younger than the mailbox's pending TTL (newest
/// `MAX_PINNED_UNREAD_PER_RECIPIENT` per recipient, newest
/// `MAX_PINNED_UNREAD_DIRECT` overall).
fn pinned_message_seqs(
    messages: &[AgentBusMessage],
    now_ms: u64,
    ended_handoff_threads: &HashSet<String>,
) -> BTreeSet<u64> {
    let mut ask_rows_by_thread: HashMap<String, Vec<&AgentBusMessage>> = HashMap::new();
    let mut open_handoff_seq_by_thread: HashMap<String, u64> = HashMap::new();
    for existing in messages {
        let key = thread_of(existing);
        if existing.kind == "ask" || closes_open_ask(&existing.kind) {
            ask_rows_by_thread.entry(key).or_default().push(existing);
        } else if existing.kind == "handoff" {
            // The record says whether the handoff ended; a row's own `status` is only read for
            // a row no record covers.
            if ended_handoff_threads.contains(&key) || handoff_body_is_terminal(&existing.body) {
                open_handoff_seq_by_thread.remove(&key);
            } else {
                open_handoff_seq_by_thread.insert(key, existing.seq);
            }
        }
    }
    let mut open_asks: Vec<&AgentBusMessage> = ask_rows_by_thread
        .into_values()
        .flat_map(|rows| asks::open_asks(rows.into_iter()))
        .collect();
    open_asks.sort_unstable_by_key(|ask| std::cmp::Reverse(ask.seq));
    let mut sends: HashSet<&str> = HashSet::new();
    let (asks, other_copies): (Vec<_>, Vec<_>) = open_asks.into_iter().partition(|ask| {
        ask.send_id
            .as_deref()
            .is_none_or(|id| sends.insert(asks::send_group(id)))
    });
    let mut pinned: BTreeSet<u64> = asks
        .into_iter()
        .chain(other_copies)
        .take(MAX_PINNED_OPEN_ASKS)
        .map(|ask| ask.seq)
        .collect();

    let mut open_handoffs: Vec<u64> = open_handoff_seq_by_thread.into_values().collect();
    open_handoffs.sort_unstable();
    pinned.extend(
        open_handoffs
            .into_iter()
            .rev()
            .take(MAX_PINNED_OPEN_HANDOFFS),
    );

    let ttl_ms = u64::try_from(crate::agent_mailbox::PENDING_TTL.as_millis()).unwrap_or(u64::MAX);
    let mut per_recipient: HashMap<&str, usize> = HashMap::new();
    let mut unread: Vec<u64> = Vec::new();
    let mut from_other_hosts = 0usize;
    for msg in messages.iter().rev() {
        let Some(to) = msg.to_agent.as_deref() else {
            continue;
        };
        if !msg.read_by.is_empty() || now_ms.saturating_sub(msg.created_at_ms) >= ttl_ms {
            continue;
        }
        if msg.remote.is_some() && from_other_hosts >= MAX_PINNED_UNREAD_REMOTE {
            continue;
        }
        let taken = per_recipient.entry(to).or_insert(0);
        if *taken < MAX_PINNED_UNREAD_PER_RECIPIENT {
            *taken += 1;
            // Only a row that is kept uses up the share of the other hosts.
            from_other_hosts += usize::from(msg.remote.is_some());
            unread.push(msg.seq);
        }
    }
    // `unread` is newest first, so the overall cap keeps the newest.
    pinned.extend(unread.into_iter().take(MAX_PINNED_UNREAD_DIRECT));
    pinned
}

/// Seqs in the order rows are given up: every unpinned row oldest first, then pinned rows
/// oldest first, so a pinned row only goes once nothing unpinned is left.
fn eviction_order(
    messages: &[AgentBusMessage],
    now_ms: u64,
    ended_handoff_threads: &HashSet<String>,
) -> Vec<u64> {
    let pinned = pinned_message_seqs(messages, now_ms, ended_handoff_threads);
    let (mut order, held): (Vec<u64>, Vec<u64>) = messages
        .iter()
        .map(|m| m.seq)
        .partition(|seq| !pinned.contains(seq));
    order.extend(held);
    order
}

/// Removes the rows with these seqs and raises `dropped_before_seq` past each. `next_seq`
/// is never touched, so a dropped seq is never reused.
fn drop_message_seqs(state: &mut MessagesState, seqs: &[u64]) {
    let gone: BTreeSet<u64> = seqs.iter().copied().collect();
    state.messages.retain(|m| {
        if gone.contains(&m.seq) {
            state.dropped_before_seq = state.dropped_before_seq.max(m.seq.saturating_add(1));
            false
        } else {
            true
        }
    });
}

/// Trims `state` to the row cap, then to the file cap, and returns the bytes to write, so no
/// write ever leaves `messages.json` over what a reader accepts. A file an older build left
/// over the cap is healed here by dropping rows in eviction order.
fn compact_messages_for_write(
    state: &mut MessagesState,
    messages_path: &Path,
    keep_seq: Option<u64>,
) -> Result<Vec<u8>, CommandError> {
    let now_ms = now_epoch_ms();
    let ended_handoff_threads = messages_path
        .parent()
        .map(terminal_handoff_threads)
        .unwrap_or_default();
    // The row being posted is never a candidate: an Ok from a post means the message is on
    // the bus, so a state that cannot hold it fails the post instead.
    let order_for = |messages: &[AgentBusMessage]| {
        let mut order = eviction_order(messages, now_ms, &ended_handoff_threads);
        order.retain(|seq| Some(*seq) != keep_seq);
        order
    };
    if state.messages.len() > MAX_BUS_MESSAGES {
        let excess = state.messages.len() - MAX_BUS_MESSAGES;
        let order = order_for(&state.messages);
        drop_message_seqs(state, &order[..excess.min(order.len())]);
    }
    let serialize = |state: &MessagesState| {
        serde_json::to_vec_pretty(state)
            .map_err(|e| CommandError::from(format!("cannot serialize messages: {e}")))
    };
    let mut bytes = serialize(state)?;
    if bytes.len() as u64 <= MESSAGES_FILE_CAP {
        return Ok(bytes);
    }

    let rows_before = state.messages.len();
    let order = order_for(&state.messages);
    let row_bytes: HashMap<u64, usize> = state
        .messages
        .iter()
        .map(|m| {
            let len = serde_json::to_string_pretty(m).map_or(0, |s| s.len());
            (m.seq, len)
        })
        .collect();
    let mut next = 0usize;
    while bytes.len() as u64 > MESSAGES_FILE_CAP {
        let excess = bytes.len() - MESSAGES_FILE_CAP as usize;
        let start = next;
        let mut freed = 0usize;
        while freed < excess && next < order.len() {
            freed += row_bytes.get(&order[next]).copied().unwrap_or(0).max(1);
            next += 1;
        }
        if next == start {
            return Err(CommandError::from(match keep_seq {
                Some(_) => format!(
                    "the new message does not fit in {} under its {MESSAGES_FILE_CAP} byte cap even with every other message evicted",
                    messages_path.display()
                ),
                None => format!(
                    "cannot compact {} under its {MESSAGES_FILE_CAP} byte cap",
                    messages_path.display()
                ),
            }));
        }
        drop_message_seqs(state, &order[start..next]);
        bytes = serialize(state)?;
    }
    log::warn!(
        target: "agent_bus",
        "dropped {} of {rows_before} rows from {} to bring it under its {MESSAGES_FILE_CAP} byte cap",
        rows_before - state.messages.len(),
        messages_path.display()
    );
    Ok(bytes)
}

/// `compacted`, the bytes [`compact_messages_for_write`] settled on for `state`, or those bytes
/// with the fields of another build's rows that this one does not know. Where those do not fit,
/// `compacted` does, and carries nothing over.
fn with_carried_fields(state: &MessagesState, messages_path: &Path, compacted: Vec<u8>) -> Vec<u8> {
    extras::encode(messages_path, MESSAGES_FILE_CAP, state, None).unwrap_or(compacted)
}

/// The one row an id names: the row whose `msg_id` is exactly `id`, else the legacy id-less
/// row whose effective id `msg-<seq>` is `id`. A caller may choose "msg-5" as a real id, so an
/// exact match always wins. Lookup and acknowledgement both resolve through here, so they
/// cannot disagree about which row an id means.
fn message_index_by_id(messages: &[AgentBusMessage], id: &str) -> Option<usize> {
    messages
        .iter()
        .position(|m| m.msg_id.as_deref() == Some(id))
        .or_else(|| {
            messages
                .iter()
                .position(|m| m.msg_id.is_none() && id == format!("msg-{}", m.seq))
        })
}

/// Looks up one message by `msg_id` (used to hydrate `> 6 KiB` mailbox pointer envelopes).
pub fn get_message_by_id(
    repo_path: &str,
    msg_id: &str,
) -> Result<Option<AgentBusMessage>, CommandError> {
    let clean_id = sanitize_token("msg_id", msg_id, 64)?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let mut state: MessagesState = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;
        Ok(message_index_by_id(&state.messages, &clean_id).map(|i| state.messages.swap_remove(i)))
    })
}

/// Whether one of the rows `seqs` is about `job`, or that cannot be told: a row the bus no longer
/// holds may have been.
pub(crate) fn may_be_about_job(repo_path: &str, seqs: &[u64], job: &str) -> bool {
    let read = || -> Result<bool, CommandError> {
        let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
        with_bus_lock(&lanes_dir, false, || {
            let state: MessagesState = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;
            Ok(seqs.iter().any(|seq| {
                let row = state.messages.iter().find(|m| m.seq == *seq);
                row.is_none_or(|m| m.job_id.as_deref() == Some(job))
            }))
        })
    };
    read().unwrap_or(true)
}

/// Expands `raw_aliases` across `peer_id`, `provider_session_id`, the ids a renamed peer had
/// before, and `<provider>:<session>` forms using `peers.json` when available.
fn expand_peer_aliases(raw_aliases: &[String], peers: &[PeerRecord]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in raw_aliases {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        out.insert(trimmed.to_string());
        if crate::workbench::terminal_command::is_canonical_uuid(trimmed) {
            out.insert(trimmed.to_ascii_lowercase());
        } else if let Some((prov, rest)) = trimmed.split_once(':') {
            if crate::workbench::terminal_command::is_canonical_uuid(rest) {
                let lower_uuid = rest.to_ascii_lowercase();
                out.insert(lower_uuid.clone());
                out.insert(format!("{}:{lower_uuid}", canonical_provider(prov)));
            }
        }
        for peer in peers {
            let matches_peer = peer.peer_id == trimmed
                || peer.former_ids.iter().any(|id| id == trimmed)
                || peer
                    .provider_session_id
                    .as_deref()
                    .is_some_and(|s| names_session(trimmed, &peer.provider, s));
            if matches_peer {
                out.insert(peer.peer_id.clone());
                out.extend(peer.former_ids.iter().cloned());
                if let Some(ref sid) = peer.provider_session_id {
                    let sid_lower = sid.to_ascii_lowercase();
                    out.insert(sid_lower.clone());
                    out.insert(format!(
                        "{}:{sid_lower}",
                        canonical_provider(&peer.provider)
                    ));
                    out.insert(session_alias(&peer.provider, sid));
                }
            }
        }
    }
    out
}

/// The entry of an alias set that says a session is known by record, so any case of its id names
/// it. The NUL, which no name on the bus can hold, keeps it from being taken for a name: a name
/// nobody registered is matched as it is spelled.
fn session_alias(provider: &str, sid: &str) -> String {
    format!(
        "{}\0{}",
        canonical_provider(provider),
        sid.to_ascii_lowercase()
    )
}

/// Whether `name` spells session `sid` of a `provider` peer: the id itself, or
/// `<provider>:<sid>`. A UUID is unique by itself, so any prefix on one is accepted; another
/// kind of id only counts under its own provider.
fn names_session(name: &str, provider: &str, sid: &str) -> bool {
    if name.eq_ignore_ascii_case(sid) {
        return true;
    }
    name.split_once(':').is_some_and(|(prov, rest)| {
        rest.eq_ignore_ascii_case(sid)
            && (providers_match(provider, prov)
                || crate::workbench::terminal_command::is_canonical_uuid(rest))
    })
}

fn alias_matches_set(candidate: &str, aliases: &BTreeSet<String>) -> bool {
    if aliases.contains(candidate) {
        return true;
    }
    if crate::workbench::terminal_command::is_canonical_uuid(candidate) {
        return aliases.contains(&candidate.to_ascii_lowercase());
    }
    if let Some((prov, rest)) = candidate.split_once(':') {
        // The bare tail counts only for a UUID: another kind of id may spell somebody's role.
        if crate::workbench::terminal_command::is_canonical_uuid(rest) {
            let lower = rest.to_ascii_lowercase();
            return aliases.contains(&lower)
                || aliases.contains(&format!("{}:{lower}", canonical_provider(prov)));
        }
        return aliases.contains(&session_alias(prov, rest));
    }
    false
}

/// Marks `msg_ids` (or `msg-<seq>` fallback) as read by `reader_id` (matching both
/// `peer_id` and `provider_session_id` / UUID aliases) in `messages.json`, and updates
/// any corresponding delivery receipts in `receipts.json`.
pub fn ack_messages(
    repo_path: &str,
    reader_id: &str,
    msg_ids: &[String],
) -> Result<usize, CommandError> {
    if msg_ids.is_empty() {
        return Ok(0);
    }
    let reader = sanitize_token("reader_id", reader_id, 128)?;
    let wanted: BTreeSet<String> = msg_ids
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if wanted.is_empty() {
        return Ok(0);
    }
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let reader_aliases = expand_peer_aliases(std::slice::from_ref(&reader), &peers_state.peers);
        // Before the rows, which may be gone: the ledger is what answers the sending host. It may
        // name the reader as the sender did, before anyone here was registered under it.
        let mut addressed_as = reader_aliases.clone();
        if let Some(record) = peers_state
            .peers
            .iter()
            .find(|p| identity::answers_to_name(p, &reader))
        {
            addressed_as.extend(
                [
                    &record.callsign,
                    &record.terminal_session_id,
                    &record.run_id,
                ]
                .into_iter()
                .flatten()
                .cloned(),
            );
        }
        if remote::note_read_in_lock(&lanes_dir, &wanted, &addressed_as).is_err() {
            log::warn!(
                target: "agent_bus",
                "a message from another host was read, and its sender will not be told: the record of what came in could not be read or written"
            );
        }
        let messages_path = lanes_dir.join(MESSAGES_FILE);
        if !messages_path.is_file() {
            return Ok(0);
        }
        let mut state = load_messages_for_write(&lanes_dir, &messages_path)?;
        // Measured after the load, which may have replaced an unusable file with a fresh one.
        let file_len = fs::metadata(&messages_path)
            .map_err(|e| {
                CommandError::from(format!("cannot stat {}: {e}", messages_path.display()))
            })?
            .len();

        let mut updated = 0usize;
        let mut acked_msg_ids: BTreeSet<String> = BTreeSet::new();
        // Each id marks exactly the row get_message_by_id returns for it, never two rows.
        let targets: BTreeSet<usize> = wanted
            .iter()
            .filter_map(|id| message_index_by_id(&state.messages, id))
            .collect();
        for (idx, msg) in state.messages.iter_mut().enumerate() {
            if targets.contains(&idx) {
                let already_acked = msg
                    .read_by
                    .iter()
                    .any(|existing| alias_matches_set(existing, &reader_aliases));
                if !already_acked && msg.read_by.len() < MAX_READ_BY_ENTRIES {
                    msg.read_by.push(reader.clone());
                    updated += 1;
                    let eff_id = msg
                        .msg_id
                        .clone()
                        .unwrap_or_else(|| format!("msg-{}", msg.seq));
                    acked_msg_ids.insert(eff_id);
                }
            }
        }
        if !acked_msg_ids.is_empty() {
            let receipts_path = lanes_dir.join(RECEIPTS_FILE);
            if receipts_path.is_file() {
                match read_json_bounded::<ReceiptsState>(&receipts_path, 4 * 1024 * 1024) {
                    Ok(mut receipts_state) => {
                        let now = now_epoch_ms();
                        let mut receipts_changed = false;
                        for receipt in &mut receipts_state.receipts {
                            if acked_msg_ids.contains(&receipt.msg_id)
                                && alias_matches_set(&receipt.recipient_peer, &reader_aliases)
                                && receipt.read_at_ms.is_none()
                            {
                                receipt.read_at_ms = Some(now);
                                receipt.read_by = Some(reader.clone());
                                receipt.updated_at_ms = now;
                                receipts_changed = true;
                            }
                        }
                        if receipts_changed {
                            let rbytes =
                                serde_json::to_vec_pretty(&receipts_state).map_err(|e| {
                                    CommandError::from(format!("cannot serialize receipts: {e}"))
                                })?;
                            write_durable_atomic_0600(&receipts_path, &rbytes).map_err(|e| {
                                CommandError::from(format!(
                                    "cannot write {}: {e}",
                                    receipts_path.display()
                                ))
                            })?;
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            target: "agent_bus",
                            "ack_messages skipped receipts update for {}: {}",
                            receipts_path.display(),
                            err.message()
                        );
                    }
                }
            }
        }
        // Nothing acknowledged and nothing over a cap: serializing and rewriting the whole
        // file would only burn I/O, so leave it alone. An over-cap file still heals below.
        if updated == 0 && state.messages.len() <= MAX_BUS_MESSAGES && file_len <= MESSAGES_FILE_CAP
        {
            return Ok(0);
        }
        let rows_before = state.messages.len();
        let bytes = compact_messages_for_write(&mut state, &messages_path, None)?;
        // A file over the byte cap is unreadable even when it re-serializes under it (padding,
        // fields serde drops), so it is rewritten whatever else changed.
        if updated > 0 || state.messages.len() != rows_before || file_len > MESSAGES_FILE_CAP {
            let bytes = with_carried_fields(&state, &messages_path, bytes);
            devmap_query::write_atomic(&messages_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", messages_path.display()))
            })?;
        }
        Ok(updated)
    })
}

/// Persists or updates a delivery/read receipt for `(msg_id, recipient_peer)` in
/// `<git-common-dir>/gitpulse/lanes/receipts.json` (`MAX_DELIVERY_RECEIPTS = 512`, `0600`).
pub fn record_delivery_receipt(
    repo_path: &str,
    receipt: PeerDeliveryReceipt,
) -> Result<PeerDeliveryReceipt, CommandError> {
    let msg_id = sanitize_token("msg_id", &receipt.msg_id, 64)?;
    let recipient = sanitize_token("recipient_peer", &receipt.recipient_peer, 128)?;
    let outcome = sanitize_token("delivery_outcome", &receipt.delivery_outcome, 64)?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let receipts_path = lanes_dir.join(RECEIPTS_FILE);
        let mut state: ReceiptsState = read_json_bounded(&receipts_path, 4 * 1024 * 1024)?;
        let now = now_epoch_ms();
        let stored = if let Some(existing) = state
            .receipts
            .iter_mut()
            .find(|r| r.msg_id == msg_id && r.recipient_peer == recipient)
        {
            existing.delivery_outcome = outcome;
            existing.mailbox_deposited = receipt.mailbox_deposited;
            for session in receipt.mailbox_sessions {
                if !existing.mailbox_sessions.contains(&session) {
                    existing.mailbox_sessions.push(session);
                }
            }
            existing.delivered_at_ms = receipt
                .delivered_at_ms
                .or(existing.delivered_at_ms)
                .or(Some(now));
            existing.read_at_ms = receipt.read_at_ms.or(existing.read_at_ms);
            existing.read_by = receipt.read_by.clone().or_else(|| existing.read_by.clone());
            existing.updated_at_ms = now;
            existing.clone()
        } else {
            if state.receipts.len() >= MAX_DELIVERY_RECEIPTS {
                state.receipts.sort_by_key(|r| r.updated_at_ms);
                state.receipts.remove(0);
            }
            let next = PeerDeliveryReceipt {
                msg_id,
                recipient_peer: recipient,
                delivery_outcome: outcome,
                mailbox_deposited: receipt.mailbox_deposited,
                mailbox_sessions: receipt.mailbox_sessions,
                delivered_at_ms: receipt.delivered_at_ms.or(Some(now)),
                read_at_ms: receipt.read_at_ms,
                read_by: receipt.read_by,
                updated_at_ms: now,
            };
            state.receipts.push(next.clone());
            next
        };
        let bytes = serde_json::to_vec_pretty(&state)
            .map_err(|e| CommandError::from(format!("cannot serialize receipts: {e}")))?;
        write_durable_atomic_0600(&receipts_path, &bytes).map_err(|e| {
            CommandError::from(format!("cannot write {}: {e}", receipts_path.display()))
        })?;
        Ok(stored)
    })
}

/// Reads persisted delivery/read receipts from `lanes/receipts.json`, optionally filtered
/// by `msg_id` and/or `recipient_peer` (with UUID-alias matching).
pub fn get_delivery_receipts(
    repo_path: &str,
    msg_id: Option<&str>,
    recipient_peer: Option<&str>,
) -> Result<Vec<PeerDeliveryReceipt>, CommandError> {
    let msg_filter = msg_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("msg_id", s, 64))
        .transpose()?;
    let peer_filter = recipient_peer
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("recipient_peer", s, 128))
        .transpose()?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: ReceiptsState =
            read_json_bounded(&lanes_dir.join(RECEIPTS_FILE), 4 * 1024 * 1024)?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let peer_aliases = peer_filter
            .as_ref()
            .map(|p| names_on_rows(&peers_state.peers, p));
        let mut out: Vec<PeerDeliveryReceipt> = state
            .receipts
            .into_iter()
            .filter(|r| msg_filter.as_deref().is_none_or(|id| r.msg_id == id))
            .filter(|r| {
                peer_aliases
                    .as_ref()
                    .is_none_or(|aliases| alias_matches_set(&r.recipient_peer, aliases))
            })
            .collect();
        out.sort_by_key(|r| std::cmp::Reverse(r.updated_at_ms));
        Ok(out)
    })
}

/// Reads unread messages addressed to any of `peer_aliases` (plus optional broadcasts),
/// excluding messages sent by any of `peer_aliases` or already listed in `read_by`.
pub fn read_unread_for_peer(
    repo_path: &str,
    peer_aliases: &[String],
    since_seq: u64,
    thread_key: Option<&str>,
    include_broadcasts: bool,
) -> Result<AgentInboxPage, CommandError> {
    read_messages_for_peer(
        repo_path,
        peer_aliases,
        since_seq,
        thread_key,
        include_broadcasts,
        true,
    )
}

/// Reads messages addressed to any of `peer_aliases` (plus optional broadcasts),
/// optionally filtering out messages already acknowledged in `read_by`.
pub fn read_messages_for_peer(
    repo_path: &str,
    peer_aliases: &[String],
    since_seq: u64,
    thread_key: Option<&str>,
    include_broadcasts: bool,
    unread_only: bool,
) -> Result<AgentInboxPage, CommandError> {
    read_messages_addressed_to(
        repo_path,
        peer_aliases,
        peer_aliases,
        since_seq,
        thread_key,
        include_broadcasts,
        unread_only,
    )
}

/// [`read_messages_for_peer`] for a reader that is also addressed by names it shares.
///
/// `addressed` is every name its mail may carry, a role included. `own` is only what names this
/// one peer: it decides which rows the reader wrote or read itself, and a role would answer that
/// for everyone who holds it, hiding one reviewer's message from the other.
pub fn read_messages_addressed_to(
    repo_path: &str,
    addressed: &[String],
    own: &[String],
    since_seq: u64,
    thread_key: Option<&str>,
    include_broadcasts: bool,
    unread_only: bool,
) -> Result<AgentInboxPage, CommandError> {
    let clean = |names: &[String]| -> Vec<String> {
        names
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let (addressed, own) = (clean(addressed), clean(own));
    let t_filter = thread_key.map(str::trim).filter(|s| !s.is_empty());
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: MessagesState = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let aliases = expand_peer_aliases(&addressed, &peers_state.peers);
        let own = expand_peer_aliases(&own, &peers_state.peers);
        let latest_seq = state.next_seq;
        let filtered: Vec<AgentBusMessage> = state
            .messages
            .into_iter()
            .filter(|m| m.seq > since_seq)
            .filter(|m| match t_filter {
                Some(tk) => m.thread_key.as_deref() == Some(tk),
                None => true,
            })
            .filter(|m| !alias_matches_set(&m.from_agent, &own))
            .filter(|m| !unread_only || !m.read_by.iter().any(|r| alias_matches_set(r, &own)))
            .filter(|m| match &m.to_agent {
                Some(to) => aliases.is_empty() || alias_matches_set(to, &aliases),
                None => {
                    include_broadcasts
                        || (m.from_agent == STEWARD_SENDER
                            && m.kind == STEWARD_MESSAGE_KIND
                            && m.hop == Some(0))
                }
            })
            .collect();
        Ok(AgentInboxPage {
            pinned_below_dropped_before_seq: seqs_below_dropped(
                &filtered,
                state.dropped_before_seq,
            ),
            messages: filtered,
            latest_seq,
            dropped_before_seq: state.dropped_before_seq,
        })
    })
}

/* ── Peer Registry (`peers.json`) & Liveness Reconciliation ───────────────── */

pub(crate) fn canonical_provider(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "antigravity" | "agy" => "agy".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn canonical_surface(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" => "external_cli".to_string(),
        "hosted_terminal" | "terminal" => "terminal".to_string(),
        "antigravity_ide" | "ide" => "ide".to_string(),
        "managed" => "managed".to_string(),
        other => other.to_string(),
    }
}

pub(crate) fn providers_match(record_provider: &str, query_provider: &str) -> bool {
    canonical_provider(record_provider) == canonical_provider(query_provider)
}

/// Whether `p` is bound to session `sid` of `provider`. See [`is_same_session`].
fn is_session_of(p: &PeerRecord, provider: &str, sid: &str) -> bool {
    is_same_session(&p.provider, p.provider_session_id.as_deref(), provider, sid)
}

/// Whether the session a record holds is session `sid` of `provider`. A UUID is one session
/// whichever provider is said to run it; another kind of id is only unique under its provider.
pub(crate) fn is_same_session(
    record_provider: &str,
    record_sid: Option<&str>,
    provider: &str,
    sid: &str,
) -> bool {
    record_sid.is_some_and(|held| held.eq_ignore_ascii_case(sid))
        && (crate::workbench::terminal_command::is_canonical_uuid(sid)
            || providers_match(record_provider, provider))
}

/// As [`is_same_session`], but an agent called "claude" with an id that is no UUID may be any
/// provider's: Claude Code's own ids are UUIDs, and a hook that cannot tell its host says "claude".
pub(crate) fn may_be_same_session(
    record_provider: &str,
    record_sid: Option<&str>,
    provider: &str,
    sid: &str,
) -> bool {
    let unknown = |name: &str| canonical_provider(name) == "claude";
    is_same_session(record_provider, record_sid, provider, sid)
        || ((unknown(record_provider) || unknown(provider))
            && record_sid.is_some_and(|held| held.eq_ignore_ascii_case(sid)))
}

/// The provider a message left in mailbox `sid` for `peer_id` is addressed to, or nothing where
/// the id alone says whose it is: a mailbox goes by the session id, and one that is no UUID is
/// only unique with its provider. See [`crate::agent_mailbox::EnvelopeProvenance::is_for`].
pub(crate) fn mailbox_addressee(repo_path: &str, peer_id: &str, sid: Option<&str>) -> String {
    if sid.is_none_or(crate::workbench::terminal_command::is_canonical_uuid) {
        return String::new();
    }
    match list_stored_peers(repo_path) {
        Ok(peers) => peers
            .iter()
            .find(|p| p.peer_id == peer_id)
            .map_or_else(String::new, addressed_provider),
        Err(why) => {
            log::warn!(
                target: "agent_bus",
                "a message is left without its provider, the peers could not be read: {}",
                why.message()
            );
            String::new()
        }
    }
}

/// [`mailbox_addressee`] of a record at hand.
pub(crate) fn addressed_provider(peer: &PeerRecord) -> String {
    let opaque = peer
        .provider_session_id
        .as_deref()
        .is_some_and(|sid| !crate::workbench::terminal_command::is_canonical_uuid(sid));
    let provider = canonical_provider(&peer.provider);
    if opaque && provider != "claude" {
        provider
    } else {
        String::new()
    }
}

/// The providers that a message for the agent of `provider` in session `sid` may be addressed to.
///
/// One agent can have a record under each of two names: its hooks go by the kind of its terminal,
/// and it may have registered itself as something else. So every record of the session counts,
/// except that of another agent when both are known to run. Mail for an agent that has ended, or
/// whose process is not recorded, can so be taken by the one that shares its session id, and then
/// counts as read by the agent it was addressed to as well ([`other_name_of`]): the two cannot be
/// told from one agent with two names. That is better than mail nobody is shown.
pub(crate) fn names_of_agent(peers: &[PeerRecord], provider: &str, sid: &str) -> Vec<String> {
    let mut names = vec![canonical_provider(provider)];
    if crate::workbench::terminal_command::is_canonical_uuid(sid) {
        return names;
    }
    let of_session: Vec<&PeerRecord> = peers
        .iter()
        .filter(|p| {
            p.provider_session_id
                .as_deref()
                .is_some_and(|held| held.eq_ignore_ascii_case(sid))
        })
        .collect();
    let own = of_session
        .iter()
        .find(|p| providers_match(&p.provider, provider));
    if let Some(own) = own {
        let others = of_session.iter().filter(|p| !run_apart(own, p));
        names.extend(others.map(|p| canonical_provider(&p.provider)));
        // That name opens every message, and no message is addressed to it.
        names.retain(|name| name != "claude" || providers_match(provider, "claude"));
    }
    names
}

/// The peer id that the agent registered as `reader` has as an agent of `provider`, when it has
/// another record under that name. See [`names_of_agent`]. A UUID names the session by itself.
pub(crate) fn other_name_of(peers: &[PeerRecord], reader: &str, provider: &str) -> Option<String> {
    let own = peers.iter().find(|p| p.peer_id == reader)?;
    let sid = own.provider_session_id.as_deref()?;
    if providers_match(&own.provider, provider)
        || crate::workbench::terminal_command::is_canonical_uuid(sid)
    {
        return None;
    }
    let other = peers.iter().find(|p| {
        let held = p.provider_session_id.as_deref();
        held.is_some_and(|held| held.eq_ignore_ascii_case(sid))
            && providers_match(&p.provider, provider)
            && !run_apart(own, p)
    });
    other.map(|p| p.peer_id.clone())
}

fn is_one_process(a: &PeerRecord, b: &PeerRecord) -> bool {
    let identity = |p: &PeerRecord| p.proc_identity.clone().filter(|id| !id.is_empty());
    let same_birth = match (identity(a), identity(b)) {
        // A clock step moves the start, and never this.
        (Some(a_id), Some(b_id)) => a_id == b_id,
        _ => match (a.proc_start_ns, b.proc_start_ns) {
            // A start read by the process scan counts in microseconds.
            (Some(a_start), Some(b_start)) => a_start / 1_000 == b_start / 1_000,
            _ => true,
        },
    };
    a.pid.is_some() && a.pid == b.pid && same_birth
}

/// Whether two records are of two processes that both run. One without a pid can be of any.
pub(crate) fn run_apart(a: &PeerRecord, b: &PeerRecord) -> bool {
    a.pid.is_some()
        && b.pid.is_some()
        && !is_one_process(a, b)
        && !recorded_process_is_gone(a)
        && !recorded_process_is_gone(b)
}

/// Probes whether an Antigravity `<home>/presence/<conversationId>.lock` file is
/// actively held by a live Antigravity CLI or IDE process via non-blocking `flock`.
pub(crate) fn is_antigravity_presence_locked(homes: &[PathBuf], session_id: &str) -> bool {
    if !crate::workbench::terminal_command::is_canonical_uuid(session_id) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let lock_name = format!("{}.lock", session_id.to_ascii_lowercase());
        for home in homes {
            let candidate = home.join("presence").join(&lock_name);
            let Ok(file) = fs::File::open(&candidate) else {
                continue;
            };
            // SAFETY: `file` is an open descriptor owned by this scope; if we acquire
            // `LOCK_EX | LOCK_NB` we unlock it immediately before closing.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc == 0 {
                unsafe {
                    let _ = libc::flock(file.as_raw_fd(), libc::LOCK_UN);
                }
            } else {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                    || err.raw_os_error() == Some(libc::EAGAIN)
                {
                    return true;
                }
            }
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = (homes, session_id);
        false
    }
}

/// How recently an Antigravity IDE conversation must have been active to count as live when it
/// holds no presence lock of its own: the mailbox's pending lifetime, since a message deposited
/// for it expires after the same time.
pub(crate) const IDE_ACTIVE_WINDOW_MS: u64 = crate::agent_mailbox::PENDING_TTL.as_secs() * 1000;

/// Whether an IDE conversation last updated at `updated_at_ms` is inside [`IDE_ACTIVE_WINDOW_MS`].
/// Every conversation of one IDE window records the IDE's one language-server pid, so that pid's
/// liveness says nothing about an individual conversation.
pub(crate) fn ide_recently_active(updated_at_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(updated_at_ms) < IDE_ACTIVE_WINDOW_MS
}

/// A record untouched this long, and provably dead, is dropped by the next peer write.
pub(crate) const PEER_PRUNE_AFTER_MS: u64 = 24 * 60 * 60 * 1000;
/// How long the names of a peer whose process is gone stay its own after its last sign of life. A
/// process of another container cannot be seen from here and looks gone, and an agent waiting for
/// its person writes no heartbeat, so this is far over [`PEER_HEARTBEAT_WRITE_MIN_MS`]: no message
/// sent to the name can still be waiting in a mailbox by then.
const NAME_HELD_MS: u64 = crate::agent_mailbox::PENDING_TTL.as_secs() * 1000;
/// Most dead-ness probes one peer write makes, so the hook's hot path stays bounded.
const MAX_PRUNE_PROBES: usize = 32;

/// Drops records older than [`PEER_PRUNE_AFTER_MS`] that `is_dead` proves dead, never
/// `keep_peer_id`. Age is tested first, so a registry of fresh records probes nothing, and at
/// most [`MAX_PRUNE_PROBES`] records are probed per call (the rest wait for a later write).
///
/// Which old records a call probes rotates with `now` ([`prune_window_start`]). The registry is
/// kept sorted by id, so a fixed window would re-probe the same leading records on every write:
/// resumable sessions, which a saved transcript always keeps, would spend the whole budget and the
/// provably dead records sorted after them would never be reached.
fn prune_dead_peers(
    peers: &mut Vec<PeerRecord>,
    keep_peer_id: &str,
    now: u64,
    is_dead: &dyn Fn(&PeerRecord) -> bool,
) {
    let candidates: Vec<usize> = peers
        .iter()
        .enumerate()
        .filter(|(_, p)| {
            p.peer_id != keep_peer_id && now.saturating_sub(p.updated_at_ms) >= PEER_PRUNE_AFTER_MS
        })
        .map(|(i, _)| i)
        .collect();
    if candidates.is_empty() {
        return;
    }
    let start = prune_window_start(now, candidates.len());
    let mut dead = vec![false; peers.len()];
    for k in 0..candidates.len().min(MAX_PRUNE_PROBES) {
        let i = candidates[(start + k) % candidates.len()];
        dead[i] = is_dead(&peers[i]);
    }
    let mut index = 0usize;
    peers.retain(|_| {
        let drop = dead[index];
        index += 1;
        !drop
    });
}

/// Where in the `candidates` old records a prune call starts probing. Writes in successive
/// seconds start [`MAX_PRUNE_PROBES`] further on, so while the set of old records is unchanged
/// their windows tile it and every one is probed within `ceil(candidates / MAX_PRUNE_PROBES)`
/// writes a second apart. A write that removes records shifts the ones after them, so a pass
/// that is pruning can take a few writes more (this repository's 195 old records, 43 of them
/// dead, were all reached within 8 writes).
fn prune_window_start(now_ms: u64, candidates: usize) -> usize {
    debug_assert!(candidates > 0);
    let step = (now_ms / 1000) % candidates as u64;
    ((step * MAX_PRUNE_PROBES as u64) % candidates as u64) as usize
}

/// Whether a record's session is provably gone: no resumable transcript and either its process
/// (pid and start time) is gone, or its Antigravity presence lock is unheld. A record that
/// cannot be proven dead (no pid, an unreadable process, no Antigravity home) is kept.
fn peer_provably_dead(p: &PeerRecord) -> bool {
    let sid = p.provider_session_id.as_deref();
    if sid.is_some_and(|s| crate::workbench::conversation::has_saved_transcript(&p.provider, s)) {
        return false;
    }
    if let (Some(pid), Some(start_ns)) = (p.pid, p.proc_start_ns) {
        if !matches!(
            crate::workbench::process_birth::recorded_liveness(
                pid,
                start_ns,
                p.proc_identity.as_deref(),
                &crate::workbench::process_birth::running_since,
            ),
            crate::workbench::process_birth::Liveness::Gone
        ) {
            return false;
        }
        return !sid.is_some_and(|s| {
            providers_match(&p.provider, "agy")
                && is_antigravity_presence_locked(
                    &crate::workbench::conversation::antigravity_homes(),
                    s,
                )
        });
    }
    let homes = crate::workbench::conversation::antigravity_homes();
    providers_match(&p.provider, "agy")
        && !homes.is_empty()
        && sid.is_some_and(|s| {
            crate::workbench::terminal_command::is_canonical_uuid(s)
                && !is_antigravity_presence_locked(&homes, s)
        })
}

/// Computes default runtime capabilities for a peer when none were explicitly published.
pub fn default_capabilities_for_peer(peer: &PeerRecord) -> PeerCapabilities {
    let provider = canonical_provider(&peer.provider);
    if provider == "agy" {
        PeerCapabilities {
            supports_idle_wake: false,
            ungated: true,
            gating_label: Some(crate::workbench::agy_plugin::AGY_GATING_LABEL_UNGATED.to_string()),
            idle_wake_label: Some(
                crate::workbench::agy_plugin::AGY_IDLE_WAKE_LABEL_QUEUED.to_string(),
            ),
            max_continuations: Some(crate::agent_mailbox::MAX_CONTINUATIONS),
        }
    } else if provider == "claude" {
        let idle_wake = peer.auto_wake || matches!(peer.surface.as_str(), "terminal" | "managed");
        PeerCapabilities {
            supports_idle_wake: idle_wake,
            ungated: false,
            gating_label: Some("hook_gated".to_string()),
            idle_wake_label: Some(if idle_wake {
                "asyncRewake".to_string()
            } else {
                "Queued (next turn)".to_string()
            }),
            max_continuations: Some(crate::agent_mailbox::MAX_CONTINUATIONS),
        }
    } else {
        let idle_wake = peer.auto_wake || peer.surface == "managed";
        PeerCapabilities {
            supports_idle_wake: idle_wake,
            ungated: true,
            gating_label: Some("ungated".to_string()),
            idle_wake_label: Some(if idle_wake {
                "Managed wake".to_string()
            } else {
                "Queued (next turn)".to_string()
            }),
            max_continuations: Some(crate::agent_mailbox::MAX_CONTINUATIONS),
        }
    }
}

/// Upserts a peer record in `<git-common-dir>/gitpulse/lanes/peers.json` under `.bus.lock`, or
/// takes no lock when the stored record is unchanged and younger than
/// [`PEER_HEARTBEAT_WRITE_MIN_MS`].
///
/// This applies no ownership check. It is the path of the hook, the app and managed sessions,
/// where the caller is the session itself or the person, and also of `mcp/a2a.rs`, which passes
/// the caller-supplied `auto_wake` through it; a caller the server cannot vouch for goes
/// through [`upsert_peer_as`] instead.
pub fn upsert_peer(repo_path: &str, update: PeerUpsert) -> Result<PeerRecord, CommandError> {
    upsert_peer_checked(
        repo_path,
        PeerRichUpsert {
            base: update,
            ..Default::default()
        },
        None,
    )
    .map_err(PeerWriteError::into_command_error)
}

/// Upserts a peer record with rich runtime metadata (`capabilities`, `model`, `availability`,
/// `current_task_*`, `workspace_paths`, `artifact_dir`).
pub fn upsert_peer_with_meta(
    repo_path: &str,
    update: PeerRichUpsert,
) -> Result<PeerRecord, CommandError> {
    upsert_peer_checked(repo_path, update, None).map_err(PeerWriteError::into_command_error)
}

/// [`upsert_peer_with_meta`] enforcing caller identity binding via [`PeerWriter`].
pub fn upsert_peer_with_meta_as(
    repo_path: &str,
    update: PeerRichUpsert,
    writer: PeerWriter,
) -> Result<PeerRecord, PeerWriteError> {
    upsert_peer_checked(repo_path, update, Some(&writer))
}

fn sanitize_workspace_paths(paths: &[String]) -> Result<Vec<String>, CommandError> {
    if paths.len() > 32 {
        return Err(CommandError::from(
            "workspace_paths exceeds maximum of 32 entries",
        ));
    }
    let mut out = Vec::new();
    for raw in paths {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            continue;
        }
        if trimmed.len() > 1024 {
            return Err(CommandError::from(
                "workspace_paths entry exceeds 1024 bytes",
            ));
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

/// What an upsert does to the stored records.
enum PeerChange {
    /// The stored record already says this, and recently enough: nothing to write.
    Unchanged(Box<PeerRecord>),
    Write(Box<PeerEdit>),
}

/// One write of the registry. Indexes are into the records it was decided on.
struct PeerEdit {
    record: PeerRecord,
    /// The record it replaces, or `None` for a new one.
    replaces: Option<usize>,
    /// Records that end with this write: a second one for the same session, or one of a peer
    /// proven dead whose id this one takes.
    drops: BTreeSet<usize>,
    /// Records of dead peers whose callsign this one takes.
    unnamed: BTreeSet<usize>,
    /// Records whose role is the id of the session this one registers. A role never keeps a
    /// session from its own id.
    unroled: BTreeSet<usize>,
}

/// A field an update leaves alone, clears or sets.
#[derive(Debug, Clone)]
enum FieldEdit {
    Keep,
    Clear,
    Set(String),
}

impl FieldEdit {
    fn of(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            None => Self::Keep,
            Some("") => Self::Clear,
            Some(v) => Self::Set(v.to_string()),
        }
    }

    /// Bounds a set value; the other two pass.
    fn checked(
        self,
        check: impl FnOnce(&str) -> Result<String, CommandError>,
    ) -> Result<Self, CommandError> {
        Ok(match self {
            Self::Set(v) => Self::Set(check(&v)?),
            other => other,
        })
    }

    fn merged(&self, held: Option<&String>) -> Option<String> {
        match self {
            Self::Keep => held.cloned(),
            Self::Clear => None,
            Self::Set(v) => Some(v.clone()),
        }
    }
}

/// The one registration guard: whether an update may use the names and ids it asks for.
///
/// It judges only what is new. What a record already holds stays usable, so a record from before
/// these rules never fails its own heartbeat. A name held by a peer proven dead, and silent for
/// [`NAME_HELD_MS`], may be taken: the guard notes what the dead record loses.
struct NameGuard<'a> {
    peers: &'a [PeerRecord],
    /// The records this update is about; their own names never clash with it.
    own: BTreeSet<usize>,
    policy: NamePolicy,
    is_dead: &'a dyn Fn(&PeerRecord) -> bool,
    drops: BTreeSet<usize>,
    unnamed: BTreeSet<usize>,
}

impl NameGuard<'_> {
    /// `name` when it may be used as `field`, `Ok(None)` when the policy leaves it out.
    fn admit(
        &mut self,
        field: &'static str,
        name: &str,
        wanted: NameUse,
        max_len: usize,
    ) -> Result<Option<String>, PeerWriteError> {
        let shaped = match wanted {
            NameUse::Callsign => callsign_from(name),
            _ if identity::has_unseen_character(name) => {
                Err("contains hidden or control characters")
            }
            _ => reserved_selector(name).map_or_else(|| Ok(name.to_string()), Err),
        };
        let name = match shaped {
            Ok(name) => name,
            Err(why) => {
                return self.leave_out(PeerWriteError::NameRefused {
                    field,
                    name: name.escape_debug().take(80).collect(),
                    why,
                })
            }
        };
        let holders: Vec<(usize, HeldAs)> = self
            .peers
            .iter()
            .enumerate()
            .filter(|(i, _)| !self.own.contains(i))
            .filter_map(|(i, p)| name_clash(p, &name, wanted).map(|held| (i, held)))
            .collect();
        if let Some((i, held)) = holders
            .iter()
            .find(|(i, _)| !(self.is_dead)(&self.peers[*i]))
        {
            let taken = |n: &str| {
                self.peers
                    .iter()
                    .any(|p| name_clash(p, n, wanted).is_some())
            };
            return self.leave_out(PeerWriteError::NameTaken {
                field,
                held_as: held.as_str(),
                holder: self.peers[*i].peer_id.clone(),
                // A session or terminal id is the host's to give, so there is no other to offer.
                suggestion: matches!(field, "peer_id" | "callsign" | "role")
                    .then(|| first_free(&name, max_len, &taken))
                    .flatten(),
                name,
            });
        }
        for (i, held) in holders {
            match held {
                HeldAs::Id => self.drops.insert(i),
                HeldAs::Callsign => self.unnamed.insert(i),
                // A role or branch of a dead peer is no address of its own.
                HeldAs::Role | HeldAs::Branch => false,
            };
        }
        Ok(Some(name))
    }

    fn leave_out(&self, refusal: PeerWriteError) -> Result<Option<String>, PeerWriteError> {
        match self.policy {
            NamePolicy::Refuse => Err(refusal),
            NamePolicy::Drop => {
                // The refusal's text holds the name and who has it, and either may spell a session.
                let (field, why) = match &refusal {
                    PeerWriteError::NameTaken { field, .. } => (*field, "is another peer's"),
                    PeerWriteError::NameRefused { field, why, .. } => (*field, *why),
                    _ => ("name", "was refused"),
                };
                log::warn!(
                    target: "agent_bus",
                    "recorded a peer without the {field} it asked for, which {why}"
                );
                Ok(None)
            }
        }
    }
}

/// Refuses the names `update` chooses when an agent that is here without having registered answers
/// to one. The registry's own guard cannot see such an agent: only the listing does. `is_own`
/// says which listed peers are the caller.
pub(crate) fn refuse_names_of_listed_peers(
    listed: &[ReconciledPeer],
    update: &PeerUpsert,
    is_own: &dyn Fn(&ReconciledPeer) -> bool,
) -> Result<(), CommandError> {
    let others: Vec<&ReconciledPeer> = listed
        .iter()
        .filter(|p| p.liveness != "exited" && !is_own(p))
        .collect();
    // The terminal a peer is seen in finds it as its ids do (see `resolve_target_from_list`), and
    // its record need not name one.
    let clashes = |p: &ReconciledPeer, name: &str, wanted: NameUse| {
        name_clash(&p.record, name, wanted).or_else(|| {
            let is_in = |terminal: &str| {
                // A callsign is stored in lower case.
                terminal == name
                    || (wanted == NameUse::Callsign && terminal.eq_ignore_ascii_case(name))
            };
            (!p.is_leftover() && p.terminal().is_some_and(is_in)).then_some(HeldAs::Id)
        })
    };
    let (id, callsign, role) = (&update.peer_id, &update.callsign, &update.role);
    for (field, asked, wanted, max_len) in [
        ("peer_id", id, NameUse::Id, 128),
        (
            "callsign",
            callsign,
            NameUse::Callsign,
            identity::MAX_CALLSIGN_LEN,
        ),
        ("role", role, NameUse::Role, MAX_ROLE_LEN),
    ] {
        let Some(name) = asked.as_deref().map(str::trim).filter(|n| !n.is_empty()) else {
            continue;
        };
        let clash = others
            .iter()
            .find_map(|p| clashes(p, name, wanted).map(|held| (p, held)));
        if let Some((holder, held)) = clash {
            let taken = |n: &str| others.iter().any(|p| clashes(p, n, wanted).is_some());
            return Err(PeerWriteError::NameTaken {
                field,
                name: name.escape_debug().take(128).collect(),
                held_as: held.as_str(),
                holder: holder.record.peer_id.clone(),
                suggestion: first_free(name, max_len, &taken),
            }
            .into_command_error());
        }
    }
    Ok(())
}

/// The ids a renamed or merged record answers to besides its own: at most [`MAX_FORMER_IDS`],
/// newest last, so that the ones they had until now stay. The `<provider>:<session>` form of its
/// own session is not kept, because it always answers to that.
fn merged_former_ids<'a>(
    record: &PeerRecord,
    earlier: impl Iterator<Item = &'a PeerRecord> + Clone,
) -> Vec<String> {
    let session_form = record
        .provider_session_id
        .as_deref()
        .map(|sid| format!("{}:{sid}", canonical_provider(&record.provider)));
    let mut out: Vec<String> = Vec::new();
    let older = earlier.clone().flat_map(|p| &p.former_ids);
    for id in older.chain(earlier.map(|p| &p.peer_id)) {
        if *id != record.peer_id && Some(id) != session_form.as_ref() {
            out.retain(|seen| seen != id);
            out.push(id.clone());
        }
    }
    let excess = out.len().saturating_sub(MAX_FORMER_IDS);
    out.drain(..excess);
    out
}

/// Makes room for one more record. Records proven dead go first, whatever their age, because
/// dropping one costs nobody anything; only a registry full of peers that may still be there
/// loses its least recently seen one.
fn make_room_for_peer(peers: &mut Vec<PeerRecord>, is_dead: &dyn Fn(&PeerRecord) -> bool) {
    if peers.len() < MAX_PEER_RECORDS {
        return;
    }
    peers.sort_by_key(|p| p.updated_at_ms);
    let dead: Vec<usize> = peers
        .iter()
        .take(MAX_PRUNE_PROBES)
        .enumerate()
        .filter(|(_, p)| is_dead(p))
        .map(|(i, _)| i)
        .collect();
    for i in dead.into_iter().rev() {
        peers.remove(i);
    }
    let excess = (peers.len() + 1).saturating_sub(MAX_PEER_RECORDS);
    peers.drain(..excess);
}

fn upsert_peer_checked(
    repo_path: &str,
    rich: PeerRichUpsert,
    writer: Option<&PeerWriter>,
) -> Result<PeerRecord, PeerWriteError> {
    let is_dead: &dyn Fn(&PeerRecord) -> bool = &peer_provably_dead;
    let update = rich.base;
    let provider = sanitize_token("provider", &canonical_provider(&update.provider), 32)?;
    let named_surface = match rich.surface_if_new.as_deref() {
        Some(new) if update.surface.trim().is_empty() => new,
        _ => &update.surface,
    };
    let surface = sanitize_token("surface", &canonical_surface(named_surface), 32)?;
    let explicit_wt = update.worktree_path.trim();
    let worktree_clean = if explicit_wt.is_empty() {
        repo_path.trim().to_string()
    } else {
        explicit_wt.to_string()
    };
    let asked_sid = update
        .provider_session_id
        .as_deref()
        .and_then(|s| identity::provider_session_key(s, update.terminal_session_id.as_deref()));
    let asked_term = update
        .terminal_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| identity_token("terminal_session_id", s, 128))
        .transpose()?;
    let asked_run = update
        .run_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| identity_token("run_id", s, 128))
        .transpose()?;
    // Characters are judged with the names below: a record stored before that rule may have an
    // id its own heartbeat must still find.
    let asked_id = update
        .peer_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("peer_id", s, 128))
        .transpose()?;
    let asked_role = FieldEdit::of(update.role.as_deref())
        .checked(|r| sanitize_token("role", r, MAX_ROLE_LEN))?;
    let asked_callsign = FieldEdit::of(update.callsign.as_deref());
    let job_id = match FieldEdit::of(update.job_id.as_deref()) {
        // A caller that chose the id is told the rule. A writer nobody would answer has a task
        // key at hand, and its job id is computed from it.
        FieldEdit::Set(raw) if update.names == NamePolicy::Drop => {
            job_id_for_task(&raw).map_or(FieldEdit::Keep, FieldEdit::Set)
        }
        other => other.checked(job_id_from)?,
    };
    require_agent_sender(&provider)?;
    if let FieldEdit::Set(ref r) = asked_role {
        if is_reserved_steward_name(r) {
            require_role_not_steward(r)?;
        }
    }
    // Git allows hidden characters in a branch name, and the hook passes Git's own: such a branch
    // is left out, because failing here would lose the whole registration.
    let branch = update
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !identity::has_unseen_character(s))
        .map(|s| sanitize_token("branch", s, 256))
        .transpose()?;
    let turn_state = update
        .turn_state
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("running")
        .to_string();
    let end_reason = rich
        .end_reason
        .as_deref()
        .filter(|why| {
            (1..=32).contains(&why.len())
                && why.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
        .map(str::to_string);
    let transcript_path = update
        .transcript_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0') && s.len() <= 1024)
        .map(str::to_string);

    let model = rich
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("model", s, 128))
        .transpose()?;
    let availability = match rich
        .availability
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let lower = raw.to_ascii_lowercase();
            if !matches!(lower.as_str(), "available" | "busy" | "away") {
                return Err(CommandError::from(format!(
                    "availability must be 'available', 'busy', or 'away' (got '{raw}')"
                ))
                .into());
            }
            Some(lower)
        }
        None => None,
    };
    let current_task_id = FieldEdit::of(rich.current_task_id.as_deref())
        .checked(|s| sanitize_token("current_task_id", s, 128))?;
    let current_task_summary = FieldEdit::of(rich.current_task_summary.as_deref())
        .checked(|s| sanitize_token("current_task_summary", s, 512))?;
    let workspace_paths = rich
        .workspace_paths
        .as_deref()
        .map(sanitize_workspace_paths)
        .transpose()?;
    let artifact_dir = rich
        .artifact_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains('\0') && s.len() <= 1024)
        .map(str::to_string);

    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    // What this update does to `peers`, without changing them. Decided once without the lock,
    // to find the heartbeat that has nothing to write, and again under it for a real write.
    let decide = |peers: &[PeerRecord], now: u64| -> Result<PeerChange, PeerWriteError> {
        let gave_up =
            |p: &PeerRecord| now.saturating_sub(p.updated_at_ms) >= NAME_HELD_MS && is_dead(p);
        let gave_up: &dyn Fn(&PeerRecord) -> bool = &gave_up;
        // A session's id is its own, so another peer's role that spells it gives way. Only an id
        // that is a session's beyond doubt has that right: a UUID, or one the host itself wrote.
        let claimed_role = |p: &PeerRecord| {
            asked_sid.as_deref().is_some_and(|sid| {
                (update.names == NamePolicy::Drop
                    || crate::workbench::terminal_command::is_canonical_uuid(sid))
                    && p.provider_session_id.as_deref() != Some(sid)
                    && p.role
                        .as_deref()
                        .is_some_and(|role| names_session(role, &provider, sid))
            })
        };
        let has_session = |p: &PeerRecord, sid: &Option<String>| {
            sid.as_deref()
                .is_some_and(|sid| is_session_of(p, &provider, sid))
        };
        // What dead peers lose to these ids. It is part of this write: a record left with the id
        // would still be found first by it.
        let mut host_drops: BTreeSet<usize> = BTreeSet::new();
        let mut host_unnamed: BTreeSet<usize> = BTreeSet::new();
        // Exact ids are resolved first, so a new one a caller names may not spell a name another
        // peer already answers to: it would take that peer's mail. Two peers may give one pane or
        // run, since several agents can run in it. A writer nobody answers has these ids from the
        // host and always keeps them. Otherwise an agent could part a session from its identity by
        // taking that session's id as its own role.
        let mut host_id = |field: &'static str,
                           asked: &Option<String>,
                           held: &dyn Fn(&PeerRecord) -> Option<&String>|
         -> Result<Option<String>, PeerWriteError> {
            let Some(id) = asked else { return Ok(None) };
            if update.names == NamePolicy::Drop {
                return Ok(Some(id.clone()));
            }
            // The records this update is about, as `by_binding` below: another agent in the same
            // pane is not one of them, and its names stay its own.
            let own = |p: &PeerRecord| {
                asked_id.as_deref() == Some(p.peer_id.as_str())
                    || has_session(p, &asked_sid)
                    || (asked_term.is_some()
                        && asked_sid.is_none()
                        && p.terminal_session_id == asked_term
                        && providers_match(&p.provider, &provider))
            };
            let mut guard = NameGuard {
                peers,
                own: peers
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| {
                        own(p)
                            || held(p) == Some(id)
                            || identity::only_runs_in(p, id)
                            || claimed_role(p)
                    })
                    .map(|(i, _)| i)
                    .collect(),
                policy: NamePolicy::Refuse,
                is_dead: gave_up,
                drops: BTreeSet::new(),
                unnamed: BTreeSet::new(),
            };
            let admitted = guard.admit(field, id, NameUse::Id, 128)?;
            host_drops.extend(guard.drops);
            host_unnamed.extend(guard.unnamed);
            Ok(admitted)
        };
        let provider_sid = host_id("provider_session_id", &asked_sid, &|p| {
            p.provider_session_id.as_ref()
        })?;
        let term_sid = host_id("terminal_session_id", &asked_term, &|p| {
            p.terminal_session_id.as_ref()
        })?;
        let run_id = host_id("run_id", &asked_run, &|p| p.run_id.as_ref())?;

        let by_binding = |p: &PeerRecord| {
            has_session(p, &provider_sid)
                || (term_sid.is_some()
                    && provider_sid.is_none()
                    && p.terminal_session_id == term_sid
                    && providers_match(&p.provider, &provider))
        };
        let mut guard = NameGuard {
            peers,
            own: peers
                .iter()
                .enumerate()
                .filter(|(_, p)| asked_id.as_deref() == Some(&p.peer_id) || by_binding(p))
                .map(|(i, _)| i)
                .collect(),
            policy: update.names,
            is_dead: gave_up,
            drops: host_drops,
            unnamed: host_unnamed,
        };
        let chosen_id = match asked_id.as_deref() {
            None => None,
            Some(id) if peers.iter().any(|p| p.peer_id == id) => Some(id.to_string()),
            Some(id) => {
                // A name that reads as a selector is the guard's to refuse, with the reason a
                // registration gives for any other name.
                if !identity::has_unseen_character(id) && identity::reserved_selector(id).is_none()
                {
                    require_agent_sender(id)?;
                }
                guard.admit("peer_id", id, NameUse::Id, 128)?
            }
        };
        let derived_id = if let Some(ref sid) = provider_sid {
            fitted_peer_id(format!("{provider}:{sid}"))
        } else if let Some(ref tid) = term_sid {
            fitted_peer_id(format!("{provider}:{tid}"))
        } else if let Some(pid) = update.pid {
            format!("{provider}:pid-{pid}")
        } else if let Some(ref id) = chosen_id {
            id.clone()
        } else {
            return Err(CommandError::from(
                "peer registration requires peer_id, provider_session_id, terminal_session_id, or pid",
            )
            .into());
        };
        let wanted_id = chosen_id.clone().unwrap_or_else(|| derived_id.clone());
        // An update that knows only the process: the peer keeps being that peer after it was
        // renamed, or was given another id because this one was taken.
        let by_process = |p: &PeerRecord| {
            asked_id.is_none()
                && provider_sid.is_none()
                && term_sid.is_none()
                && p.pid == update.pid
                && p.proc_start_ns == update.proc_start_ns
                && providers_match(&p.provider, &provider)
                && (p.former_ids.contains(&derived_id)
                    || p.peer_id
                        .strip_prefix(derived_id.as_str())
                        .is_some_and(|rest| rest.starts_with('-')))
        };
        let matches_update =
            |p: &PeerRecord| p.peer_id == wanted_id || by_binding(p) || by_process(p);

        if let Some(w) = writer {
            // Every record the update matches by any key is checked, not just the one that is
            // merged: a role record that sorts first must not shield a bound one.
            let matched: Vec<&PeerRecord> = peers.iter().filter(|p| matches_update(p)).collect();
            let binds = PeerBinding {
                session: provider_sid.is_some(),
                terminal: term_sid.is_some(),
                run: run_id.is_some(),
                process: update.pid.is_some() || update.proc_start_ns.is_some(),
            };
            if let Some(refusal) = peer_write_refusal(
                w,
                &matched,
                provider_sid.as_deref(),
                binds,
                update.auto_wake,
            ) {
                return Err(refusal);
            }
        }

        // Several records can match. The one the caller names is merged; without a name, the
        // one somebody chose an id for, over the session's automatic one.
        let matched: Vec<usize> = peers
            .iter()
            .enumerate()
            .filter(|(_, p)| matches_update(p))
            .map(|(i, _)| i)
            .collect();
        let target = matched
            .iter()
            .copied()
            .find(|&i| chosen_id.as_deref() == Some(&peers[i].peer_id))
            .or_else(|| {
                matched
                    .iter()
                    .copied()
                    .find(|&i| peers[i].peer_id != derived_id)
            })
            .or_else(|| matched.first().copied());
        let prev = target.map(|i| &peers[i]);
        guard.own.extend(target);
        let unroled: BTreeSet<usize> = peers
            .iter()
            .enumerate()
            .filter(|(i, p)| Some(*i) != target && claimed_role(p))
            .map(|(i, _)| i)
            .collect();
        // Nobody chose this id, but another peer can answer to it all the same: it was that peer's
        // before a rename. A writer nobody answers registers under one like it.
        let derived_id = if chosen_id.is_none() && matched.is_empty() {
            let kept = std::mem::take(&mut guard.own);
            guard.own = kept.union(&unroled).copied().collect();
            let admitted = guard.admit("peer_id", &derived_id, NameUse::Id, 128)?;
            guard.own = kept;
            admitted
                .or_else(|| {
                    first_free(&derived_id, 128, &|name| {
                        peers
                            .iter()
                            .any(|p| name_clash(p, name, NameUse::Id).is_some())
                    })
                })
                .unwrap_or(derived_id)
        } else {
            derived_id
        };

        let role = match &asked_role {
            FieldEdit::Set(name) if prev.is_none_or(|p| p.role.as_ref() != Some(name)) => guard
                .admit("role", name, NameUse::Role, MAX_ROLE_LEN)?
                .map_or(FieldEdit::Keep, FieldEdit::Set),
            other => other.clone(),
        }
        .merged(prev.and_then(|p| p.role.as_ref()));
        let held_callsign = prev.and_then(|p| p.callsign.as_ref());
        let callsign = match &asked_callsign {
            FieldEdit::Set(name)
                if held_callsign.is_none_or(|held| !held.eq_ignore_ascii_case(name)) =>
            {
                guard
                    .admit(
                        "callsign",
                        name,
                        NameUse::Callsign,
                        identity::MAX_CALLSIGN_LEN,
                    )?
                    .or_else(|| held_callsign.cloned())
            }
            FieldEdit::Clear => None,
            _ => held_callsign.cloned(),
        };

        let mut next = PeerRecord {
            // An update that names no id never renames: the id may be one somebody chose, and
            // mail, handoffs and claims are filed under it.
            peer_id: chosen_id
                .clone()
                .or_else(|| prev.map(|p| p.peer_id.clone()))
                .unwrap_or_else(|| derived_id.clone()),
            provider: provider.clone(),
            surface: match prev {
                Some(p) if update.surface.trim().is_empty() => p.surface.clone(),
                _ => surface.clone(),
            },
            provider_session_id: provider_sid
                .clone()
                .or_else(|| prev.and_then(|p| p.provider_session_id.clone())),
            terminal_session_id: term_sid
                .clone()
                .or_else(|| prev.and_then(|p| p.terminal_session_id.clone())),
            run_id: run_id
                .clone()
                .or_else(|| prev.and_then(|p| p.run_id.clone())),
            worktree_path: match prev {
                Some(p) if explicit_wt.is_empty() && !p.worktree_path.trim().is_empty() => {
                    p.worktree_path.clone()
                }
                _ => worktree_clean.clone(),
            },
            branch: branch
                .clone()
                .or_else(|| prev.and_then(|p| p.branch.clone())),
            role,
            callsign,
            job_id: job_id.merged(prev.and_then(|p| p.job_id.as_ref())),
            former_ids: Vec::new(),
            turn_state: match prev {
                Some(p) if update.turn_state.is_none() => p.turn_state.clone(),
                _ => turn_state.clone(),
            },
            // Said of the end this update reports, so any other state clears it.
            end_reason: match prev {
                Some(p) if update.turn_state.is_none() => p.end_reason.clone(),
                _ => end_reason.clone().filter(|_| turn_state == "exited"),
            },
            auto_wake: update
                .auto_wake
                .unwrap_or_else(|| prev.is_some_and(|p| p.auto_wake)),
            pid: update.pid.or_else(|| prev.and_then(|p| p.pid)),
            proc_start_ns: update
                .proc_start_ns
                .or_else(|| prev.and_then(|p| p.proc_start_ns)),
            proc_identity: match prev {
                Some(p) => merged_proc_identity(p, &update),
                None => update.proc_identity.clone(),
            },
            transcript_path: transcript_path
                .clone()
                .or_else(|| prev.and_then(|p| p.transcript_path.clone())),
            skills: prev.map(|p| p.skills.clone()).unwrap_or_default(),
            status_note: prev.and_then(|p| p.status_note.clone()),
            updated_at_ms: now,
            capabilities: rich
                .capabilities
                .clone()
                .or_else(|| prev.and_then(|p| p.capabilities.clone())),
            model: model.clone().or_else(|| prev.and_then(|p| p.model.clone())),
            availability: availability
                .clone()
                .or_else(|| prev.and_then(|p| p.availability.clone())),
            current_task_id: current_task_id.merged(prev.and_then(|p| p.current_task_id.as_ref())),
            current_task_summary: current_task_summary
                .merged(prev.and_then(|p| p.current_task_summary.as_ref())),
            workspace_paths: workspace_paths
                .clone()
                .or_else(|| prev.map(|p| p.workspace_paths.clone()))
                .unwrap_or_default(),
            artifact_dir: artifact_dir
                .clone()
                .or_else(|| prev.and_then(|p| p.artifact_dir.clone())),
        };
        // One session is one peer: a second record for it, such as the automatic one beside the
        // one somebody named, ends here and leaves its id behind.
        let twins: Vec<usize> = matched
            .iter()
            .copied()
            .filter(|&i| Some(i) != target && has_session(&peers[i], &next.provider_session_id))
            .collect();
        next.former_ids = merged_former_ids(&next, twins.iter().map(|&i| &peers[i]).chain(prev));
        guard.drops.extend(twins);
        if next.callsign.is_none() {
            let taken = |name: &str| {
                peers.iter().enumerate().any(|(i, p)| {
                    Some(i) != target
                        && !guard.drops.contains(&i)
                        && name_clash(p, name, NameUse::Callsign).is_some()
                }) || next.role.as_deref() == Some(name)
            };
            next.callsign = Some(derived_callsign(&next.peer_id, &taken));
        }

        let alone = guard.drops.is_empty() && guard.unnamed.is_empty() && unroled.is_empty();
        if let Some(prev) = prev.filter(|_| alone) {
            let mut next_cmp = next.clone();
            next_cmp.updated_at_ms = prev.updated_at_ms;
            if &next_cmp == prev
                && now.saturating_sub(prev.updated_at_ms) < PEER_HEARTBEAT_WRITE_MIN_MS
            {
                return Ok(PeerChange::Unchanged(Box::new(next_cmp)));
            }
        }
        Ok(PeerChange::Write(Box::new(PeerEdit {
            record: next,
            replaces: target,
            drops: guard.drops,
            unnamed: guard.unnamed,
            unroled,
        })))
    };

    // Hooks heartbeat on every tool call, almost always with nothing to write, so that case is
    // answered without queueing on `.bus.lock`. Writers replace peers.json by rename, so the
    // read is never torn. Anything else, an unreadable file or a refusal included, is settled
    // under the lock below.
    let peers_path = lanes_dir.join(PEERS_FILE);
    ensure_private_lanes_dir(&lanes_dir, true)?;
    if let Ok(state) = read_json_bounded::<PeersState>(&peers_path, 4 * 1024 * 1024) {
        if let Ok(PeerChange::Unchanged(record)) = decide(&state.peers, now_epoch_ms()) {
            sweep_stale_lane_temps(&lanes_dir);
            return Ok(*record);
        }
    }

    with_bus_lock(&lanes_dir, true, || {
        let mut state: PeersState = read_json_bounded(&peers_path, 4 * 1024 * 1024)?;
        let now = now_epoch_ms();
        if let (Some(id), Some(sid)) = (&asked_id, &asked_sid) {
            // Without a writer, only a caller that chose the name: a hook or the app gives none.
            if writer.is_some() || update.names == NamePolicy::Refuse {
                free_id_of_ended_peers(&mut state.peers, writer, id, sid);
            }
        }
        let edit = match decide(&state.peers, now) {
            Err(refusal) => return Ok(Err(refusal)),
            Ok(PeerChange::Unchanged(record)) => return Ok(Ok(*record)),
            Ok(PeerChange::Write(edit)) => *edit,
        };
        let PeerEdit {
            record,
            replaces,
            drops,
            unnamed,
            unroled,
        } = edit;
        for &i in &unnamed {
            state.peers[i].callsign = None;
        }
        for &i in &unroled {
            state.peers[i].role = None;
        }
        let earlier_id = replaces.map(|i| state.peers[i].peer_id.clone());
        if let (Some(PeerWriter::Process { .. }), Some(i)) = (writer, replaces) {
            lanes_follow_session(&lanes_dir, &state.peers[i], &record)?;
        }
        let mut index = 0usize;
        state.peers.retain(|_| {
            let gone = Some(index) == replaces || drops.contains(&index);
            index += 1;
            !gone
        });
        // Pruned before the cap is judged: evicting first would push out a live peer to keep a
        // record that this same write then finds dead.
        prune_dead_peers(&mut state.peers, &record.peer_id, now, is_dead);
        make_room_for_peer(&mut state.peers, is_dead);
        state.peers.push(record.clone());
        state.peers.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
        fill_callsigns(state.peers.iter_mut());
        let bytes = extras::encode(
            &peers_path,
            STATE_FILE_CAP,
            &state,
            earlier_id
                .as_deref()
                .map(|old| (old, record.peer_id.as_str())),
        )?;
        write_ephemeral_atomic(&peers_path, &bytes).map_err(|e| {
            CommandError::from(format!("cannot write {}: {e}", peers_path.display()))
        })?;
        Ok(Ok(record))
    })?
}

/// Frees `peer_id` for an agent that gives `session` as its own, where the peer that had it has
/// ended: the session it is bound to is over for good. The claims made for the id since then wait
/// for the next agent under it, and a record that stayed would keep them from it. Nothing else in
/// the record is about the new agent, so it goes as a whole; one that had the id before a rename
/// loses that id alone. The ended session is not to be had this way: a record that has `session`
/// and is not the writer's keeps the id closed. An agent that is not recorded yet has no `writer`.
///
/// A record without a process cannot show that its agent has ended. An agent that is not recorded
/// yet gets its id all the same, once its caller has seen that nobody runs there, and then nothing
/// else of it either. A record without a session stays as it is: a lead or the app made it for an
/// agent that is still to come, whose role, run and terminal it names.
fn free_id_of_ended_peers(
    peers: &mut Vec<PeerRecord>,
    writer: Option<&PeerWriter>,
    peer_id: &str,
    session: &str,
) {
    let mine = match writer {
        Some(PeerWriter::Session {
            provider_session_id,
        }) => std::slice::from_ref(provider_session_id),
        Some(PeerWriter::Process {
            provider_session_ids,
        }) => provider_session_ids.as_slice(),
        None => &[],
        Some(PeerWriter::Person | PeerWriter::Unproven) => return,
    };
    let is_mine = |held: &str| mine.iter().any(|own| own.trim().eq_ignore_ascii_case(held));
    let another_has =
        |p: &PeerRecord| p.provider_session_id.as_deref() == Some(session) && !is_mine(session);
    if peers.iter().any(another_has) {
        return;
    }
    let had_id = |p: &PeerRecord| p.peer_id == peer_id || p.former_ids.iter().any(|f| f == peer_id);
    let mut ended = peers
        .iter()
        .map(|p| {
            had_id(p)
                && p.provider_session_id
                    .as_deref()
                    .is_some_and(|held| held != session && !is_mine(held))
                && (peer_has_ended(peers, p)
                    || (writer.is_none() && p.peer_id == peer_id && p.proc_start_ns.is_none()))
        })
        .collect::<Vec<_>>()
        .into_iter();
    peers.retain_mut(|p| {
        if ended.next() != Some(true) {
            return true;
        }
        p.former_ids.retain(|former| former != peer_id);
        p.peer_id != peer_id
    });
}

/// Gives the claims an agent made in the session `earlier` had to the one `now` has. Its process
/// says that it runs that session instead, so the claims are still its own; left with the old
/// session they would be nobody's, and the next kickoff to the name would replace them. Runs under
/// `.bus.lock`.
fn lanes_follow_session(
    lanes_dir: &Path,
    earlier: &PeerRecord,
    now: &PeerRecord,
) -> Result<(), CommandError> {
    let (Some(old), Some(new)) = (&earlier.provider_session_id, &now.provider_session_id) else {
        return Ok(());
    };
    let claims_path = lanes_dir.join(CLAIMS_FILE);
    if old == new || !claims_path.is_file() {
        return Ok(());
    }
    let mut state: ClaimsState = read_json_bounded(&claims_path, 4 * 1024 * 1024)?;
    let mut moved = false;
    for lane in &mut state.lanes {
        if lane.session_id.as_ref() == Some(old) {
            lane.session_id = Some(new.clone());
            moved = true;
        }
    }
    if !moved {
        return Ok(());
    }
    let bytes = extras::encode(&claims_path, STATE_FILE_CAP, &state, None)?;
    write_durable_atomic_0600(&claims_path, &bytes)
        .map_err(|e| CommandError::from(format!("cannot write {}: {e}", claims_path.display())))
}

/// Most capability tokens a peer may advertise.
pub const MAX_PEER_CAPABILITIES: usize = 16;
/// Longest skill token, in bytes.
pub const MAX_CAPABILITY_LEN: usize = 32;
/// Longest `status_note`, in characters.
pub const MAX_STATUS_NOTE_CHARS: usize = 280;
/// Longest `model`, in bytes.
pub const MAX_PEER_MODEL_LEN: usize = 64;

/// Optional presence a peer advertises about itself, applied by [`update_peer_presence`].
/// Everything in it is the peer's own, untrusted, claim: it is bounded and sanitized here and
/// only ever displayed, never used to grant anything. `None` leaves a field as it was; an empty
/// value clears it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PeerPresence {
    pub model: Option<String>,
    pub skills: Option<Vec<String>>,
    pub status_note: Option<String>,
}

impl PeerPresence {
    /// Whether the update changes anything.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.model.is_none() && self.skills.is_none() && self.status_note.is_none()
    }

    /// Bounds and sanitizes every field, refusing what cannot be made safe (a control character
    /// or an over-long model, a malformed or over-numerous capability list). A note is cut to
    /// [`MAX_STATUS_NOTE_CHARS`] with control characters and runs of whitespace flattened.
    pub fn sanitized(self) -> Result<Self, CommandError> {
        let model = match self.model.as_deref().map(str::trim) {
            None => None,
            Some("") => Some(String::new()),
            Some(m) => {
                if m.chars().any(char::is_control) {
                    return Err(CommandError::from(
                        "model must not contain control characters",
                    ));
                }
                Some(sanitize_token("model", m, MAX_PEER_MODEL_LEN)?)
            }
        };
        let skills = match self.skills {
            None => None,
            Some(list) => {
                if list.len() > MAX_PEER_CAPABILITIES * 2 {
                    return Err(CommandError::from(format!(
                        "skills exceeds maximum of {MAX_PEER_CAPABILITIES} items"
                    )));
                }
                let mut set = BTreeSet::new();
                for raw in &list {
                    let token = raw.trim().to_ascii_lowercase();
                    if token.is_empty() {
                        continue;
                    }
                    let valid = token.len() <= MAX_CAPABILITY_LEN
                        && token.bytes().all(|b| {
                            b.is_ascii_lowercase()
                                || b.is_ascii_digit()
                                || matches!(b, b'-' | b'_' | b'.' | b':' | b'/' | b'+')
                        });
                    if !valid {
                        return Err(CommandError::from(format!(
                            "skill '{}' must be 1 to {MAX_CAPABILITY_LEN} characters of a-z, 0-9, '-', '_', '.', ':', '/' or '+'",
                            raw.chars().take(40).collect::<String>()
                        )));
                    }
                    set.insert(token);
                }
                if set.len() > MAX_PEER_CAPABILITIES {
                    return Err(CommandError::from(format!(
                        "skills exceeds maximum of {MAX_PEER_CAPABILITIES} distinct items"
                    )));
                }
                Some(set.into_iter().collect())
            }
        };
        let status_note = self.status_note.map(|note| {
            let flat: String = note
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            flat.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(MAX_STATUS_NOTE_CHARS)
                .collect::<String>()
                .trim_end()
                .to_string()
        });
        Ok(Self {
            model,
            skills,
            status_note,
        })
    }
}

/// Applies a presence update (sanitized here) to the record `peer_id`, under the bus lock, and
/// returns the record. `PeerUpsert` stays as it is so no existing caller changes; a
/// registration that carries presence upserts first and then calls this.
pub fn update_peer_presence(
    repo_path: &str,
    peer_id: &str,
    presence: PeerPresence,
) -> Result<PeerRecord, CommandError> {
    let presence = presence.sanitized()?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let peers_path = lanes_dir.join(PEERS_FILE);
        let mut state: PeersState = read_json_bounded(&peers_path, 4 * 1024 * 1024)?;
        let Some(record) = state.peers.iter_mut().find(|p| p.peer_id == peer_id) else {
            return Err(CommandError::from(format!(
                "peer_not_found: no registered peer '{peer_id}'"
            )));
        };
        let before = record.clone();
        if let Some(model) = presence.model.clone() {
            record.model = (!model.is_empty()).then_some(model);
        }
        if let Some(skills) = presence.skills.clone() {
            record.skills = skills;
        }
        if let Some(note) = presence.status_note.clone() {
            record.status_note = (!note.is_empty()).then_some(note);
        }
        if *record == before {
            return Ok(before);
        }
        record.updated_at_ms = now_epoch_ms();
        let updated = record.clone();
        let bytes = extras::encode(&peers_path, STATE_FILE_CAP, &state, None)?;
        write_ephemeral_atomic(&peers_path, &bytes).map_err(|e| {
            CommandError::from(format!("cannot write {}: {e}", peers_path.display()))
        })?;
        Ok(updated)
    })
}

/// The records in `peers.json` exactly as stored: no liveness reconciliation and no
/// process-scanned sessions, so a caller can tell a hook- or tool-registered peer from one that
/// only a scan found. Read-only and cheap.
pub fn list_stored_peers(repo_path: &str) -> Result<Vec<PeerRecord>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let state: PeersState = with_bus_lock(&lanes_dir, false, || {
        read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)
    })?;
    Ok(state.peers)
}

/// Posts the notice that a message the sender addressed was never read: a row of kind
/// [`DELIVERY_NOTICE_KIND`] from [`DELIVERY_NOTICE_SENDER`] to `to_agent`. Both names are reserved,
/// so this is the only way such a row gets on the bus. It carries no hop of its own and is
/// skipped when a thread's hop is derived (it uses none of the thread's budget and cannot reset
/// it), and it is idempotent on `msg_id`: an exact retry returns the row already stored. `job_id` is
/// the job of the message it is about, so a sender that reads its inbox by job finds it.
pub fn post_delivery_notice(
    repo_path: &str,
    to_agent: &str,
    thread_key: Option<&str>,
    job_id: Option<&str>,
    body: &str,
    msg_id: &str,
) -> Result<AgentBusMessage, CommandError> {
    post_message_locked(
        repo_path,
        MessageOrigin::Agent,
        DELIVERY_NOTICE_SENDER,
        Some(to_agent),
        thread_key,
        DELIVERY_NOTICE_KIND,
        body,
        None,
        Some(msg_id),
        None,
        1,
        DEFAULT_MAX_HOPS,
        false,
        true,
        MessageLabels {
            job_id: job_id.map(str::to_string),
            ..MessageLabels::default()
        },
        None,
        None,
    )
}

/// Who is writing a peer record. See [`upsert_peer_as`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerWriter {
    /// A person in the GitPulse UI: may write any record.
    Person,
    /// The agent session that holds `provider_session_id`: may write only its own record.
    Session { provider_session_id: String },
    /// An agent process that runs one session after another and is recorded under each of
    /// `provider_session_ids`: may write those records, and give one the session it runs now when
    /// no record holds that session.
    Process { provider_session_ids: Vec<String> },
    /// A caller whose identity is not proven: may create a record or update one that no session
    /// owns, and may never set `auto_wake`.
    Unproven,
}

/// Why [`upsert_peer_as`] refused a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerWriteError {
    OwnedByAnotherSession {
        peer_id: String,
    },
    SessionMismatch,
    UnprovenAutoWake,
    /// Another peer already answers to a name the update asks for.
    NameTaken {
        field: &'static str,
        name: String,
        /// How the holder has it: `id`, `callsign`, `role` or `branch`.
        held_as: &'static str,
        holder: String,
        /// A name like it that nobody has.
        suggestion: Option<String>,
    },
    /// The update asks for text that cannot be a name at all.
    NameRefused {
        field: &'static str,
        name: String,
        why: &'static str,
    },
    /// An unproven caller tried to set a session, terminal, run or process binding.
    UnprovenBinding,
    Bus(CommandError),
}

impl PeerWriteError {
    #[must_use]
    pub fn into_command_error(self) -> CommandError {
        match self {
            Self::OwnedByAnotherSession { peer_id } => CommandError::from(format!(
                "peer record {peer_id} is bound to another session; only that session or the person may change it"
            )),
            Self::SessionMismatch => CommandError::from(
                "a session may only write the peer record for its own provider_session_id",
            ),
            Self::UnprovenBinding => CommandError::from(
                "an unproven caller may not set provider_session_id, terminal_session_id, run_id or pid",
            ),
            Self::NameTaken {
                field,
                name,
                held_as,
                holder,
                suggestion,
            } => CommandError::from(format!(
                "name_taken: {field} '{name}' is already the {held_as} of peer {holder}{}",
                suggestion
                    .map(|free| format!("; '{free}' is free"))
                    .unwrap_or_default()
            )),
            Self::NameRefused { field, name, why } => {
                CommandError::from(format!("name_refused: {field} '{name}' {why}"))
            }
            Self::UnprovenAutoWake => CommandError::from(
                "an unproven caller may not set auto_wake; the session itself or the person opts in",
            ),
            Self::Bus(e) => e,
        }
    }
}

impl From<CommandError> for PeerWriteError {
    fn from(e: CommandError) -> Self {
        Self::Bus(e)
    }
}

/// Which identity-bearing fields an update sets.
#[derive(Debug, Clone, Copy)]
struct PeerBinding {
    session: bool,
    terminal: bool,
    run: bool,
    process: bool,
}

impl PeerBinding {
    fn any(self) -> bool {
        self.session || self.terminal || self.run || self.process
    }
}

/// Why `writer` may not apply an update to the records it `matched` (every record any of its
/// keys selects), or `None` when it may. A record bound to a `provider_session_id` belongs to
/// that session: anyone else is refused outright, never merged into it. An unproven writer may
/// not set a session, terminal, run or process binding at all, because that is how a record
/// would be redirected to, or a session id squatted by, a caller nobody has identified.
fn peer_write_refusal(
    writer: &PeerWriter,
    matched: &[&PeerRecord],
    update_session_id: Option<&str>,
    binds: PeerBinding,
    auto_wake: Option<bool>,
) -> Option<PeerWriteError> {
    let foreign = |mine: &[String]| {
        matched.iter().find_map(|p| {
            let owner = p.provider_session_id.as_ref()?;
            (!mine.contains(owner)).then(|| PeerWriteError::OwnedByAnotherSession {
                peer_id: p.peer_id.clone(),
            })
        })
    };
    match writer {
        PeerWriter::Person => None,
        PeerWriter::Session {
            provider_session_id,
        } => {
            let me = provider_session_id.trim().to_ascii_lowercase();
            if update_session_id.is_some_and(|s| s != me) {
                return Some(PeerWriteError::SessionMismatch);
            }
            foreign(&[me])
        }
        PeerWriter::Process {
            provider_session_ids,
        } => foreign(provider_session_ids),
        PeerWriter::Unproven => foreign(&[])
            .or_else(|| binds.any().then_some(PeerWriteError::UnprovenBinding))
            .or_else(|| (auto_wake == Some(true)).then_some(PeerWriteError::UnprovenAutoWake)),
    }
}

/// [`upsert_peer`] for a caller whose identity the server knows. A record bound to
/// `provider_session_id` S can have its pid, start, worktree, terminal binding and
/// `auto_wake` changed only by `Session { S }` or `Person`; any other writer gets a typed
/// refusal and the record is left as it was. `Unproven` may create a role-only record or update
/// one no session owns, and may never set `auto_wake` or any session, terminal, run or process
/// binding. Every record the update matches by any key is checked.
pub fn upsert_peer_as(
    repo_path: &str,
    update: PeerUpsert,
    writer: PeerWriter,
) -> Result<PeerRecord, PeerWriteError> {
    upsert_peer_checked(
        repo_path,
        PeerRichUpsert {
            base: update,
            ..Default::default()
        },
        Some(&writer),
    )
}

/// Returns `provider_session_id` recorded in `peers.json` for `run_id` when present.
pub(crate) fn peer_session_id_for_run(repo_path: &str, run_id: &str) -> Option<String> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path).ok()?;
    let peers_path = lanes_dir.join(PEERS_FILE);
    let state: PeersState = match with_bus_lock(&lanes_dir, false, || {
        read_json_bounded(&peers_path, 4 * 1024 * 1024)
    }) {
        Ok(state) => state,
        Err(err) => {
            log::warn!(
                target: "agent_bus",
                "peer_session_id_for_run could not read {}: {}",
                peers_path.display(),
                err.message()
            );
            return None;
        }
    };
    state
        .peers
        .into_iter()
        .filter(|p| p.run_id.as_deref() == Some(run_id))
        .max_by_key(|p| p.updated_at_ms)
        .and_then(|p| p.provider_session_id)
}

/// Removes matching peer record(s) from `peers.json` so a peer cleanly signs off
/// on wrap-up instead of lingering indefinitely (especially peers registered
/// without a `pid`). Matches by `peer_id`, `provider_session_id` (case-insensitive),
/// `terminal_session_id`, or `run_id`. Idempotent: returns the removed `peer_id`s
/// (empty if none matched).
pub fn deregister_peer(repo_path: &str, selector: &str) -> Result<Vec<String>, CommandError> {
    deregister_peer_checked(repo_path, selector, None).map_err(PeerWriteError::into_command_error)
}

/// [`deregister_peer`] enforcing caller identity binding via [`PeerWriter`] so one session
/// cannot deregister another session's bound peer record.
pub fn deregister_peer_as(
    repo_path: &str,
    selector: &str,
    writer: PeerWriter,
) -> Result<Vec<String>, PeerWriteError> {
    deregister_peer_checked(repo_path, selector, Some(&writer))
}

fn deregister_peer_checked(
    repo_path: &str,
    selector: &str,
    writer: Option<&PeerWriter>,
) -> Result<Vec<String>, PeerWriteError> {
    let clean = sanitize_token("peer_id", selector, 128)?;
    let clean_lower = clean.to_ascii_lowercase();
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let outcome = with_bus_lock(&lanes_dir, true, || {
        let peers_path = lanes_dir.join(PEERS_FILE);
        let mut state: PeersState = read_json_bounded(&peers_path, 4 * 1024 * 1024)?;
        let matches_selector = |p: &PeerRecord| {
            p.peer_id == clean
                || p.provider_session_id
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&clean_lower))
                || p.terminal_session_id.as_deref() == Some(clean.as_str())
                || p.run_id.as_deref() == Some(clean.as_str())
        };
        if let Some(w) = writer {
            let matched: Vec<&PeerRecord> =
                state.peers.iter().filter(|p| matches_selector(p)).collect();
            match w {
                PeerWriter::Person => {}
                PeerWriter::Session {
                    provider_session_id,
                } => {
                    let me = provider_session_id.trim().to_ascii_lowercase();
                    if uuid_suffix_if_canonical(&clean).is_some_and(|u| u != me) {
                        return Ok(Err(PeerWriteError::SessionMismatch));
                    }
                    if let Some(foreign) = matched.iter().find(|p| {
                        p.provider_session_id
                            .as_deref()
                            .is_some_and(|owner| owner != me)
                    }) {
                        return Ok(Err(PeerWriteError::OwnedByAnotherSession {
                            peer_id: foreign.peer_id.clone(),
                        }));
                    }
                }
                PeerWriter::Process {
                    provider_session_ids: mine,
                } => {
                    if uuid_suffix_if_canonical(&clean).is_some_and(|u| !mine.contains(&u)) {
                        return Ok(Err(PeerWriteError::SessionMismatch));
                    }
                    if let Some(foreign) = matched.iter().find(|p| {
                        p.provider_session_id
                            .as_ref()
                            .is_some_and(|owner| !mine.contains(owner))
                    }) {
                        return Ok(Err(PeerWriteError::OwnedByAnotherSession {
                            peer_id: foreign.peer_id.clone(),
                        }));
                    }
                }
                PeerWriter::Unproven => {
                    if let Some(foreign) = matched.iter().find(|p| p.provider_session_id.is_some())
                    {
                        return Ok(Err(PeerWriteError::OwnedByAnotherSession {
                            peer_id: foreign.peer_id.clone(),
                        }));
                    }
                }
            }
        }
        let mut removed = Vec::new();
        state.peers.retain(|p| {
            if matches_selector(p) {
                removed.push(p.peer_id.clone());
                false
            } else {
                true
            }
        });
        if !removed.is_empty() {
            let bytes = extras::encode(&peers_path, STATE_FILE_CAP, &state, None)?;
            write_ephemeral_atomic(&peers_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", peers_path.display()))
            })?;
        }
        Ok(Ok(removed))
    })?;
    outcome
}

/// Checks Verdict 1 Rule 3 for external Claude `Stop` `deliver`: returns true iff
/// `peers.json` holds a live record for `session_id` with `auto_wake == true`
/// and matching live `(pid, proc_start_ns)`.
pub(crate) fn is_external_peer_auto_wake_opted_in(repo_path: &str, session_id: &str) -> bool {
    let Ok(sid) = crate::agent_mailbox::session_key(session_id) else {
        return false;
    };
    let Ok((_repo, lanes_dir)) = lanes_dir_for_repo(repo_path) else {
        return false;
    };
    let peers_path = lanes_dir.join(PEERS_FILE);
    let state = match with_bus_lock(&lanes_dir, false, || {
        read_json_bounded::<PeersState>(&peers_path, 4 * 1024 * 1024)
    }) {
        Ok(state) => state,
        Err(err) => {
            log::warn!(
                target: "agent_bus",
                "is_external_peer_auto_wake_opted_in could not read {}: {}",
                peers_path.display(),
                err.message()
            );
            return false;
        }
    };
    state.peers.iter().any(|peer| {
        if !peer.auto_wake || peer.provider_session_id.as_deref() != Some(sid.as_str()) {
            return false;
        }
        let (Some(pid), Some(start_ns)) = (peer.pid, peer.proc_start_ns) else {
            return false;
        };
        matches!(
            crate::workbench::process_birth::recorded_liveness(
                pid,
                start_ns,
                peer.proc_identity.as_deref(),
                &crate::workbench::process_birth::running_since,
            ),
            crate::workbench::process_birth::Liveness::Alive
        )
    })
}

/// Reconciled peers and how completely they could be observed. A listing that could not look
/// everywhere says so here, so "could not look" never reads as "no peers" or "exited".
#[derive(Debug, Clone)]
pub struct PeerListing {
    pub peers: Vec<ReconciledPeer>,
    /// Whether `git worktree list` answered. When it did not, the checkouts came from the
    /// repository metadata ([`PeerListing::worktrees_source`] `"metadata"`) or only this
    /// checkout (`"this_checkout"`), which is a best effort.
    pub worktrees_ok: bool,
    pub worktrees_error: Option<String>,
    /// `"git"`, `"metadata"` or `"this_checkout"`: where the set of worktrees came from.
    pub worktrees_source: &'static str,
    /// Whether the live-session scan observed every agent kind. When it did not, a peer of an
    /// unobserved kind with no process of its own to probe is `"unknown"`, never `"exited"`.
    pub scan_ok: bool,
    pub scan_error: Option<String>,
    /// The other processes that run a listed peer's session, which are no peers: `--resume` can
    /// open one in two terminals.
    pub second_processes: Vec<SecondProcess>,
}

/// A process seen to run the session of a peer whose own process is another.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecondProcess {
    /// The peer the session is.
    pub peer_id: String,
    pub pid: u32,
    pub terminal_session_id: Option<String>,
    pub idle: bool,
}

/// Lists and reconciles all peers across all worktrees of `repo_path`. A caller that reports the
/// listing to someone uses [`list_reconciled_peers_reporting`], which says what could not be seen.
pub fn list_reconciled_peers(repo_path: &str) -> Result<Vec<ReconciledPeer>, CommandError> {
    list_reconciled_peers_reporting(repo_path).map(|listing| listing.peers)
}

/// [`list_reconciled_peers`] with how completely the worktrees and live sessions were observed.
pub fn list_reconciled_peers_reporting(repo_path: &str) -> Result<PeerListing, CommandError> {
    let agy_homes = crate::workbench::conversation::antigravity_homes();
    let live_obs = crate::insights::live_sessions::observe();
    list_reconciled_peers_with_tree(
        repo_path,
        &agy_homes,
        &live_obs,
        &crate::workbench::process_birth::running_since,
        &crate::workbench::conversation::has_saved_transcript,
        &procscan_parent_of,
        &list_worktrees_for_peers,
    )
}

/// [`list_reconciled_peers_reporting`] over a process scan and a worktree listing the caller
/// already made for something else, so that answering both costs one of each.
pub(crate) fn list_reconciled_peers_beside(
    repo_path: &str,
    observation: &crate::insights::live_sessions::Observation,
    list_worktrees: &dyn Fn(&str) -> Result<Vec<WorktreeInfo>, CommandError>,
) -> Result<PeerListing, CommandError> {
    list_reconciled_peers_with_tree(
        repo_path,
        &crate::workbench::conversation::antigravity_homes(),
        observation,
        &crate::workbench::process_birth::running_since,
        &crate::workbench::conversation::has_saved_transcript,
        &procscan_parent_of,
        list_worktrees,
    )
}

/// The reconciliation with stand-in probes and a fresh scan, for tests.
#[cfg(test)]
pub(crate) fn list_reconciled_peers_with(
    repo_path: &str,
    agy_homes: &[PathBuf],
    alive_probe: &dyn Fn(u32, u128) -> crate::workbench::process_birth::Liveness,
    has_transcript: &dyn Fn(&str, &str) -> bool,
) -> Result<Vec<ReconciledPeer>, CommandError> {
    let live_obs = crate::insights::live_sessions::observe();
    list_reconciled_peers_from_observation(
        repo_path,
        agy_homes,
        &live_obs,
        alive_probe,
        has_transcript,
    )
}

/// The reconciliation over a given scan, with stand-in probes, for tests.
#[cfg(test)]
pub(crate) fn list_reconciled_peers_from_observation(
    repo_path: &str,
    agy_homes: &[PathBuf],
    live_obs: &crate::insights::live_sessions::Observation,
    alive_probe: &dyn Fn(u32, u128) -> crate::workbench::process_birth::Liveness,
    has_transcript: &dyn Fn(&str, &str) -> bool,
) -> Result<Vec<ReconciledPeer>, CommandError> {
    list_reconciled_peers_with_tree(
        repo_path,
        agy_homes,
        live_obs,
        alive_probe,
        has_transcript,
        &procscan_parent_of,
        &list_worktrees_for_peers,
    )
    .map(|listing| listing.peers)
}

/// The start of a scanned process as a caller's own is read (`birth_ns`), so that the two can be
/// compared exactly. The scan counts in microseconds and Windows in tenths of one: the finer
/// reading is taken only when it is of the start the scan saw, never that of a reused pid.
fn scanned_start_ns(pid: u32, start_us: u64, birth_ns: impl Fn(u32) -> Option<u64>) -> u64 {
    birth_ns(pid)
        .filter(|ns| ns / 1_000 == start_us)
        .unwrap_or_else(|| start_us.saturating_mul(1_000))
}

/// [`scanned_start_ns`] of a scanned session, when the scan saw its start.
fn session_start_ns(sess: &crate::insights::LiveSession) -> Option<u64> {
    sess.start_us.map(|us| {
        scanned_start_ns(
            sess.pid,
            us,
            crate::workbench::process_birth::started_unix_nanos,
        )
    })
}

/// Whether a start stamp recorded for a scanned pid is that of the process the scan saw in it, as
/// far as both are known.
fn same_start(stored_ns: Option<u64>, sess: &crate::insights::LiveSession) -> bool {
    match (stored_ns, sess.start_us) {
        (Some(stored_ns), Some(live_us)) => stored_ns / 1_000 == live_us,
        _ => true,
    }
}

/// Where a scanned session runs and what its agent is doing, as far as the scan knows.
fn seen_session(sess: &crate::insights::LiveSession) -> SeenSession {
    SeenSession {
        process: None,
        terminal_session_id: sess.terminal_session_id.clone().or_else(|| {
            sess.tree
                .as_deref()
                .and_then(|t| t.strip_prefix("session:"))
                .map(str::to_string)
        }),
        // Only Claude Code has a registry that says. Of an Antigravity conversation, the scan calls
        // every one idle whose process is alive, also those the process has left for another.
        turn_state: Some(crate::insights::live_sessions::normalize_registry_status(
            &sess.status,
        ))
        .filter(|state| sess.kind == "claude" && *state != "unknown"),
        outlives_session: false,
        leftover: false,
    }
}

/// Whether the process `peer` records may still be the one that runs session `sid`. `seen` is the
/// session the scan found in that pid. Anything not known to be otherwise counts as yes, so a
/// second process with the same session id is not taken for the peer while the first is there.
fn recorded_process_may_run(
    peer: &PeerRecord,
    sid: &str,
    seen: Option<&crate::insights::LiveSession>,
    alive_probe: &dyn Fn(u32, u128) -> crate::workbench::process_birth::Liveness,
) -> bool {
    let Some(pid) = peer.pid else { return false };
    if let Some(seen) = seen.filter(|seen| same_start(peer.proc_start_ns, seen)) {
        return seen
            .session_id
            .as_deref()
            .is_none_or(|runs| runs.eq_ignore_ascii_case(sid));
    }
    peer.proc_start_ns.is_some_and(|start_ns| {
        !matches!(
            crate::workbench::process_birth::recorded_liveness(
                pid,
                start_ns,
                peer.proc_identity.as_deref(),
                alive_probe,
            ),
            crate::workbench::process_birth::Liveness::Gone
        )
    })
}

/// The parent of `pid` and the parent's start time in microseconds, from the process table.
fn procscan_parent_of(pid: u32) -> Option<(u32, u64)> {
    let pid = i32::try_from(pid).ok()?;
    crate::sysload::procscan::parent_of(pid)
        .and_then(|(ppid, start_us)| Some((u32::try_from(ppid).ok()?, start_us)))
}

#[cfg(test)]
type WorktreeLister = dyn Fn(&str) -> Result<Vec<WorktreeInfo>, CommandError>;

#[cfg(test)]
thread_local! {
    /// Worktree listings the peer reconciliation started on this thread.
    static PEER_LISTINGS_STARTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// A stand-in for `git worktree list` on this thread.
    static PEER_LISTER_OVERRIDE: std::cell::RefCell<Option<Box<WorktreeLister>>> =
        const { std::cell::RefCell::new(None) };
}

/// Worktree listings the peer reconciliation started on this thread so far.
#[cfg(test)]
pub(crate) fn peer_listings_started() -> usize {
    PEER_LISTINGS_STARTED.with(std::cell::Cell::get)
}

/// Replaces `git worktree list` for the peer reconciliation on this thread until the guard drops.
#[cfg(test)]
pub(crate) fn override_peer_worktree_listing(
    lister: Box<WorktreeLister>,
) -> PeerListerOverrideGuard {
    PEER_LISTER_OVERRIDE.with(|o| *o.borrow_mut() = Some(lister));
    PeerListerOverrideGuard
}

#[cfg(test)]
pub(crate) struct PeerListerOverrideGuard;

#[cfg(test)]
impl Drop for PeerListerOverrideGuard {
    fn drop(&mut self) {
        PEER_LISTER_OVERRIDE.with(|o| *o.borrow_mut() = None);
    }
}

/// The worktrees the peer reconciliation attributes sessions to: one `git worktree list`, with no
/// per-worktree counts.
pub(crate) fn list_worktrees_for_peers(repo_path: &str) -> Result<Vec<WorktreeInfo>, CommandError> {
    #[cfg(test)]
    {
        PEER_LISTINGS_STARTED.with(|c| c.set(c.get() + 1));
        let overridden = PEER_LISTER_OVERRIDE.with(|o| o.borrow().as_ref().map(|f| f(repo_path)));
        if let Some(answer) = overridden {
            return answer;
        }
    }
    list_worktrees_lite(repo_path)
}

/// Whether two spellings name one checkout: equal after trimming, or the same canonical path.
fn same_checkout(a: &str, b: &str) -> bool {
    let (a, b) = (
        a.trim().trim_end_matches('/'),
        b.trim().trim_end_matches('/'),
    );
    a == b || matches!((fs::canonicalize(a), fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// A coarse age, such as `3d 4h`, `2h 5m` or `7m`.
fn age_label(ms: u64) -> String {
    let minutes = ms / 60_000;
    let (days, hours, mins) = (minutes / 1_440, (minutes / 60) % 24, minutes % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

/// Most parent hops walked when relating a recorded pid to a scanned session.
const MAX_PEER_TREE_DEPTH: usize = 16;

/// Whether `ancestor` is a proper ancestor of `pid`, walking `parent_of` (pid to
/// `(ppid, start_us)`). The walk stops at the first other scanned session (a nested session is
/// not part of its parent's record) and at a parent that started after its child (a reused pid),
/// and is bounded by [`MAX_PEER_TREE_DEPTH`].
fn is_process_ancestor(
    ancestor: u32,
    pid: u32,
    scanned: &BTreeSet<u32>,
    parent_of: &dyn Fn(u32) -> Option<(u32, u64)>,
) -> bool {
    let Some((mut at, mut child_start)) = parent_of(pid) else {
        return false;
    };
    for _ in 0..MAX_PEER_TREE_DEPTH {
        if at <= 1 {
            return false;
        }
        let Some((next, start)) = parent_of(at) else {
            return false;
        };
        if start != 0 && child_start != 0 && start > child_start {
            return false;
        }
        if at == ancestor {
            return true;
        }
        if scanned.contains(&at) {
            return false;
        }
        child_start = start;
        at = next;
    }
    false
}

pub(crate) fn list_reconciled_peers_with_tree(
    repo_path: &str,
    agy_homes: &[PathBuf],
    live_obs: &crate::insights::live_sessions::Observation,
    alive_probe: &dyn Fn(u32, u128) -> crate::workbench::process_birth::Liveness,
    has_transcript: &dyn Fn(&str, &str) -> bool,
    parent_of: &dyn Fn(u32) -> Option<(u32, u64)>,
    list_worktrees: &dyn Fn(&str) -> Result<Vec<WorktreeInfo>, CommandError>,
) -> Result<PeerListing, CommandError> {
    let (repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)?;
    let repo_common = resolve_git_common_dir(&repo).ok();
    let stored: PeersState = with_bus_lock(&lanes_dir, false, || {
        read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)
    })?;
    let (worktrees, worktrees_error) = match list_worktrees(repo_path) {
        Ok(listed) => (listed, None),
        Err(e) => (Vec::new(), Some(e.into_message())),
    };
    let mut worktrees_source = "git";
    let mut wt_paths: Vec<String> = Vec::new();
    let mut wt_seen: BTreeSet<String> = BTreeSet::new();
    let mut wt_branch_by_path: HashMap<String, Option<String>> = HashMap::new();
    let mut insert_wt_branch = |raw_path: &str, branch: Option<String>| {
        wt_branch_by_path
            .entry(raw_path.to_string())
            .or_insert_with(|| branch.clone());
        let canon = canonicalize_best_effort(raw_path);
        if !canon.is_empty() {
            wt_branch_by_path.entry(canon).or_insert(branch);
        }
    };
    for wt in &worktrees {
        if wt_seen.insert(wt.path.clone()) {
            wt_paths.push(wt.path.clone());
        }
        insert_wt_branch(&wt.path, wt.branch.clone());
    }
    // When `git worktree list` is shed under `Tier::Severe`, discover the primary
    // checkout and every registered linked worktree from `<common_dir>/worktrees/<entry>/gitdir`
    // and `<private_git_dir>/HEAD` with zero subprocess spawns so active sessions in
    // sibling linked worktrees are never invisible during critical pressure.
    if wt_paths.is_empty() {
        let fallback_checkouts = match admit_worktree_pair_git_safe(repo_path, repo_path) {
            Ok(pair) => {
                worktrees_source = "metadata";
                pair.best_effort_checkouts()
            }
            Err(_) => {
                worktrees_source = "this_checkout";
                vec![repo.clone()]
            }
        };
        // Recorded in the spelling `git worktree list` gives the same
        // checkout, not the `\\?\` identity spelling Windows admission uses.
        for checkout in fallback_checkouts {
            let path_str = crate::engine::process::plain_path_text(&checkout.to_string_lossy());
            if wt_seen.insert(path_str.clone()) {
                wt_paths.push(path_str.clone());
            }
            insert_wt_branch(&path_str, head_branch_from_metadata(&checkout));
        }
    }
    // Also retain any stored peer checkout that belongs to this same common Git dir.
    if let Some(ref common) = repo_common {
        for peer in &stored.peers {
            let candidate = Path::new(peer.worktree_path.trim());
            let Ok(canonical) = fs::canonicalize(candidate) else {
                continue;
            };
            if resolve_git_common_dir(&canonical).ok().as_ref() == Some(common) {
                let path_str =
                    crate::engine::process::plain_path_text(&canonical.to_string_lossy());
                if wt_seen.insert(path_str.clone()) {
                    wt_paths.push(path_str.clone());
                }
                insert_wt_branch(&path_str, head_branch_from_metadata(&canonical));
            }
        }
    }
    if wt_paths.is_empty() {
        wt_paths.push(crate::engine::process::plain_path_text(
            &repo.to_string_lossy(),
        ));
    }

    let live_facet = crate::insights::live_sessions::attribute(live_obs, &wt_paths);
    let scan_errors: Vec<String> = live_facet
        .kinds
        .iter()
        .filter(|k| !k.ok)
        .map(|k| format!("{}: {}", k.kind, k.error))
        .chain(
            (!live_facet.attribution_error.is_empty())
                .then(|| live_facet.attribution_error.clone()),
        )
        .collect();
    // Why a peer of this provider cannot be judged exited from its absence in the scan: its kind
    // could not be observed.
    let unobserved_kind = |provider: &str| {
        live_facet
            .kinds
            .iter()
            .find(|k| !k.ok && providers_match(provider, &k.kind))
            .map(|k| format!("{} sessions could not be observed: {}", k.kind, k.error))
    };
    let mut live_by_pid: HashMap<u32, (&crate::insights::LiveSession, &str)> = HashMap::new();
    let mut live_by_sid: HashMap<String, (&crate::insights::LiveSession, &str)> = HashMap::new();
    for wt in &live_facet.worktrees {
        for sess in &wt.sessions {
            live_by_pid.insert(sess.pid, (sess, wt.path.as_str()));
            if let Some(ref sid) = sess.session_id {
                live_by_sid.insert(sid.to_ascii_lowercase(), (sess, wt.path.as_str()));
            }
        }
    }

    // Where Claude Code's registry says each session runs, in any repository: a session resumed
    // elsewhere is still the peer's, and the process it left is not.
    let claude_sessions = || {
        live_obs
            .iter()
            .filter(|kind| kind.kind == "claude")
            .flat_map(|kind| &kind.live)
    };
    let claude_by_pid: HashMap<u32, &crate::insights::LiveSession> =
        claude_sessions().map(|sess| (sess.pid, sess)).collect();
    let claude_by_sid: HashMap<String, &crate::insights::LiveSession> = claude_sessions()
        .filter_map(|sess| Some((sess.session_id.as_deref()?.to_ascii_lowercase(), sess)))
        .collect();

    let mut out = Vec::new();
    let mut covered_pids = BTreeSet::new();
    let mut covered_sids = BTreeSet::new();

    // A hook records its parent, which can be a shell between it and the agent, so a record
    // can carry a pid that is not the scanned session's but is its ancestor or descendant.
    // Such a record is that session: it is live and the scanned row is not a second peer.
    let scanned_pids: BTreeSet<u32> = live_facet
        .worktrees
        .iter()
        .flat_map(|wt| wt.sessions.iter().map(|s| s.pid))
        .collect();
    let mut related_cover: HashMap<usize, u32> = HashMap::new();
    for (idx, peer) in stored.peers.iter().enumerate() {
        let Some(pid) = peer.pid else { continue };
        if peer.turn_state == "exited" || scanned_pids.contains(&pid) {
            continue;
        }
        if let Some(start_ns) = peer.proc_start_ns {
            if !matches!(
                crate::workbench::process_birth::recorded_liveness(
                    pid,
                    start_ns,
                    peer.proc_identity.as_deref(),
                    alive_probe,
                ),
                crate::workbench::process_birth::Liveness::Alive
            ) {
                continue;
            }
        }
        let peer_wt = peer.worktree_path.trim().trim_end_matches('/');
        let claimed: BTreeSet<u32> = related_cover.values().copied().collect();
        let hit = live_facet
            .worktrees
            .iter()
            .filter(|wt| same_checkout(&wt.path, peer_wt))
            .flat_map(|wt| wt.sessions.iter())
            .filter(|s| !claimed.contains(&s.pid) && providers_match(&peer.provider, &s.kind))
            .find(|s| {
                is_process_ancestor(s.pid, pid, &scanned_pids, parent_of)
                    || is_process_ancestor(pid, s.pid, &scanned_pids, parent_of)
            });
        if let Some(sess) = hit {
            related_cover.insert(idx, sess.pid);
        }
    }

    // The session Claude Code says the recorded process of a peer runs itself.
    let runs_itself = |peer: &PeerRecord| {
        claude_by_pid
            .get(&peer.pid?)
            .filter(|sess| same_start(peer.proc_start_ns, sess))?
            .session_id
            .as_deref()
    };
    let went_on: BTreeSet<usize> = stored
        .peers
        .iter()
        .enumerate()
        .filter(|(_, peer)| {
            let runs_one = runs_itself(peer).is_some();
            outlives_its_session(&stored.peers, peer, runs_one, alive_probe)
        })
        .map(|(idx, _)| idx)
        .collect();

    for (idx, mut peer) in stored.peers.into_iter().enumerate() {
        peer.provider = canonical_provider(&peer.provider);
        peer.surface = canonical_surface(&peer.surface);
        if peer.branch.is_none() {
            let lookup = wt_branch_by_path
                .get(&peer.worktree_path)
                .or_else(|| wt_branch_by_path.get(&canonicalize_best_effort(&peer.worktree_path)));
            if let Some(Some(br)) = lookup {
                peer.branch = Some(br.clone());
            }
        }
        let sid_lower = peer
            .provider_session_id
            .as_deref()
            .map(|s| s.to_ascii_lowercase());
        if let Some(ref s) = sid_lower {
            covered_sids.insert(s.clone());
        }

        let mut is_alive = false;
        let mut unknown_reason: Option<String> = None;

        if let Some(scanned_pid) = related_cover.get(&idx) {
            covered_pids.insert(*scanned_pid);
            is_alive = true;
        }

        if let Some(ref s) = sid_lower {
            if live_by_sid.contains_key(s)
                || (providers_match(&peer.provider, "agy")
                    && is_antigravity_presence_locked(agy_homes, s))
            {
                is_alive = true;
            }
        }

        // Only Claude Code names a session's process itself; the other kinds are matched by guess.
        // A record can hold the shell above its agent, which is that same session.
        let runs_in = sid_lower
            .as_deref()
            .filter(|_| peer.provider == "claude")
            .and_then(|sid| {
                let in_its_pid = peer.pid.and_then(|pid| claude_by_pid.get(&pid)).copied();
                // Seen there itself, with another start than the recorded one: on Linux a clock
                // step moves the start of every process. A caller reads its own as the scan does.
                if let Some(sess) = in_its_pid.filter(|sess| {
                    !same_start(peer.proc_start_ns, sess)
                        && sess
                            .session_id
                            .as_deref()
                            .is_some_and(|runs| runs.eq_ignore_ascii_case(sid))
                }) {
                    return Some(sess);
                }
                claude_by_sid.get(sid).copied().filter(|sess| {
                    related_cover.get(&idx) == Some(&sess.pid)
                        || !recorded_process_may_run(&peer, sid, in_its_pid, alive_probe)
                })
            });
        let mut seen = runs_in
            .or_else(|| {
                let (sess, _) = live_by_pid.get(&peer.pid?)?;
                same_start(peer.proc_start_ns, sess).then_some(*sess)
            })
            .or_else(|| Some(live_by_pid.get(related_cover.get(&idx)?)?.0))
            .or_else(|| Some(live_by_sid.get(sid_lower.as_deref()?)?.0))
            .map(|sess| SeenSession {
                process: runs_in.map(|sess| (sess.pid, session_start_ns(sess))),
                ..seen_session(sess)
            });

        let mut probed_gone = false;
        if !is_alive {
            if let (Some(pid), Some(start_ns)) = (peer.pid, peer.proc_start_ns) {
                if peer.turn_state != "exited" {
                    match crate::workbench::process_birth::recorded_liveness(
                        pid,
                        start_ns,
                        peer.proc_identity.as_deref(),
                        alive_probe,
                    ) {
                        crate::workbench::process_birth::Liveness::Alive => is_alive = true,
                        crate::workbench::process_birth::Liveness::Gone => probed_gone = true,
                        crate::workbench::process_birth::Liveness::Unknown(why) => {
                            unknown_reason = Some(why);
                        }
                    }
                }
            } else if let Some(pid) = peer.pid {
                if peer.turn_state != "exited" && live_by_pid.contains_key(&pid) {
                    is_alive = true;
                }
            }
        }
        // Absent from a scan that could not observe its kind, with no process of its own that
        // was seen to be gone and no recorded exit: could not look, which is not "exited".
        let scan_blind =
            if !is_alive && unknown_reason.is_none() && !probed_gone && peer.turn_state != "exited"
            {
                unobserved_kind(&peer.provider)
            } else {
                None
            };

        let outlives_session = !is_alive && runs_in.is_none() && went_on.contains(&idx);
        if outlives_session {
            seen.get_or_insert_default().outlives_session = true;
        }

        // Only mark a PID as covered when the stored peer actually owns that live process
        // (either alive with matching proc_start_ns, or Unknown, or no proc_start_ns on
        // a matching live_by_pid row). Never let a dead peer with a recycled PID hide a
        // brand-new live process sharing that OS PID!
        // Nor one whose session has moved to another process: what runs in the old one now is a
        // peer of its own. So is what runs in one that outlived this session, or that is seen to
        // run another after this one ended.
        let runs_another = peer.provider == "claude"
            && runs_itself(&peer).is_some_and(|runs| Some(runs.to_ascii_lowercase()) != sid_lower);
        if runs_another && runs_in.is_none() {
            seen.get_or_insert_default().leftover = true;
        }
        let left =
            runs_in.is_some() || outlives_session || (runs_another && peer.turn_state == "exited");
        if let Some(pid) = peer.pid.filter(|_| !left) {
            let same_live_proc = live_by_pid.get(&pid).is_some_and(|(sess, _)| {
                match (peer.proc_start_ns, sess.start_us) {
                    (Some(stored_ns), Some(live_us)) => stored_ns / 1_000 == live_us,
                    (Some(_), None) => is_alive,
                    (None, _) => true,
                }
            });
            if is_alive || unknown_reason.is_some() || same_live_proc {
                covered_pids.insert(pid);
            }
        }

        if peer.capabilities.is_none() {
            peer.capabilities = Some(default_capabilities_for_peer(&peer));
        }

        // An IDE conversation shares the IDE's pid with all its siblings, so a live pid proves
        // nothing about it: only its own presence lock, or recent activity, does.
        let dormant_ide = is_alive
            && providers_match(&peer.provider, "agy")
            && peer.surface == "ide"
            && !ide_recently_active(peer.updated_at_ms, now_epoch_ms())
            && !sid_lower
                .as_deref()
                .is_some_and(|s| is_antigravity_presence_locked(agy_homes, s));
        let (liveness, liveness_reason) = if dormant_ide {
            let idle_ms = now_epoch_ms().saturating_sub(peer.updated_at_ms);
            (
                "dormant".to_string(),
                Some(format!(
                    "last active {} ago; reachable on the next human turn",
                    age_label(idle_ms)
                )),
            )
        } else if is_alive {
            ("live".to_string(), None)
        } else if let Some(why) = unknown_reason {
            peer.turn_state = "unknown".to_string();
            ("unknown".to_string(), Some(why))
        } else {
            let resumable = sid_lower
                .as_deref()
                .is_some_and(|s| has_transcript(&peer.provider, s));
            if resumable {
                // Still a send target (`requires_resume`); the reason says when its liveness
                // could not be verified.
                peer.turn_state = "exited".to_string();
                let idle_ms = now_epoch_ms().saturating_sub(peer.updated_at_ms);
                let unverified = scan_blind
                    .map(|why| format!("; not verified stopped: {why}"))
                    .unwrap_or_default();
                (
                    "resumable".to_string(),
                    Some(format!(
                        "last active {} ago{unverified}",
                        age_label(idle_ms)
                    )),
                )
            } else if let Some(why) = scan_blind {
                peer.turn_state = "unknown".to_string();
                ("unknown".to_string(), Some(why))
            } else {
                peer.turn_state = "exited".to_string();
                ("exited".to_string(), None)
            }
        };

        out.push(ReconciledPeer {
            record: peer,
            liveness,
            liveness_reason,
            seen,
        });
    }

    // A record an older build wrote has no callsign. It is shown with the one the next write
    // stores, given before the scanned sessions below so that they cannot take it.
    fill_callsigns(out.iter_mut().map(|p| &mut p.record));

    // Also include live process-scanned sessions in this repo that have not yet
    // written a `peers.json` record (for example a freshly opened CLI or IDE).
    for wt in &live_facet.worktrees {
        let branch = wt_branch_by_path
            .get(&wt.path)
            .or_else(|| wt_branch_by_path.get(&canonicalize_best_effort(&wt.path)))
            .cloned()
            .flatten();
        for sess in &wt.sessions {
            let sid_lower = sess.session_id.as_deref().map(|s| s.to_ascii_lowercase());
            if covered_pids.contains(&sess.pid)
                || sid_lower
                    .as_deref()
                    .is_some_and(|s| covered_sids.contains(s))
            {
                continue;
            }
            let provider = canonical_provider(&sess.kind);
            let seen = seen_session(sess);
            let term_sid = seen.terminal_session_id.clone();
            let surface = if term_sid.is_some() {
                "terminal".to_string()
            } else if sess.ide_hosted {
                "ide".to_string()
            } else if sess.run_id.is_some() {
                "managed".to_string()
            } else {
                "external_cli".to_string()
            };
            let peer_id = match sid_lower.as_deref() {
                Some(s) => format!("{provider}:{s}"),
                None => format!("{provider}:pid-{}", sess.pid),
            };
            let mut record = PeerRecord {
                peer_id,
                provider,
                surface,
                provider_session_id: sid_lower,
                terminal_session_id: term_sid,
                run_id: sess.run_id.clone(),
                worktree_path: wt.path.clone(),
                branch: branch.clone(),
                role: None,
                callsign: None,
                job_id: None,
                former_ids: Vec::new(),
                turn_state: if sess.status.is_empty() {
                    "running".into()
                } else {
                    sess.status.clone()
                },
                end_reason: None,
                auto_wake: false,
                pid: Some(sess.pid),
                proc_start_ns: session_start_ns(sess),
                proc_identity: None,
                transcript_path: None,
                updated_at_ms: now_epoch_ms(),
                capabilities: None,
                skills: Vec::new(),
                status_note: None,
                model: None,
                availability: None,
                current_task_id: None,
                current_task_summary: None,
                workspace_paths: Vec::new(),
                artifact_dir: None,
            };
            record.capabilities = Some(default_capabilities_for_peer(&record));
            out.push(ReconciledPeer {
                record,
                liveness: "live".into(),
                liveness_reason: None,
                seen: Some(seen),
            });
        }
    }

    fill_callsigns(out.iter_mut().map(|p| &mut p.record));
    out.sort_by(|a, b| a.record.peer_id.cmp(&b.record.peer_id));

    // Only a peer that is there accounts for a process: the record of one that ended still names
    // the process it had, and another session can run in that.
    let peer_pids: BTreeSet<u32> = out
        .iter()
        .filter(|p| matches!(p.liveness.as_str(), "live" | "unknown"))
        .filter_map(|p| p.process().map(|(pid, _)| pid))
        .chain(covered_pids)
        .collect();
    let second_processes = live_facet
        .worktrees
        .iter()
        .flat_map(|wt| &wt.sessions)
        .filter(|sess| !peer_pids.contains(&sess.pid))
        .filter_map(|sess| {
            let sid = sess.session_id.as_deref()?;
            let peer = out.iter().find(|p| {
                p.record
                    .provider_session_id
                    .as_deref()
                    .is_some_and(|held| held.eq_ignore_ascii_case(sid))
            })?;
            let seen = seen_session(sess);
            Some(SecondProcess {
                peer_id: peer.record.peer_id.clone(),
                pid: sess.pid,
                terminal_session_id: seen.terminal_session_id,
                idle: seen.turn_state.is_some_and(state_is_idle),
            })
        })
        .collect();
    Ok(PeerListing {
        peers: out,
        worktrees_ok: worktrees_error.is_none(),
        worktrees_error,
        worktrees_source,
        scan_ok: scan_errors.is_empty(),
        scan_error: (!scan_errors.is_empty()).then(|| scan_errors.join("; ")),
        second_processes,
    })
}

/// Resolves a target to the one peer it means, in this order:
/// 1. an exact id (`peer_id`, provider session, terminal, run, or an id the peer had before it
///    was renamed), whatever that peer's liveness. An exact id ends the search: a peer that
///    cannot be reached is [`PeerResolutionError::Unreachable`], never another peer whose role
///    or branch happens to be the same word;
/// 2. a callsign, with or without `@`, in the same way;
/// 3. a role, branch or bare provider that exactly one peer matches.
///
/// Several matches at the best liveness are [`PeerResolutionError::AmbiguousPeer`].
pub fn resolve_target_peer(
    repo_path: &str,
    target: &str,
) -> Result<ReconciledPeer, PeerResolutionError> {
    let peers = list_reconciled_peers(repo_path).map_err(PeerResolutionError::Bus)?;
    resolve_target_from_list(&peers, target)
}

/// The `from_agent` of a message still on the bus that is exactly `target` (after trim), so a
/// reply can reach a sender that never registered as a peer. Never a prefix or case match:
/// a guessed identity would deliver to the wrong agent.
pub fn find_bus_sender(repo_path: &str, target: &str) -> Result<Option<String>, CommandError> {
    let clean = target.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: MessagesState = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;
        Ok(state
            .messages
            .iter()
            .find(|m| m.from_agent == clean)
            .map(|m| m.from_agent.clone()))
    })
}

/// The most live peers one fan-out to a group may reach.
pub const MAX_FANOUT_TARGETS: usize = 32;

/// The canonical provider a `provider:<name>` selector names, or `None` when `target` is not
/// that form. `provider:` with no name is not a selector for any provider.
pub fn provider_class_of(target: &str) -> Option<String> {
    match selector_class_of(target) {
        Some(SelectorClass::Provider(name)) => Some(name),
        _ => None,
    }
}

/// [`resolve_peer_class`] for a caller that accepts only `provider:<name>`.
pub fn resolve_provider_class(
    peers: &[ReconciledPeer],
    target: &str,
    from_peer: &str,
) -> Result<Vec<ReconciledPeer>, PeerResolutionError> {
    if provider_class_of(target).is_none() {
        return Err(PeerResolutionError::NotFound {
            target: target.trim().to_string(),
        });
    }
    resolve_peer_class(peers, target, from_peer)
}

/// The one of `matched` that `target` means, or `None` when there is none to choose from. The
/// peer whose id is exactly `target` is that peer, whoever else is running and says to answer to
/// it; only another record of its own session stands for it. Then the best liveness wins, so an
/// ended record never competes with a running one, and several at that liveness are ambiguous. One
/// that nothing can be delivered to is [`PeerResolutionError::Unreachable`].
fn best_named_peer(
    matched: &[&ReconciledPeer],
    target: &str,
) -> Option<Result<ReconciledPeer, PeerResolutionError>> {
    let rank = |p: &ReconciledPeer| match p.liveness.as_str() {
        "live" => 0u8,
        "dormant" => 1,
        "resumable" => 2,
        _ => 3,
    };
    let exact = matched.iter().find(|p| p.record.peer_id == target);
    let matched: Vec<&ReconciledPeer> = matched
        .iter()
        .copied()
        .filter(|p| {
            exact.is_none_or(|one| {
                p.record.peer_id == target
                    || one
                        .record
                        .provider_session_id
                        .as_deref()
                        .is_some_and(|sid| is_session_of(&p.record, &one.record.provider, sid))
            })
        })
        .collect();
    let best = matched.iter().map(|p| rank(p)).min()?;
    let of_best: Vec<&ReconciledPeer> = matched
        .iter()
        .copied()
        .filter(|p| rank(p) == best)
        .collect();
    let one = match of_best.as_slice() {
        [one] => one,
        several => match several.iter().find(|p| p.record.peer_id == target) {
            Some(named) => named,
            None => {
                return Some(Err(PeerResolutionError::AmbiguousPeer {
                    target: target.to_string(),
                    candidates: several.iter().map(|p| (*p).clone()).collect(),
                }))
            }
        },
    };
    Some(if best > 2 {
        Err(PeerResolutionError::Unreachable {
            target: target.to_string(),
            peer: Box::new((*one).clone()),
        })
    } else {
        Ok((*one).clone())
    })
}

pub(crate) fn resolve_target_from_list(
    peers: &[ReconciledPeer],
    target: &str,
) -> Result<ReconciledPeer, PeerResolutionError> {
    let clean = target.trim();
    if clean.is_empty() {
        return Err(PeerResolutionError::NotFound {
            target: String::new(),
        });
    }

    // The terminal a peer is seen in counts as one it registered: its record need not name one, and
    // another peer that says it runs there does not make that terminal its own.
    let by_id: Vec<&ReconciledPeer> = peers
        .iter()
        .filter(|p| {
            answers_to_id(&p.record, clean) || (!p.is_leftover() && p.terminal() == Some(clean))
        })
        .collect();
    if let Some(answer) = best_named_peer(&by_id, clean) {
        return answer;
    }
    let by_callsign: Vec<&ReconciledPeer> = peers
        .iter()
        .filter(|p| answers_to_callsign(&p.record, clean))
        .collect();
    if let Some(answer) = best_named_peer(&by_callsign, clean) {
        return answer;
    }

    let selector_matches = |p: &ReconciledPeer| -> bool {
        providers_match(&p.record.provider, clean)
            || p.record.role.as_deref() == Some(clean)
            || p.record.branch.as_deref() == Some(clean)
    };
    // `@name` is only ever a callsign. A dormant IDE conversation, then a resumable one (which a
    // send reports as `delivery_outcome: "requires_resume"`), is a fallback: it never competes
    // with a live peer, and a selector that matches several of one kind stays ambiguous.
    if !clean.starts_with('@') {
        for liveness in ["live", "dormant", "resumable"] {
            let mut matched: Vec<ReconciledPeer> = peers
                .iter()
                .filter(|p| p.liveness == liveness && selector_matches(p))
                .cloned()
                .collect();
            match matched.len() {
                0 => {}
                1 => return Ok(matched.remove(0)),
                _ => {
                    return Err(PeerResolutionError::AmbiguousPeer {
                        target: clean.to_string(),
                        candidates: matched,
                    })
                }
            }
        }
    }

    Err(PeerResolutionError::NotFound {
        target: clean.to_string(),
    })
}

/// Posts a bounded agent-to-agent coordination message (broadcast when `to_agent` is `None`).
pub fn post_message(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    to_agent: Option<&str>,
    kind: &str,
    body: &str,
    branch: Option<&str>,
) -> Result<AgentBusMessage, CommandError> {
    post_thread_message(
        repo_path, origin, from_agent, to_agent, None, kind, body, branch,
    )
}

/// Reads coordination messages addressed to `agent_id` (plus broadcasts where
/// `to_agent` is `None`), or all messages when `agent_id` is `None`, strictly
/// after `since_seq`, optionally filtered by `thread_key`.
pub fn read_thread_messages(
    repo_path: &str,
    thread_key: Option<&str>,
    agent_id: Option<&str>,
    since_seq: u64,
) -> Result<AgentInboxPage, CommandError> {
    let target_filter = match agent_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => Some(sanitize_token("agent_id", a, 128)?),
        None => None,
    };
    let t_filter = thread_key.map(str::trim).filter(|s| !s.is_empty());
    let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: MessagesState = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;
        let aliases = match &target_filter {
            Some(name) => {
                let peers: PeersState =
                    read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
                Some(names_on_rows(&peers.peers, name))
            }
            None => None,
        };
        let latest_seq = state.next_seq;
        let filtered: Vec<AgentBusMessage> = state
            .messages
            .into_iter()
            .filter(|m| m.seq > since_seq)
            .filter(|m| match &t_filter {
                Some(tk) => m.thread_key.as_deref() == Some(*tk),
                None => true,
            })
            .filter(|m| match (&aliases, &m.to_agent) {
                (None, _) => true,
                (Some(_), None) => true, // broadcast reaches every agent
                (Some(own), Some(to)) => {
                    alias_matches_set(to, own) || alias_matches_set(&m.from_agent, own)
                }
            })
            .collect();

        Ok(AgentInboxPage {
            pinned_below_dropped_before_seq: seqs_below_dropped(
                &filtered,
                state.dropped_before_seq,
            ),
            messages: filtered,
            latest_seq,
            dropped_before_seq: state.dropped_before_seq,
        })
    })
}

/// Reads coordination messages addressed to `agent_id` (plus broadcasts where
/// `to_agent` is `None`), or all messages when `agent_id` is `None`, strictly
/// after `since_seq`.
pub fn read_messages(
    repo_path: &str,
    agent_id: Option<&str>,
    since_seq: u64,
) -> Result<AgentInboxPage, CommandError> {
    read_thread_messages(repo_path, None, agent_id, since_seq)
}

/// [`withdraw_open_ask`] for a caller that only wants the stored row: the first, when the asks went
/// to several places. A withdrawal that did not reach all of them is an error.
pub fn withdraw_ask(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    thread_key: &str,
    reason: &str,
) -> Result<AgentBusMessage, CommandError> {
    let done = withdraw_open_ask(
        repo_path,
        origin,
        from_agent,
        thread_key,
        reason,
        MessageLabels::default(),
    )?;
    match (done.incomplete, done.messages.into_iter().next()) {
        (Some(why), _) => Err(why),
        (None, Some(first)) => Ok(first),
        (None, None) => Err(CommandError::from("the withdrawal was not stored")),
    }
}

/// [`answer_open_ask`] for a caller that only wants the stored row: the first, when several
/// agents had asked. An answer that did not reach all of them is an error.
pub fn answer_ask(
    repo_path: &str,
    origin: MessageOrigin,
    from_agent: &str,
    thread_key: &str,
    answer_body: &str,
) -> Result<AgentBusMessage, CommandError> {
    let answer = answer_open_ask(
        repo_path,
        origin,
        from_agent,
        thread_key,
        answer_body,
        MessageLabels::default(),
    )?;
    match (answer.incomplete, answer.messages.into_iter().next()) {
        (Some(why), _) => Err(why),
        (None, Some(first)) => Ok(first),
        (None, None) => Err(CommandError::from("the answer was not stored")),
    }
}

fn sanitize_optional_list(
    items: &[String],
    label: &str,
    max_items: usize,
    max_item_len: usize,
) -> Result<Vec<String>, CommandError> {
    if items.len() > max_items {
        return Err(CommandError::from(format!(
            "{label} exceeds maximum of {max_items} items"
        )));
    }
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            continue;
        }
        if trimmed.len() > max_item_len {
            return Err(CommandError::from(format!(
                "{label} entry exceeds {max_item_len} bytes"
            )));
        }
        out.push(trimmed.to_string());
    }
    Ok(out)
}

fn handoff_bus_body(handoff: &AgentWorkHandoff, actor_peer: &str) -> serde_json::Value {
    serde_json::json!({
        "handoff_id": handoff.handoff_id,
        "status": handoff.status.as_str(),
        "title": handoff.title,
        "summary": handoff.summary,
        "from_peer": handoff.from_peer,
        "to_peer": handoff.to_peer,
        "actor_peer": actor_peer,
        "worktree_path": handoff.worktree_path,
        "branch": handoff.branch,
        "base_commit": handoff.base_commit,
        "head_commit": handoff.head_commit,
        "files": handoff.files,
        "symbols": handoff.symbols,
        "acceptance": handoff.acceptance,
        "verification_commands": handoff.verification_commands,
        "task_id": handoff.task_id,
        "job_id": handoff.job_id,
        "result_summary": handoff.result_summary,
        "transfer_claims": handoff.transfer_claims,
        "dirty_files_warning": handoff.dirty_files_warning,
    })
}

/// What a text of an update row ends with when the row could not hold all of it.
const UPDATE_TEXT_CUT: &str = " [cut here; the handoff record has it in full]";

/// The body of an update row: [`handoff_bus_body`], made to fit one message. The record has every
/// field in full and an offer may be larger than a message, so a row that repeated all of it could
/// be refused, and the handoff could then neither be accepted nor ended. Every field stays and
/// keeps its type. Lists lose entries at their end, `left_out` says how many of which list, and a
/// text that is cut says so.
fn handoff_update_body(handoff: &AgentWorkHandoff, actor_peer: &str) -> String {
    // JSON may hold these as they are, and a message may not.
    let text_of = |value: &serde_json::Value| -> String {
        value.to_string().chars().fold(String::new(), |mut out, c| {
            if c.is_control() {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
            } else {
                out.push(c);
            }
            out
        })
    };
    let stored = |value: &serde_json::Value| stored_body_len(&text_of(value));
    let over = |body: &serde_json::Value| stored(body).saturating_sub(MAX_MESSAGE_BODY_BYTES);

    let mut body = handoff_bus_body(handoff, actor_peer);
    // The offer's own lists first, and last the one an update may be the only news of.
    for list in [
        "verification_commands",
        "acceptance",
        "symbols",
        "files",
        "dirty_files_warning",
    ] {
        let mut left_out = 0usize;
        loop {
            let excess = over(&body);
            let Some(entries) = body[list].as_array_mut().filter(|e| !e.is_empty()) else {
                break;
            };
            if excess == 0 {
                break;
            }
            let mut freed = 0;
            while freed < excess {
                let Some(entry) = entries.pop() else {
                    break;
                };
                freed += stored(&entry) + 1;
                left_out += 1;
            }
            body["left_out"][list] = left_out.into();
        }
    }
    for text in ["summary", "result_summary", "worktree_path"] {
        let excess = over(&body);
        let Some(whole) = body[text].as_str().map(str::to_string) else {
            continue;
        };
        if excess == 0 || whole.len() <= UPDATE_TEXT_CUT.len() {
            continue;
        }
        let cost = |text: &str| stored(&text.into());
        let quotes = cost("");
        let mut room = cost(&whole).saturating_sub(excess + UPDATE_TEXT_CUT.len() + quotes);
        let mut kept: String = whole
            .chars()
            .take_while(|c| {
                let bytes = cost(c.encode_utf8(&mut [0; 4])) - quotes;
                let fits = bytes <= room;
                room = room.saturating_sub(bytes);
                fits
            })
            .collect();
        kept.push_str(UPDATE_TEXT_CUT);
        body[text] = kept.into();
    }
    text_of(&body)
}

/// Most lapsed offers one write closes. Each one posts a row, and a file of old offers closed at
/// once would push newer messages off the bus. The rest close on later writes, oldest first.
const MAX_LAPSED_PER_WRITE: usize = 8;

/// Closes up to [`MAX_LAPSED_PER_WRITE`] offers nobody accepted in time, oldest first, and
/// returns them as closed. The caller writes `state`, then calls [`announce_closed_offers`].
fn close_lapsed_offers(state: &mut HandoffsState, now: u64) -> Vec<AgentWorkHandoff> {
    let mut lapsed: Vec<usize> = (0..state.handoffs.len())
        .filter(|&i| state.handoffs[i].has_lapsed(now))
        .collect();
    lapsed.sort_by_key(|&i| state.handoffs[i].expires_at_ms);
    lapsed.truncate(MAX_LAPSED_PER_WRITE);
    lapsed
        .into_iter()
        .map(|i| {
            close_by_ttl(&mut state.handoffs[i], now);
            state.handoffs[i].clone()
        })
        .collect()
}

impl AgentWorkHandoff {
    /// Whether only the clock ended it. Nobody said the work is over, so its addressee may still
    /// be on it: the row it answers and the commit it starts from stay, and a result counts.
    fn ended_by_clock(&self) -> bool {
        self.status == HandoffStatus::Cancelled && self.closed_by.as_deref() == Some(CLOSED_BY_TTL)
    }
}

/// Ends a handoff whose time ran out.
fn close_by_ttl(handoff: &mut AgentWorkHandoff, now: u64) {
    handoff.status = HandoffStatus::Cancelled;
    handoff.closed_by = Some(CLOSED_BY_TTL.to_string());
    handoff.verified = Some(false);
    handoff.commits_ahead = None;
    handoff.updated_at_ms = now;
}

/// Tells both peers of each closed handoff what became of it, on the handoff's own thread: the
/// addressee may be at work on it without having said so. Best effort: the record is already
/// closed, and says so to anyone who reads it.
fn announce_closed_offers(lanes_dir: &Path, closed: &[AgentWorkHandoff]) {
    let told = closed.iter().flat_map(|handoff| {
        let other = Some(&handoff.to_peer).filter(|to| **to != handoff.from_peer);
        other
            .into_iter()
            .chain([&handoff.from_peer])
            .map(move |peer| (handoff, peer))
    });
    for (handoff, peer) in told {
        let posted = prepare_bus_message(
            MessageOrigin::Agent,
            DELIVERY_NOTICE_SENDER,
            Some(peer),
            Some(&handoff.thread_key),
            crate::engine::handoff::HANDOFF_UPDATE_KIND,
            &handoff_update_body(handoff, DELIVERY_NOTICE_SENDER),
            handoff.branch.as_deref(),
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
            false,
            true,
            handoff_labels(handoff),
        )
        .and_then(|prepared| append_bus_message_in_lock(lanes_dir, prepared));
        // The id is an agent's word and the refusal may name peers and paths: neither is logged.
        if posted.is_err() {
            log::warn!(
                target: "agent_bus",
                "a handoff was closed by its time limit, and a peer was not told: the bus did not take the notice"
            );
        }
    }
}

/// The labels of a row about `handoff`.
fn handoff_labels(handoff: &AgentWorkHandoff) -> MessageLabels {
    MessageLabels {
        job_id: handoff.job(),
        ..Default::default()
    }
}

/// Bytes of a full handoffs file a new offer leaves free, so that an open handoff can still be
/// ended there: more than the longest summary and the fields an end adds. An ended one can go, so
/// that one end makes room again.
const HANDOFF_END_ROOM: u64 = 16 * 1024;

/// The bytes that replace the handoffs file with `state`, once [`extras::make_handoffs_fit`] has
/// made it fit. `keep` is the handoff the write is about.
fn encode_handoffs(
    path: &Path,
    state: &mut HandoffsState,
    keep: &str,
) -> Result<Vec<u8>, CommandError> {
    extras::make_handoffs_fit(path, STATE_FILE_CAP, state, keep)?;
    extras::encode(path, STATE_FILE_CAP, state, None)
}

/// Makes room for one more handoff in a full file: the oldest record that has ended goes, else
/// the oldest open one that nobody can still be working on. That is one whose time has passed
/// ([`AgentWorkHandoff::slot_until_ms`]) and whose addressee is not registered or is proven dead;
/// it is returned, closed, so its offerer can be told. `Err` when every record is still wanted.
fn make_room_for_handoff(
    state: &mut HandoffsState,
    peers: &[PeerRecord],
    now: u64,
    is_dead: &dyn Fn(&PeerRecord) -> bool,
) -> Result<Option<AgentWorkHandoff>, CommandError> {
    if state.handoffs.len() + state.unread.len() < MAX_HANDOFFS {
        return Ok(None);
    }
    let oldest = |wanted: &dyn Fn(&AgentWorkHandoff) -> bool| {
        state
            .handoffs
            .iter()
            .enumerate()
            .filter(|(_, h)| wanted(h))
            .min_by_key(|(_, h)| h.updated_at_ms)
            .map(|(i, _)| i)
    };
    if let Some(i) = oldest(&|h| h.status.is_terminal()) {
        state.drop_record(i);
        return Ok(None);
    }
    let abandoned = oldest(&|h| {
        h.slot_until_ms() <= now && find_peer_for_selector(peers, &h.to_peer).is_none_or(is_dead)
    });
    let Some(i) = abandoned else {
        return Err(CommandError::from(format!(
            "active handoff cap ({MAX_HANDOFFS}) reached; complete or cancel open handoffs first"
        )));
    };
    close_by_ttl(&mut state.handoffs[i], now);
    Ok(Some(state.drop_record(i)))
}

/// Creates a durable structured work handoff in `lanes/handoffs.json` (`MAX_HANDOFFS = 128`, `0600`)
/// and emits a pinned `kind: "handoff"` bus message onto `messages.json`. It also closes offers
/// whose time has passed, and tells whoever made them.
pub fn create_work_handoff(
    repo_path: &str,
    origin: MessageOrigin,
    offer: WorkHandoffOffer,
) -> Result<(AgentWorkHandoff, AgentBusMessage), CommandError> {
    static NEXT_HOFF_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

    if origin == MessageOrigin::Agent {
        require_agent_sender(&offer.from_peer)?;
    }
    require_agent_sender(&offer.to_peer)?;
    let from_peer = identity_token("from_peer", &offer.from_peer, 128)?;
    let to_peer = identity_token("to_peer", &offer.to_peer, 128)?;
    if from_peer == to_peer {
        return Err(CommandError::from(
            "from_peer and to_peer must be distinct for a work handoff",
        ));
    }
    let title = sanitize_token("title", &offer.title, 256)?;
    let summary = sanitize_token("summary", &offer.summary, 4096)?;
    let files = sanitize_claim_paths(&offer.files, "files")?;
    let symbols = sanitize_claim_symbols(&offer.symbols, "symbols")?;
    let acceptance = sanitize_optional_list(&offer.acceptance, "acceptance", 32, 512)?;
    let steps = sanitize_optional_list(
        &offer.steps,
        "steps",
        crate::engine::handoff::MAX_STEPS,
        crate::engine::handoff::MAX_STEP_BYTES,
    )?;
    let notes = offer
        .notes
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let verification_commands = sanitize_optional_list(
        &offer.verification_commands,
        "verification_commands",
        16,
        512,
    )?;
    let worktree_path = offer
        .worktree_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("worktree_path", s, 1024))
        .transpose()?;
    let branch = offer
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("branch", s, 256))
        .transpose()?;
    let base_commit = offer
        .base_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("base_commit", s, 128))
        .transpose()?;
    let head_commit = offer
        .head_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("head_commit", s, 128))
        .transpose()?;
    let task_id = offer
        .task_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("task_id", s, 128))
        .transpose()?;
    let job_id = match offer
        .job_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => Some(job_id_from(id)?),
        None => task_id.as_deref().and_then(job_id_for_task),
    };

    let now = now_epoch_ms();
    let handoff_id = match offer
        .handoff_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => {
            if !crate::agent_mailbox::valid_request_id(id) {
                return Err(CommandError::from(
                    "handoff_id must be 1 to 64 ASCII letters, digits, '-' or '_'",
                ));
            }
            id.to_string()
        }
        None => {
            let n = NEXT_HOFF_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            format!("hoff-{now}-{n}")
        }
    };
    // One thread per handoff, named by its id: the offer, its updates and its results all live there.
    let thread_key: String = format!("{}{handoff_id}", crate::engine::handoff::THREAD_PREFIX)
        .chars()
        .take(80)
        .collect();
    // The offer travels as the handoff envelope a result is later verified against. A
    // repository with no commit yet has no base to put in one, so the row then carries the
    // record's own fields instead.
    let base_oid = offer.base_oid.clone().or_else(|| {
        crate::engine::handoff::try_head_oid(Path::new(
            worktree_path.as_deref().unwrap_or(repo_path),
        ))
    });
    let envelope_body = match &base_oid {
        Some(base) => {
            let envelope = crate::engine::handoff::HandoffEnvelope {
                v: crate::engine::handoff::ENVELOPE_VERSION,
                handoff_id: handoff_id.clone(),
                task_id: task_id.clone(),
                title: title.clone(),
                from_peer: from_peer.clone(),
                to_peer: Some(to_peer.clone()),
                repo_root: offer.repo_root.clone().unwrap_or_else(|| {
                    crate::engine::git_cli::find_git_root(Path::new(repo_path))
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| repo_path.to_string())
                }),
                branch: branch.clone(),
                base_oid: base.clone(),
                work_ref: offer.work_ref.clone(),
                work_oid: offer.work_oid.clone(),
                files: files.clone(),
                acceptance: acceptance.clone(),
                steps: steps.clone(),
                notes: notes.clone(),
            };
            Some(envelope.to_body().map_err(CommandError::from)?)
        }
        None => None,
    };
    let base_commit = base_commit.or_else(|| base_oid.clone());
    let expires_at_ms = offer
        .expires_at_ms
        .or_else(|| Some(now.saturating_add(HANDOFF_DEFAULT_TTL_MS)));

    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let (handoff, msg) = with_bus_lock(&lanes_dir, true, || {
        let handoffs_path = lanes_dir.join(HANDOFFS_FILE);
        let mut state = load_handoffs_for_write(&lanes_dir)?;
        if state.has_id(&handoff_id) {
            return Err(CommandError::from(format!(
                "handoff '{handoff_id}' already exists"
            )));
        }
        let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), STATE_FILE_CAP)?;
        let mut closed = close_lapsed_offers(&mut state, now);
        closed.extend(make_room_for_handoff(
            &mut state,
            &peers.peers,
            now,
            &peer_provably_dead,
        )?);

        let mut handoff = AgentWorkHandoff {
            handoff_id: handoff_id.clone(),
            title,
            summary,
            from_peer: from_peer.clone(),
            to_peer: to_peer.clone(),
            status: HandoffStatus::Offered,
            worktree_path,
            branch: branch.clone(),
            base_commit,
            head_commit,
            files,
            symbols,
            acceptance,
            verification_commands,
            steps,
            notes,
            work_ref: offer.work_ref.clone(),
            work_oid: offer.work_oid.clone(),
            task_id,
            job_id,
            result_summary: None,
            closed_by: None,
            verified: None,
            commits_ahead: None,
            transfer_claims: offer.transfer_claims,
            dirty_files_warning: Vec::new(),
            created_at_ms: now,
            updated_at_ms: now,
            expires_at_ms,
            lapsed: false,
            thread_key: thread_key.clone(),
            // The widest there is, until the offer row gives the real one.
            seq: MAX_JSON_SAFE_SEQ,
        };
        // Settled before the offer row is posted: a refused offer must not reach its addressee.
        state.handoffs.push(handoff.clone());
        extras::make_handoffs_fit(
            &handoffs_path,
            STATE_FILE_CAP - HANDOFF_END_ROOM,
            &mut state,
            &handoff_id,
        )?;
        let body = envelope_body
            .clone()
            .unwrap_or_else(|| handoff_bus_body(&handoff, &from_peer).to_string());
        let mut prepared = prepare_bus_message(
            origin,
            &from_peer,
            Some(&to_peer),
            Some(&thread_key),
            crate::engine::handoff::HANDOFF_KIND,
            &body,
            branch.as_deref(),
            Some(&handoff_id),
            None,
            1,
            DEFAULT_MAX_HOPS,
            false,
            false,
            handoff_labels(&handoff),
        )?;
        prepared.change_brief = offer.change_brief.clone();
        let msg = append_bus_message_in_lock(&lanes_dir, prepared)?;
        handoff.seq = msg.seq;
        if let Some(stored) = state.handoffs.last_mut() {
            stored.seq = msg.seq;
        }
        let bytes = extras::encode(&handoffs_path, STATE_FILE_CAP, &state, None)?;
        write_durable_atomic_0600(&handoffs_path, &bytes).map_err(|e| {
            CommandError::from(format!("cannot write {}: {e}", handoffs_path.display()))
        })?;
        announce_closed_offers(&lanes_dir, &closed);
        Ok((handoff, msg))
    })?;

    show_in_app_inbox(&lanes_dir, &msg);
    Ok((handoff, msg))
}

/// Transitions a durable work handoff through the validated state machine:
/// `offered -> accepted|declined|cancelled`,
/// `accepted -> in_progress|blocked|completed|failed|cancelled`,
/// `in_progress -> blocked|completed|failed|cancelled`,
/// `blocked -> in_progress|failed|cancelled`,
/// emitting a short `kind: "handoff_update"` bus message on the handoff's thread (never a
/// second `handoff` row: the offer stays the row a result is verified against) and (when
/// accepting with `transfer_claims: true`) performing non-nested atomic claim transfer.
/// An agent actor is held to the record: only the addressee moves it forward, and only the
/// offerer cancels, and only while it is open. A person is not.
///
/// An offer whose time has passed can be declined or cancelled but not taken up: it is closed
/// and the error starts with `handoff_lapsed:`. Any transition also closes other lapsed offers.
pub fn transition_work_handoff(
    repo_path: &str,
    origin: MessageOrigin,
    actor_peer: &str,
    handoff_id: &str,
    next_status: HandoffStatus,
    result_summary: Option<&str>,
    head_commit: Option<&str>,
) -> Result<(AgentWorkHandoff, AgentBusMessage), CommandError> {
    if origin == MessageOrigin::Agent {
        require_agent_sender(actor_peer)?;
    }
    let actor = sanitize_token("actor_peer", actor_peer, 128)?;
    let clean_id = sanitize_token("handoff_id", handoff_id, 64)?;
    let clean_result = result_summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("result_summary", s, 4096))
        .transpose()?;
    let clean_head = head_commit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("head_commit", s, 128))
        .transpose()?;

    let (repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let now = now_epoch_ms();
    let moved = with_bus_lock(&lanes_dir, true, || {
        let handoffs_path = lanes_dir.join(HANDOFFS_FILE);
        let mut state = load_handoffs_for_write(&lanes_dir)?;
        let Some(idx) = state.handoffs.iter().position(|h| h.handoff_id == clean_id) else {
            return Err(state.missing(&clean_id));
        };

        if origin == MessageOrigin::Agent {
            let peers_state: PeersState =
                read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
            authorize_handoff_actor(
                &state.handoffs[idx],
                &peers_state.peers,
                &actor,
                next_status,
            )?;
        }

        let current = state.handoffs[idx].status;
        if !current.can_transition_to(next_status) {
            return Err(CommandError::from(format!(
                "invalid handoff transition: {} -> {}",
                current.as_str(),
                next_status.as_str()
            )));
        }
        if state.handoffs[idx].has_lapsed(now) && !next_status.is_terminal() {
            close_by_ttl(&mut state.handoffs[idx], now);
            let mut closed = vec![state.handoffs[idx].clone()];
            closed.extend(close_lapsed_offers(&mut state, now));
            let bytes = encode_handoffs(&handoffs_path, &mut state, &clean_id)?;
            write_durable_atomic_0600(&handoffs_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", handoffs_path.display()))
            })?;
            announce_closed_offers(&lanes_dir, &closed);
            return Ok(None);
        }

        let mut updated = state.handoffs[idx].clone();
        updated.status = next_status;
        updated.updated_at_ms = now;
        if let Some(ref res) = clean_result {
            updated.result_summary = Some(res.clone());
        }
        if let Some(ref hc) = clean_head {
            updated.head_commit = Some(hc.clone());
        }
        // How it ended: no check ran on this path, so a person's or an agent's transition is
        // recorded as not verified. A handoff that resumes or is still open has no closure.
        if next_status.is_terminal() || next_status == HandoffStatus::Blocked {
            updated.closed_by = Some(
                if origin == MessageOrigin::Person {
                    CLOSED_BY_PERSON
                } else {
                    CLOSED_BY_AGENT_TRANSITION
                }
                .to_string(),
            );
            updated.verified = Some(false);
            updated.commits_ahead = None;
        } else {
            updated.closed_by = None;
            updated.verified = None;
            updated.commits_ahead = None;
        }
        // Settled before the update is posted and the claims move: a refused one leaves nothing
        // behind.
        updated.seq = MAX_JSON_SAFE_SEQ;
        state.handoffs[idx] = updated.clone();
        let closed = close_lapsed_offers(&mut state, now);
        extras::make_handoffs_fit(&handoffs_path, STATE_FILE_CAP, &mut state, &clean_id)?;

        let to_target = if actor == updated.from_peer {
            updated.to_peer.as_str()
        } else {
            updated.from_peer.as_str()
        };
        let body = handoff_update_body(&updated, &actor);
        let prepared = prepare_bus_message(
            origin,
            &actor,
            Some(to_target),
            Some(&updated.thread_key),
            crate::engine::handoff::HANDOFF_UPDATE_KIND,
            &body,
            updated.branch.as_deref(),
            None,
            None,
            1,
            DEFAULT_MAX_HOPS,
            false,
            false,
            handoff_labels(&updated),
        )?;
        let planned_transfer = if next_status == HandoffStatus::Accepted
            && updated.transfer_claims
            && (!updated.files.is_empty() || !updated.symbols.is_empty())
        {
            Some(plan_lanes_claims_transfer_locked(
                &lanes_dir,
                repo_path,
                // Only its addressee can accept a handoff as an agent, and says where it is itself.
                origin == MessageOrigin::Agent,
                &updated.from_peer,
                &updated.to_peer,
                &updated.files,
                &updated.symbols,
                updated.worktree_path.as_deref(),
                // The path is the offerer's word, and the lane may hold more than what it gives.
                false,
                now,
            )?)
        } else {
            None
        };
        // The row goes first: the bus can still refuse it, and the two files after it are only
        // written.
        let msg = append_bus_message_in_lock(&lanes_dir, prepared)?;
        let bus_transfer = planned_transfer
            .map(PlannedClaimTransfer::write)
            .transpose()?;
        updated.seq = msg.seq;
        for stored in &mut state.handoffs {
            if stored.handoff_id == clean_id {
                stored.seq = msg.seq;
            }
        }

        let bytes = extras::encode(&handoffs_path, STATE_FILE_CAP, &state, None)?;
        write_durable_atomic_0600(&handoffs_path, &bytes).map_err(|e| {
            CommandError::from(format!("cannot write {}: {e}", handoffs_path.display()))
        })?;
        announce_closed_offers(&lanes_dir, &closed);
        Ok(Some((updated, msg, bus_transfer)))
    })?;
    let Some((mut handoff, msg, bus_transfer_opt)) = moved else {
        return Err(CommandError::from(format!(
            "handoff_lapsed: the offer '{clean_id}' passed its time limit before anyone accepted it and is now cancelled; ask for a new one"
        )));
    };

    // Steps 2 & 3 of claim transfer run strictly outside `.bus.lock`.
    if let Some(bus_outcome) = bus_transfer_opt {
        // From here on the handoff is accepted and its offerer told: an error would send the caller
        // to repeat what cannot be repeated. What went wrong is a warning in the answer.
        let (mut dirty_files_warning, file_claims) =
            finish_claim_transfer_unlocked(&repo, bus_outcome, &handoff.files, now);
        if file_claims.is_err() {
            log::warn!(
                target: "agent_bus",
                "a handoff was accepted and its lane claims moved, but the file-claims log could not be updated"
            );
            dirty_files_warning.push(
                "The lane claims moved, but the file-claims log could not be updated: it may still name the offerer for these files"
                    .to_string(),
            );
        }
        if !dirty_files_warning.is_empty() {
            handoff.dirty_files_warning = dirty_files_warning.clone();
            let stored = with_bus_lock(&lanes_dir, false, || {
                let handoffs_path = lanes_dir.join(HANDOFFS_FILE);
                let mut state = load_handoffs_for_write(&lanes_dir)?;
                if let Some(existing) = state
                    .handoffs
                    .iter_mut()
                    .find(|h| h.handoff_id == handoff.handoff_id)
                {
                    existing.dirty_files_warning = dirty_files_warning;
                    let bytes = encode_handoffs(&handoffs_path, &mut state, &handoff.handoff_id)?;
                    write_durable_atomic_0600(&handoffs_path, &bytes).map_err(|e| {
                        CommandError::from(format!("cannot write {}: {e}", handoffs_path.display()))
                    })?;
                }
                Ok(())
            });
            if stored.is_err() {
                log::warn!(
                    target: "agent_bus",
                    "a handoff was accepted, and its record does not name the files with uncommitted changes: the handoffs file could not be written"
                );
            }
        }
    }

    release_work_ref_if_ended(&repo, &handoff);
    show_in_app_inbox(&lanes_dir, &msg);
    Ok((handoff, msg))
}

/// The one place a handoff's snapshot ref is released when its record ends (completed, failed,
/// cancelled or declined), whoever ended it: the result tool, an agent's transition or a person
/// in the UI. A blocked handoff may resume, and one the clock ended may be at work, so their refs
/// stay until the 14-day sweep. Runs outside the bus lock.
fn release_work_ref_if_ended(repo: &Path, handoff: &AgentWorkHandoff) {
    if handoff.status.is_terminal() && !handoff.ended_by_clock() {
        crate::engine::handoff::drop_work_ref(repo, &handoff.handoff_id);
    }
}

/// Whether `actor` may move `handoff` to `next`. The addressee moves it; the offerer may only
/// cancel, and only while it is still open.
fn authorize_handoff_actor(
    handoff: &AgentWorkHandoff,
    peers: &[PeerRecord],
    actor: &str,
    next: HandoffStatus,
) -> Result<(), CommandError> {
    let is_addressee = acts_for(peers, &handoff.to_peer, actor);
    let is_offerer = is_sender(peers, &handoff.from_peer, actor);
    if next == HandoffStatus::Cancelled && is_offerer && !is_addressee {
        if !handoff.status.is_open() {
            return Err(CommandError::from(format!(
                "the offerer may cancel a handoff only while it is open; this one is {}",
                handoff.status.as_str()
            )));
        }
        return Ok(());
    }
    if is_addressee {
        return Ok(());
    }
    Err(CommandError::from(format!(
        "only the addressee ({}) may move this handoff to {}; {actor} is not it{}",
        handoff.to_peer,
        next.as_str(),
        if next == HandoffStatus::Cancelled {
            format!(
                ", and only the offerer ({}) may cancel it{}",
                handoff.from_peer,
                role_sender_note(peers, &handoff.from_peer, actor)
            )
        } else {
            String::new()
        }
    )))
}

/// What recording a result on a handoff's record did.
#[derive(Debug, Clone)]
pub struct RecordedResult {
    pub handoff: AgentWorkHandoff,
    /// Why the record did not move to the reported status, when it did not.
    pub note: Option<String>,
}

/// Records on the handoff's record how the addressee's result ended it: the state change a
/// result implies, with no bus message of its own (the result row is that message). A result may
/// skip a step the record has not seen (`offered` straight to `blocked`, `blocked` straight to
/// `completed`), so the intermediate state is passed through. A record already past the
/// reported state (a cancelled handoff answered late) stays as it is and says so in `note`:
/// the result row was posted either way. An offer only the clock closed is not past anything: its
/// addressee was at work without saying so. `Ok(None)` when no record exists (a kickoff row, a
/// handoff older than the records, or one whose record made room: [`handoff_status`] knows it, and
/// says what the result reported when only the clock had closed it and the result ends it).
pub fn record_handoff_result(
    repo_path: &str,
    handoff_id: &str,
    next: HandoffStatus,
    summary: Option<&str>,
    head_commit: Option<&str>,
    check: ResultCheck,
) -> Result<Option<RecordedResult>, CommandError> {
    let clean_id = sanitize_token("handoff_id", handoff_id, 64)?;
    let clean_summary = summary
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("result_summary", s, 4096))
        .transpose()?;
    let clean_head = head_commit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("head_commit", s, 128))
        .transpose()?;
    let (repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    let now = now_epoch_ms();
    let mut ended_without_record = false;
    let recorded = with_bus_lock(&lanes_dir, true, || {
        let handoffs_path = lanes_dir.join(HANDOFFS_FILE);
        let mut state = load_handoffs_for_write(&lanes_dir)?;
        let Some(idx) = state.handoffs.iter().position(|h| h.handoff_id == clean_id) else {
            if state.has_unread(&clean_id) {
                return Err(state.missing(&clean_id));
            }
            let mut dropped = state.dropped.iter_mut();
            if let Some(gone) = dropped
                .find(|d| d.by_clock && d.handoff_id == clean_id)
                .filter(|_| next.is_terminal())
            {
                gone.status = next;
                gone.by_clock = false;
                let bytes = encode_handoffs(&handoffs_path, &mut state, &clean_id)?;
                write_durable_atomic_0600(&handoffs_path, &bytes).map_err(|e| {
                    CommandError::from(format!("cannot write {}: {e}", handoffs_path.display()))
                })?;
                ended_without_record = true;
            }
            return Ok(None);
        };
        let current = if state.handoffs[idx].ended_by_clock() {
            HandoffStatus::Offered
        } else {
            state.handoffs[idx].status
        };
        let via = [HandoffStatus::Accepted, HandoffStatus::InProgress]
            .into_iter()
            .find(|mid| current.can_transition_to(*mid) && mid.can_transition_to(next));
        let reachable = current == next || current.can_transition_to(next) || via.is_some();
        let note = (!reachable).then(|| {
            format!(
                "the record is {} and stays; the reported {} was posted as a result row only",
                current.as_str(),
                next.as_str()
            )
        });
        let mut updated = state.handoffs[idx].clone();
        if note.is_none() {
            updated.status = next;
            if let Some(ref res) = clean_summary {
                updated.result_summary = Some(res.clone());
            }
            if let Some(ref head) = clean_head {
                updated.head_commit = Some(head.clone());
            }
            updated.closed_by = Some(CLOSED_BY_AGENT_RESULT.to_string());
            updated.verified = Some(check.verified);
            updated.commits_ahead = check.commits_ahead;
        }
        if updated != state.handoffs[idx] {
            updated.updated_at_ms = now;
            state.handoffs[idx] = updated.clone();
            let bytes = encode_handoffs(&handoffs_path, &mut state, &clean_id)?;
            write_durable_atomic_0600(&handoffs_path, &bytes).map_err(|e| {
                CommandError::from(format!("cannot write {}: {e}", handoffs_path.display()))
            })?;
        }
        Ok(Some(RecordedResult {
            handoff: updated,
            note,
        }))
    })?;
    if let Some(done) = recorded.as_ref().filter(|r| r.note.is_none()) {
        release_work_ref_if_ended(&repo, &done.handoff);
    }
    if ended_without_record {
        crate::engine::handoff::drop_work_ref(&repo, &clean_id);
    }
    Ok(recorded)
}

/// Ids of the handoffs whose record is still open: a snapshot ref of one is kept whatever its
/// age. A record this build cannot read counts as open, because it may be.
pub fn open_handoff_ids(repo_path: &str) -> Result<BTreeSet<String>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: HandoffsState =
            read_json_bounded(&lanes_dir.join(HANDOFFS_FILE), 4 * 1024 * 1024)?;
        let unread = state.unread.iter().filter_map(unread_handoff_id);
        let mut ids: BTreeSet<String> = unread.map(str::to_string).collect();
        ids.extend(
            state
                .handoffs
                .into_iter()
                .filter(|h| h.status.is_open())
                .map(|h| h.handoff_id),
        );
        Ok(ids)
    })
}

/// Ids of the handoffs whose snapshot ref the sweep keeps at `now_ms`: the open ones, and an offer
/// only the clock ended for [`crate::engine::handoff::WORK_REF_MAX_AGE_SECS`] after it was closed.
/// The snapshot's own age is no measure there, since an old offer can be closed long after its
/// time ran out, and a late result still counts.
pub fn handoff_ids_keeping_refs(
    repo_path: &str,
    now_ms: u64,
) -> Result<BTreeSet<String>, CommandError> {
    let mut ids = open_handoff_ids(repo_path)?;
    let grace_ms = crate::engine::handoff::WORK_REF_MAX_AGE_SECS.unsigned_abs() * 1000;
    ids.extend(
        list_work_handoffs(repo_path, None, None)?
            .into_iter()
            .filter(|h| h.ended_by_clock() && now_ms.saturating_sub(h.updated_at_ms) <= grace_ms)
            .map(|h| h.handoff_id),
    );
    Ok(ids)
}

/// Thread keys of the handoffs that have ended, their record dropped or not, read best-effort
/// beside `messages.json` (an unreadable file reads as none, which pins more rather than less). One
/// only the clock ended is not among them: a late result still has to find the offer it answers.
fn terminal_handoff_threads(lanes_dir: &Path) -> HashSet<String> {
    read_json_bounded::<HandoffsState>(&lanes_dir.join(HANDOFFS_FILE), 4 * 1024 * 1024)
        .map(|state| {
            let dropped = state.dropped.iter().filter(|d| !d.by_clock);
            let mut threads: HashSet<String> = dropped.map(DroppedHandoff::thread).collect();
            threads.extend(
                state
                    .handoffs
                    .into_iter()
                    .filter(|h| h.status.is_terminal() && !h.ended_by_clock())
                    .map(|h| h.thread_key),
            );
            threads
        })
        .unwrap_or_default()
}

/// Thread keys of the handoffs that are not open, by the clock too, their record dropped or not.
pub(crate) fn ended_handoff_threads(repo_path: &str) -> Result<HashSet<String>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: HandoffsState =
            read_json_bounded(&lanes_dir.join(HANDOFFS_FILE), STATE_FILE_CAP)?;
        let dropped = state.dropped.iter().map(DroppedHandoff::thread);
        let mut threads: HashSet<String> = dropped.collect();
        let ended = state
            .handoffs
            .into_iter()
            .filter(|h| h.status.is_terminal());
        threads.extend(ended.map(|h| h.thread_key));
        Ok(threads)
    })
}

/// Reads a single durable work handoff by `handoff_id`. One another build recorded in a form
/// this one cannot read is an error that starts with `handoff_unreadable:`, not a missing one.
pub fn get_work_handoff(
    repo_path: &str,
    handoff_id: &str,
) -> Result<Option<AgentWorkHandoff>, CommandError> {
    let clean_id = sanitize_token("handoff_id", handoff_id, 64)?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: HandoffsState =
            read_json_bounded(&lanes_dir.join(HANDOFFS_FILE), 4 * 1024 * 1024)?;
        if state.has_unread(&clean_id) {
            return Err(state.missing(&clean_id));
        }
        let now = now_epoch_ms();
        Ok(state
            .handoffs
            .into_iter()
            .find(|h| h.handoff_id == clean_id)
            .map(|h| h.read_at(now)))
    })
}

/// Where a handoff stands, or how it ended if its record made room for a newer one. `Ok(None)`
/// when none is known by this id.
pub(crate) fn handoff_status(
    repo_path: &str,
    handoff_id: &str,
) -> Result<Option<HandoffStatus>, CommandError> {
    if let Some(record) = get_work_handoff(repo_path, handoff_id)? {
        return Ok(Some(record.status));
    }
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: HandoffsState =
            read_json_bounded(&lanes_dir.join(HANDOFFS_FILE), STATE_FILE_CAP)?;
        let mut dropped = state.dropped.iter();
        let found = dropped.find(|d| d.handoff_id == handoff_id.trim());
        Ok(found.map(|d| d.status))
    })
}

/// Lists durable work handoffs in `lanes/handoffs.json`, optionally filtered by peer
/// (with UUID-alias matching) and/or [`HandoffStatus`], newest updated first.
pub fn list_work_handoffs(
    repo_path: &str,
    peer_filter: Option<&str>,
    status_filter: Option<HandoffStatus>,
) -> Result<Vec<AgentWorkHandoff>, CommandError> {
    list_work_handoffs_filtered(
        repo_path,
        WorkHandoffFilter {
            peer: peer_filter.map(str::to_string),
            status: status_filter,
            job_id: None,
        },
    )
}

/// [`list_work_handoffs`] with every filter. A job matches the id a handoff was offered under,
/// or its task's for one recorded before handoffs named a job. An offer whose time has passed is
/// still listed as offered, with `lapsed` set, until the next write closes it.
pub fn list_work_handoffs_filtered(
    repo_path: &str,
    filter: WorkHandoffFilter,
) -> Result<Vec<AgentWorkHandoff>, CommandError> {
    let status_filter = filter.status;
    let clean_job = filter.job_id.as_deref().and_then(job_id_for_task);
    let clean_peer = filter
        .peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| sanitize_token("peer", s, 128))
        .transpose()?;
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: HandoffsState =
            read_json_bounded(&lanes_dir.join(HANDOFFS_FILE), 4 * 1024 * 1024)?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let peer_aliases = clean_peer
            .as_ref()
            .map(|p| names_on_rows(&peers_state.peers, p));
        let now = now_epoch_ms();
        let mut out: Vec<AgentWorkHandoff> = state
            .handoffs
            .into_iter()
            .filter(|h| status_filter.is_none_or(|st| h.status == st))
            .filter(|h| {
                clean_job
                    .as_ref()
                    .is_none_or(|want| h.job().as_ref() == Some(want))
            })
            .filter(|h| {
                peer_aliases.as_ref().is_none_or(|aliases| {
                    alias_matches_set(&h.from_peer, aliases)
                        || alias_matches_set(&h.to_peer, aliases)
                })
            })
            .map(|h| h.read_at(now))
            .collect();
        out.sort_by_key(|h| std::cmp::Reverse((h.updated_at_ms, h.seq)));
        Ok(out)
    })
}

/// Lists aggregated inbox threads grouped by `thread_key` (or message sequence),
/// resolving status, latest ask/handoff, and reply timeline modeled on Vespin.
pub fn list_inbox_threads(
    repo_path: &str,
    agent_id: Option<&str>,
    status_filter: Option<&str>,
) -> Result<Vec<AgentInboxThread>, CommandError> {
    list_inbox_threads_filtered(
        repo_path,
        InboxThreadFilter {
            agent_id: agent_id.map(str::to_string),
            status: status_filter.map(str::to_string),
            ..Default::default()
        },
    )
}

/// [`list_inbox_threads`] with every filter of [`InboxThreadFilter`].
pub fn list_inbox_threads_filtered(
    repo_path: &str,
    filter: InboxThreadFilter,
) -> Result<Vec<AgentInboxThread>, CommandError> {
    list_inbox_threads_reporting(repo_path, filter).map(|listing| listing.threads)
}

/// [`list_inbox_threads_filtered`], with what the list leaves out.
pub fn list_inbox_threads_reporting(
    repo_path: &str,
    filter: InboxThreadFilter,
) -> Result<InboxThreadListing, CommandError> {
    let target_filter = match filter
        .agent_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(a) => Some(sanitize_token("agent_id", a, 128)?),
        None => None,
    };
    let peer_filter = match filter
        .peer
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(p) => Some(sanitize_token("peer", p, 128)?),
        None => None,
    };
    let clean_status = filter
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all")
        .map(|s| s.to_ascii_lowercase());
    let clean_kind = filter
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "all")
        .map(str::to_string);
    let clean_job = filter.job_id.as_deref().and_then(job_id_for_task);
    let unread_by = match filter.unread_by.as_deref().map(str::trim) {
        Some("") => Some(None),
        Some(reader) => Some(Some(sanitize_token("agent_id", reader, 128)?)),
        None => None,
    };

    let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)?;
    with_bus_lock(&lanes_dir, false, || {
        let state: MessagesState = read_messages_readonly(&lanes_dir.join(MESSAGES_FILE))?;
        let peers_state: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        // A handoff thread's standing is its record's, not the last row's: a blocked result is
        // still an open handoff, and an update row says nothing about how it ended.
        let records =
            read_json_bounded::<HandoffsState>(&lanes_dir.join(HANDOFFS_FILE), STATE_FILE_CAP);
        let (handoff_status_by_thread, handoffs_error): (HashMap<String, HandoffStatus>, _) =
            match records {
                Ok(state) => {
                    let dropped = state.dropped.iter().map(|d| (d.thread(), d.status));
                    let mut statuses: HashMap<String, HandoffStatus> = dropped.collect();
                    let recorded = state.handoffs.into_iter();
                    statuses.extend(recorded.map(|h| (h.thread_key, h.status)));
                    (statuses, None)
                }
                Err(error) => (HashMap::new(), Some(error.into_message())),
            };
        let unread_aliases = unread_by.as_ref().map(|reader| {
            reader
                .as_ref()
                .map(|name| names_on_rows(&peers_state.peers, name))
        });
        let target_aliases = target_filter
            .as_ref()
            .map(|name| names_on_rows(&peers_state.peers, name));
        let peer_aliases = peer_filter
            .as_ref()
            .map(|p| names_on_rows(&peers_state.peers, p));

        let mut thread_map: HashMap<String, Vec<AgentBusMessage>> = HashMap::new();
        for msg in state.messages {
            let key = thread_of(&msg);
            thread_map.entry(key).or_default().push(msg);
        }

        let mut threads = Vec::new();
        for (key, mut msgs) in thread_map {
            if filter.thread_key.as_ref().is_some_and(|want| *want != key) {
                continue;
            }
            msgs.sort_by_key(|m| m.seq);
            let unread = |m: &AgentBusMessage| match &unread_aliases {
                None => true,
                Some(None) => m.read_by.is_empty(),
                Some(Some(own)) => {
                    !alias_matches_set(&m.from_agent, own)
                        && !m.read_by.iter().any(|r| alias_matches_set(r, own))
                }
            };
            if !msgs.iter().any(unread) {
                continue;
            }

            if let Some(aliases) = &target_aliases {
                let touches_agent = msgs.iter().any(|m| {
                    alias_matches_set(&m.from_agent, aliases)
                        || m.to_agent
                            .as_deref()
                            .is_none_or(|to| alias_matches_set(to, aliases))
                });
                if !touches_agent {
                    continue;
                }
            }
            if let Some(aliases) = &peer_aliases {
                let touches_peer = msgs.iter().any(|m| {
                    alias_matches_set(&m.from_agent, aliases)
                        || m.to_agent
                            .as_deref()
                            .is_some_and(|t| alias_matches_set(t, aliases))
                });
                if !touches_peer {
                    continue;
                }
            }
            if let Some(ref want_kind) = clean_kind {
                if !msgs.iter().any(|m| &m.kind == want_kind) {
                    continue;
                }
            }
            if clean_job.is_some() && !msgs.iter().any(|m| m.job_id == clean_job) {
                continue;
            }

            let from_agent = match msgs.first() {
                Some(m) => m.from_agent.clone(),
                None => continue,
            };
            let to_agent = match msgs.first() {
                Some(m) => m.to_agent.clone(),
                None => continue,
            };
            let first_body = match msgs.first() {
                Some(m) => m.body.clone(),
                None => continue,
            };
            let latest = match msgs.last() {
                Some(m) => m.clone(),
                None => continue,
            };

            let mut status = "settled".to_string();
            // Whether a row that can end asks was the last to say how the thread stands.
            let mut ended = false;
            let mut raw_handoff_status: Option<String> = None;
            let mut ask_type = None;
            let mut ask_title = None;

            for msg in &msgs {
                ended = match msg.kind.as_str() {
                    "ask" | crate::engine::handoff::HANDOFF_KIND => false,
                    kind => ended || closes_open_ask(kind),
                };
                if msg.kind == "ask" {
                    status = "open".to_string();
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg.body) {
                        if let Some(t) = val.get("ask_type").and_then(|v| v.as_str()) {
                            ask_type = Some(t.to_string());
                        }
                        if let Some(q) = val
                            .get("question")
                            .or_else(|| val.get("title"))
                            .or_else(|| val.get("prompt"))
                            .and_then(|v| v.as_str())
                        {
                            ask_title = Some(q.to_string());
                        }
                    }
                } else if msg.kind == "handoff" {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&msg.body) {
                        if let Some(t) = val.get("title").and_then(|v| v.as_str()) {
                            ask_title = Some(t.to_string());
                        }
                        let hst = val
                            .get("status")
                            .and_then(|v| v.as_str())
                            .map(|s| s.trim().to_ascii_lowercase())
                            .unwrap_or_else(|| "offered".to_string());
                        status = match hst.as_str() {
                            "offered" | "accepted" | "in_progress" => "open".to_string(),
                            "completed" => "answered".to_string(),
                            "declined" | "cancelled" | "canceled" => "withdrawn".to_string(),
                            "failed" => "failed".to_string(),
                            _ => "open".to_string(),
                        };
                        raw_handoff_status = Some(hst);
                    } else {
                        status = "open".to_string();
                    }
                } else if msg.kind == "withdraw" || msg.kind == "withdrawn" {
                    status = "withdrawn".to_string();
                } else if closes_open_ask(&msg.kind) {
                    status = "answered".to_string();
                }
            }

            // It ended one asker's ask, and another's may still wait.
            let open_asks: Vec<u64> = asks::open_asks(msgs.iter()).iter().map(|m| m.seq).collect();
            if ended && !open_asks.is_empty() {
                status = "open".to_string();
            }

            if let Some(recorded) = handoff_status_by_thread.get(&key) {
                status = match recorded {
                    HandoffStatus::Offered
                    | HandoffStatus::Accepted
                    | HandoffStatus::InProgress
                    | HandoffStatus::Blocked => "open",
                    HandoffStatus::Completed => "answered",
                    HandoffStatus::Declined | HandoffStatus::Cancelled => "withdrawn",
                    HandoffStatus::Failed => "failed",
                }
                .to_string();
                raw_handoff_status = Some(recorded.as_str().to_string());
            }

            if let Some(ref want_st) = clean_status {
                let matches_status =
                    status == *want_st || raw_handoff_status.as_deref() == Some(want_st.as_str());
                if !matches_status {
                    continue;
                }
            }

            let title = ask_title.unwrap_or_else(|| {
                let b = first_body.trim();
                if b.starts_with('{') {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(b) {
                        if let Some(q) = val
                            .get("question")
                            .or_else(|| val.get("title"))
                            .or_else(|| val.get("prompt"))
                            .and_then(|v| v.as_str())
                        {
                            return q.to_string();
                        }
                    }
                }
                if b.chars().count() > 60 {
                    let end = b
                        .char_indices()
                        .nth(57)
                        .map(|(idx, _)| idx)
                        .unwrap_or(b.len());
                    format!("{}…", &b[..end])
                } else if !b.is_empty() {
                    b.to_string()
                } else {
                    key.clone()
                }
            });

            threads.push(AgentInboxThread {
                thread_key: key,
                title,
                status,
                ask_type,
                latest_msg: latest.clone(),
                messages: msgs,
                from_agent,
                to_agent,
                updated_at_ms: latest.created_at_ms,
                open_asks,
            });
        }

        threads.sort_by_key(|t| std::cmp::Reverse((t.updated_at_ms, t.latest_msg.seq)));
        let total = threads.len();
        if let Some(limit) = filter.limit {
            threads.truncate(limit.clamp(1, 256));
        }
        Ok(InboxThreadListing {
            threads,
            total,
            handoffs_error,
        })
    })
}

fn normalize_claim_path_key(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while let Some(stripped) = s.strip_prefix("./") {
        s = stripped.to_string();
    }
    s.trim_matches('/').to_string()
}

/// Resolves the symbols scoped to `normalized_file` for a lane/request.
///
/// When `file_symbols` is non-empty, only symbols explicitly bound to
/// `normalized_file` apply — other files remain unscoped (whole-file).
/// For legacy records with empty `file_symbols`, flat `claimed_symbols`
/// apply only when the claim names that single file exclusively so symbols
/// never bleed across multiple files.
pub(crate) fn effective_symbols_for_file(
    claimed_files: &[String],
    flat_symbols: &[String],
    file_symbols: &BTreeMap<String, Vec<String>>,
    normalized_file: &str,
) -> Vec<String> {
    if normalized_file.is_empty() {
        return Vec::new();
    }
    if !file_symbols.is_empty() {
        let mut syms = BTreeSet::new();
        for (path_key, values) in file_symbols {
            if normalize_claim_path_key(path_key) == normalized_file {
                for sym in values {
                    let trimmed = sym.trim();
                    if !trimmed.is_empty() {
                        syms.insert(trimmed.to_string());
                    }
                }
            }
        }
        return syms.into_iter().collect();
    }
    if claimed_files.len() == 1 && normalize_claim_path_key(&claimed_files[0]) == normalized_file {
        let mut syms = BTreeSet::new();
        for sym in flat_symbols {
            let trimmed = sym.trim();
            if !trimmed.is_empty() {
                syms.insert(trimmed.to_string());
            }
        }
        return syms.into_iter().collect();
    }
    Vec::new()
}

fn shared_symbols_between(a: &[String], b: &[String]) -> Vec<String> {
    let set_b: BTreeSet<&str> = b
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let mut hits = BTreeSet::new();
    for sym in a {
        let trimmed = sym.trim();
        if !trimmed.is_empty() && set_b.contains(trimmed) {
            hits.insert(trimmed.to_string());
        }
    }
    hits.into_iter().collect()
}

fn is_disjoint_file_symbol_claim(
    norm_a: &str,
    norm_b: &str,
    syms_a: &[String],
    syms_b: &[String],
) -> bool {
    norm_a == norm_b
        && !syms_a.is_empty()
        && !syms_b.is_empty()
        && shared_symbols_between(syms_a, syms_b).is_empty()
}

fn paths_overlap(a: &str, b: &str) -> bool {
    a == b || a.starts_with(&format!("{b}/")) || b.starts_with(&format!("{a}/"))
}

fn compute_claim_conflicts(lanes: &[AgentLaneClaim]) -> Vec<ClaimConflict> {
    let mut out = Vec::new();
    for i in 0..lanes.len() {
        for j in (i + 1)..lanes.len() {
            let la = &lanes[i];
            let lb = &lanes[j];
            if la.agent_id == lb.agent_id
                || (la.session_id.is_some() && la.session_id == lb.session_id)
            {
                continue;
            }
            let mut file_hits = BTreeSet::new();
            let mut sym_hits = BTreeSet::new();
            for fa in &la.claimed_files {
                let norm_a = normalize_claim_path_key(fa);
                for fb in &lb.claimed_files {
                    let norm_b = normalize_claim_path_key(fb);
                    if paths_overlap(&norm_a, &norm_b) {
                        let syms_a = effective_symbols_for_file(
                            &la.claimed_files,
                            &la.claimed_symbols,
                            &la.file_symbols,
                            &norm_a,
                        );
                        let syms_b = effective_symbols_for_file(
                            &lb.claimed_files,
                            &lb.claimed_symbols,
                            &lb.file_symbols,
                            &norm_b,
                        );
                        if is_disjoint_file_symbol_claim(&norm_a, &norm_b, &syms_a, &syms_b) {
                            continue;
                        }
                        if norm_a == norm_b {
                            for s in shared_symbols_between(&syms_a, &syms_b) {
                                sym_hits.insert(s);
                            }
                        }
                        let narrower = if fa.len() >= fb.len() { fa } else { fb };
                        file_hits.insert(narrower.clone());
                    }
                }
            }
            for s in shared_symbols_between(&la.claimed_symbols, &lb.claimed_symbols) {
                sym_hits.insert(s);
            }

            if !file_hits.is_empty() || !sym_hits.is_empty() {
                out.push(ClaimConflict {
                    agent_a: la.agent_id.clone(),
                    branch_a: la.branch.clone(),
                    agent_b: lb.agent_id.clone(),
                    branch_b: lb.branch.clone(),
                    overlapping_files: file_hits.into_iter().collect(),
                    overlapping_symbols: sym_hits.into_iter().collect(),
                });
            }
        }
    }
    out
}

/// Pairs of lanes that edit the same graph node, or where one edits a caller of what the other
/// edits. A body-only edit does not affect a function's callers, so the called side counts only
/// when it is in `signature_changed`, or when its lane has no entry there.
fn compute_semantic_conflicts(
    overlays: &[(String, Option<String>, RoaringBitmap)],
    signature_changed: &HashMap<String, RoaringBitmap>,
    csr: &devmap_store::CsrGraphReader,
) -> Vec<SemanticLaneConflict> {
    let affects_callers = |worktree: &str, node: u32| {
        signature_changed
            .get(worktree)
            .is_none_or(|nodes| nodes.contains(node))
    };
    let mut conflicts = Vec::new();
    for i in 0..overlays.len() {
        for j in (i + 1)..overlays.len() {
            let (wt_a, br_a, bits_a) = &overlays[i];
            let (wt_b, br_b, bits_b) = &overlays[j];
            if bits_a.is_empty() || bits_b.is_empty() {
                continue;
            }
            let vec_a = bits_a.to_vec();
            let vec_b = bits_b.to_vec();

            let mut direct_overlap = 0usize;
            let mut linked_1hop = 0usize;

            for &u in &vec_a {
                if bits_b.contains(u) {
                    direct_overlap += 1;
                }
                for &target in csr.outgoing_edges(u) {
                    if target != u && bits_b.contains(target) && affects_callers(wt_b, target) {
                        linked_1hop += 1;
                    }
                }
            }
            for &v in &vec_b {
                for &target in csr.outgoing_edges(v) {
                    if target != v && bits_a.contains(target) && affects_callers(wt_a, target) {
                        linked_1hop += 1;
                    }
                }
            }

            if direct_overlap > 0 || linked_1hop > 0 {
                let relation = if direct_overlap > 0 {
                    "same_csr_node"
                } else {
                    "caller_callee_1hop"
                };
                conflicts.push(SemanticLaneConflict {
                    worktree_a: wt_a.clone(),
                    branch_a: br_a.clone(),
                    worktree_b: wt_b.clone(),
                    branch_b: br_b.clone(),
                    relation: relation.to_string(),
                    direct_dirty_node_overlap: direct_overlap,
                    caller_callee_linked_nodes: linked_1hop,
                });
            }
        }
    }
    conflicts
}

/// Study 009 double-gated multi-hop semantic collision prediction extending
/// [`compute_semantic_conflicts`] with bounded k-hop CSR blast-radius intersection,
/// colliding symbol names, edge paths, and optional DevMap MCP AST checks.
#[cfg(feature = "research-semantic-collision")]
pub fn compute_semantic_conflicts_multihop(
    overlays: &[(String, Option<String>, RoaringBitmap)],
    csr: &devmap_store::CsrGraphReader,
    symbol_table: &crate::engine::research_semantic_collision::CsrSymbolTable,
    config: &crate::engine::research_semantic_collision::MultiHopConfig,
    repo_opt: Option<&Path>,
) -> Result<
    Vec<crate::engine::research_semantic_collision::MultiHopSemanticConflict>,
    crate::engine::research_semantic_collision::SemanticCollisionError,
> {
    crate::engine::research_semantic_collision::compute_multihop_semantic_conflicts(
        overlays,
        csr,
        symbol_table,
        config,
        repo_opt,
    )
}

/// Study 009 double-gated multi-hop preflight check extending `preflight_lane_change`
/// with bounded k-hop CSR blast-radius intersection and colliding symbol metadata.
#[cfg(feature = "research-semantic-collision")]
#[allow(clippy::too_many_arguments)]
pub fn preflight_lane_change_multihop(
    checkout_ref: &str,
    cand_branch: Option<&str>,
    cand_bits: &RoaringBitmap,
    overlays: &[(String, Option<String>, RoaringBitmap)],
    csr: &devmap_store::CsrGraphReader,
    symbol_table: &crate::engine::research_semantic_collision::CsrSymbolTable,
    config: &crate::engine::research_semantic_collision::MultiHopConfig,
    repo_opt: Option<&Path>,
) -> Result<
    Vec<crate::engine::research_semantic_collision::MultiHopSemanticConflict>,
    crate::engine::research_semantic_collision::SemanticCollisionError,
> {
    crate::engine::research_semantic_collision::preflight_multihop_lane_change(
        checkout_ref,
        cand_branch,
        cand_bits,
        overlays,
        csr,
        symbol_table,
        config,
        repo_opt,
    )
}

/// Study 010 double-gated complexity-adaptive provider-class fan-out extending
/// [`resolve_provider_class`] with deterministic local-metric target capping.
#[cfg(feature = "research-task-routing")]
pub fn resolve_provider_class_adaptive(
    peers: &[ReconciledPeer],
    target: &str,
    from_peer: &str,
    metrics: &crate::engine::research_task_routing::RepoComplexityMetrics,
) -> Result<
    (
        Vec<ReconciledPeer>,
        crate::engine::research_task_routing::BusFanoutRecommendation,
    ),
    crate::engine::research_task_routing::TaskRoutingError,
> {
    let mut matched = resolve_provider_class(peers, target, from_peer).map_err(|e| {
        crate::engine::research_task_routing::TaskRoutingError::OperationFailed(format!("{e:?}"))
    })?;
    matched.sort_by(|a, b| a.record.peer_id.cmp(&b.record.peer_id));
    let rec =
        crate::engine::research_task_routing::recommend_agent_bus_fanout(metrics, matched.len())?;
    matched.truncate(rec.max_targets);
    Ok((matched, rec))
}

fn merge_file_claims_into_radar_holders(
    repo: &Path,
    lanes: &[AgentLaneClaim],
    non_bare: &[&WorktreeInfo],
    scan_errors: &mut Vec<RadarScanError>,
    anchor_path: &Path,
) -> Vec<AgentLaneClaim> {
    let mut holders = lanes.to_vec();
    let read =
        match crate::insights::claims::read_for_worktree(repo, crate::insights::claims::now_ms()) {
            Ok(r) => r,
            Err(err) => {
                scan_errors.push(RadarScanError {
                    worktree: anchor_path.to_string_lossy().into_owned(),
                    error: format!("file-claims.jsonl read failed: {err}"),
                });
                return holders;
            }
        };
    if read.untrusted || read.rows.is_empty() {
        return holders;
    }

    let branch_for_wt = |wt: &str| -> String {
        let wt_canon = fs::canonicalize(wt).ok();
        non_bare
            .iter()
            .find(|info| {
                info.path == wt
                    || wt_canon
                        .as_ref()
                        .is_some_and(|c| fs::canonicalize(&info.path).ok().as_ref() == Some(c))
            })
            .and_then(|info| info.branch.clone())
            .unwrap_or_else(|| "(unregistered)".to_string())
    };

    struct GroupedFileClaim {
        session_id: Option<String>,
        paths: BTreeSet<String>,
        symbols: BTreeSet<String>,
        file_symbols: BTreeMap<String, BTreeSet<String>>,
        unscoped_paths: BTreeSet<String>,
        ts_ms: u64,
    }

    let mut grouped: HashMap<(String, String), GroupedFileClaim> = HashMap::new();
    for fc in read.rows {
        let holder_id = if let Some(ref sid) = fc.session_id {
            format!("session:{sid}")
        } else if let Some(ref rid) = fc.run_id {
            format!("run:{rid}")
        } else {
            format!("worktree:{}", fc.worktree)
        };
        let wt_key = fs::canonicalize(&fc.worktree)
            .ok()
            .map(|p| crate::engine::process::plain_path_text(&p.to_string_lossy()))
            .unwrap_or_else(|| fc.worktree.clone());
        let entry = grouped
            .entry((holder_id, wt_key))
            .or_insert_with(|| GroupedFileClaim {
                session_id: fc.session_id.clone(),
                paths: BTreeSet::new(),
                symbols: BTreeSet::new(),
                file_symbols: BTreeMap::new(),
                unscoped_paths: BTreeSet::new(),
                ts_ms: fc.ts_ms,
            });
        let norm_path = normalize_claim_path_key(&fc.path);
        entry.paths.insert(fc.path.clone());
        let mut row_syms_for_path: Vec<String> = Vec::new();
        if !fc.file_symbols.is_empty() {
            for (k, syms) in &fc.file_symbols {
                let norm_k = normalize_claim_path_key(k);
                let mut clean_syms = Vec::new();
                for raw_symbol in syms {
                    let trimmed = raw_symbol.trim();
                    if !trimmed.is_empty() {
                        entry.symbols.insert(trimmed.to_string());
                        clean_syms.push(trimmed.to_string());
                    }
                }
                if !clean_syms.is_empty() {
                    if norm_k == norm_path {
                        row_syms_for_path.extend(clean_syms.iter().cloned());
                    }
                    entry
                        .file_symbols
                        .entry(norm_k)
                        .or_default()
                        .extend(clean_syms);
                }
            }
        } else {
            for raw_symbol in &fc.claimed_symbols {
                let trimmed = raw_symbol.trim();
                if !trimmed.is_empty() {
                    entry.symbols.insert(trimmed.to_string());
                    row_syms_for_path.push(trimmed.to_string());
                }
            }
            if !row_syms_for_path.is_empty() {
                entry
                    .file_symbols
                    .entry(norm_path.clone())
                    .or_default()
                    .extend(row_syms_for_path.iter().cloned());
            }
        }
        if row_syms_for_path.is_empty() {
            entry.unscoped_paths.insert(norm_path);
        }
        entry.ts_ms = entry.ts_ms.max(fc.ts_ms);
    }

    let mut sorted_groups: Vec<_> = grouped.into_iter().collect();
    sorted_groups.sort_by(|a, b| a.0.cmp(&b.0));

    for ((holder_id, wt_key), group) in sorted_groups {
        let GroupedFileClaim {
            session_id,
            paths,
            symbols,
            mut file_symbols,
            unscoped_paths,
            ts_ms,
        } = group;
        for unscoped in &unscoped_paths {
            file_symbols.remove(unscoped);
        }
        let file_symbols_map: BTreeMap<String, Vec<String>> = file_symbols
            .into_iter()
            .filter(|(_, syms)| !syms.is_empty())
            .map(|(k, syms)| (k, syms.into_iter().collect()))
            .collect();
        let lane_agent_from_run = holder_id.strip_prefix("run:lane:").map(str::to_string);
        if let Some(existing) = holders.iter_mut().find(|lane| {
            lane.agent_id == holder_id
                || lane_agent_from_run
                    .as_deref()
                    .is_some_and(|a| lane.agent_id == a)
                || (session_id.is_some() && lane.session_id == session_id)
        }) {
            // Preserve any legacy single-file symbol binding on `existing` before
            // adding additional paths from `file-claims.jsonl`.
            if existing.file_symbols.is_empty()
                && existing.claimed_files.len() == 1
                && !existing.claimed_symbols.is_empty()
            {
                let key = normalize_claim_path_key(&existing.claimed_files[0]);
                existing
                    .file_symbols
                    .insert(key, existing.claimed_symbols.clone());
            }
            let mut merged: BTreeSet<String> = existing.claimed_files.iter().cloned().collect();
            merged.extend(paths);
            existing.claimed_files = merged.into_iter().collect();
            if !symbols.is_empty() {
                let mut merged_symbols: BTreeSet<String> =
                    existing.claimed_symbols.iter().cloned().collect();
                merged_symbols.extend(symbols);
                existing.claimed_symbols = merged_symbols.into_iter().collect();
            }
            for (k, syms) in file_symbols_map {
                let entry = existing.file_symbols.entry(k).or_default();
                let merged_entry: BTreeSet<String> = entry.drain(..).chain(syms).collect();
                *entry = merged_entry.into_iter().collect();
            }
            for unscoped in &unscoped_paths {
                existing.file_symbols.remove(unscoped);
            }
            continue;
        }
        holders.push(AgentLaneClaim {
            agent_id: holder_id,
            branch: branch_for_wt(&wt_key),
            worktree_path: Some(wt_key),
            sparse_cone: Vec::new(),
            claimed_files: paths.into_iter().collect(),
            claimed_symbols: symbols.into_iter().collect(),
            file_symbols: file_symbols_map,
            updated_at_ms: ts_ms,
            expires_at_ms: None,
            owner_pid: None,
            owner_proc_identity: None,
            owner_proc_start_ns: None,
            session_id,
            handed_over_files: Vec::new(),
            handed_over_symbols: Vec::new(),
        });
    }
    holders
}

/// Runs Layer 3 ODB merge conflict checks via `insights::merge_conflicts::merge_conflicts_from_lanes`.
fn radar_odb_conflicts(
    anchor_path: &Path,
    non_bare: &[&WorktreeInfo],
    active_paths: &HashSet<String>,
    max_pairs: usize,
    odb_budget: Duration,
) -> (Vec<OdbPairConflict>, bool, Vec<RadarScanError>) {
    let mut errors = Vec::new();
    if non_bare.len() <= 1 {
        return (Vec::new(), false, errors);
    }
    if odb_budget.is_zero() {
        errors.push(RadarScanError {
            worktree: anchor_path.to_string_lossy().into_owned(),
            error: "ODB merge layer skipped: 25s radar budget exhausted".to_string(),
        });
        return (Vec::new(), true, errors);
    }

    let mc = crate::insights::merge_conflicts::merge_conflicts_from_lanes(
        anchor_path,
        non_bare,
        Some(active_paths),
        max_pairs,
        odb_budget,
    );
    let branch_for = |path: &str| -> Option<String> {
        non_bare
            .iter()
            .find(|w| w.path == path)
            .and_then(|w| w.branch.clone())
    };
    let mut conflicts = Vec::new();
    for item in mc.items {
        let branch_a = branch_for(&item.a_path);
        let branch_b = branch_for(&item.b_path);
        match item.verdict {
            MergeCandidate::Clean { .. } => {}
            MergeCandidate::Conflict { paths, paths_total } => {
                conflicts.push(OdbPairConflict {
                    worktree_a: item.a_path,
                    branch_a,
                    worktree_b: item.b_path,
                    branch_b,
                    state: "conflict".to_string(),
                    paths,
                    paths_total,
                    reason: None,
                });
            }
            MergeCandidate::Unknown { reason } => {
                conflicts.push(OdbPairConflict {
                    worktree_a: item.a_path,
                    branch_a,
                    worktree_b: item.b_path,
                    branch_b,
                    state: "unknown".to_string(),
                    paths: Vec::new(),
                    paths_total: 0,
                    reason: Some(reason),
                });
            }
        }
    }
    if !mc.ok && conflicts.is_empty() && !mc.error.is_empty() {
        errors.push(RadarScanError {
            worktree: anchor_path.to_string_lossy().into_owned(),
            error: format!("ODB merge layer skipped: {}", mc.error),
        });
    }
    (conflicts, mc.truncated, errors)
}

/// Resolves user-supplied peer Git refs (such as fetched `refs/waylode/pr/<n>/head`
/// refs in CI) into read-only synthetic `WorktreeInfo` lanes for ODB merge-tree
/// comparison against local worktrees.
fn resolve_peer_ref_lanes(
    anchor_path: &Path,
    peer_refs: &[String],
    scan_errors: &mut Vec<RadarScanError>,
) -> Vec<WorktreeInfo> {
    let mut seen = HashSet::new();
    let mut lanes = Vec::new();
    for raw in peer_refs {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        let valid = !trimmed.starts_with('-')
            && !trimmed.contains('\0')
            && !trimmed.chars().any(|c| c.is_control())
            && (crate::engine::git_writer::is_full_oid(trimmed)
                || crate::engine::git_writer::validate_ref_name(trimmed).is_ok());
        if !valid {
            scan_errors.push(RadarScanError {
                worktree: trimmed.to_string(),
                error: format!("invalid peer ref name: {trimmed:?}"),
            });
            continue;
        }
        let spec = format!("{trimmed}^{{commit}}");
        match crate::engine::git_cli::git_text(anchor_path, &["rev-parse", "--verify", &spec]) {
            Ok(out) => {
                let oid = out.trim();
                if crate::engine::git_writer::is_full_oid(oid) {
                    lanes.push(WorktreeInfo {
                        path: format!("peer-ref:{trimmed}"),
                        name: trimmed.to_string(),
                        head: oid.to_string(),
                        branch: Some(trimmed.to_string()),
                        is_bare: false,
                        is_detached: false,
                        is_main: false,
                        is_locked: false,
                        lock_reason: None,
                        is_prunable: false,
                        prunable_reason: None,
                        dirty_files: None,
                        diff_stat: None,
                        main_divergence: None,
                        active_routes: Vec::new(),
                        scan_note: None,
                        status_read: crate::engine::worktree::StatusRead::NotRead,
                    });
                } else {
                    scan_errors.push(RadarScanError {
                        worktree: trimmed.to_string(),
                        error: format!("peer ref {trimmed:?} did not resolve to a commit OID"),
                    });
                }
            }
            Err(err) => {
                scan_errors.push(RadarScanError {
                    worktree: trimmed.to_string(),
                    error: format!(
                        "failed to resolve peer ref {trimmed:?}: {}",
                        err.into_message()
                    ),
                });
            }
        }
    }
    lanes
}

/// Runs Layer 3 ODB merge conflict checks across local worktrees and optional
/// supplied peer Git refs via quarantined `git merge-tree --write-tree`.
///
/// Local worktrees are compared pairwise via `radar_odb_conflicts`. When
/// `peer_lanes` is non-empty, each local worktree is also compared against each
/// peer lane (even when only one local checkout exists, such as a CI runner),
/// without comparing peer lanes against each other.
fn radar_odb_conflicts_with_peer_refs(
    anchor_path: &Path,
    non_bare: &[&WorktreeInfo],
    peer_lanes: &[WorktreeInfo],
    active_paths: &HashSet<String>,
    max_pairs: usize,
    odb_budget: Duration,
) -> (Vec<OdbPairConflict>, bool, Vec<RadarScanError>) {
    let started = Instant::now();
    let deadline = started.checked_add(odb_budget).unwrap_or(started);

    let (mut conflicts, mut truncated, mut errors) =
        radar_odb_conflicts(anchor_path, non_bare, active_paths, max_pairs, odb_budget);

    if peer_lanes.is_empty() || non_bare.is_empty() {
        return (conflicts, truncated, errors);
    }

    let remaining_budget = deadline.saturating_duration_since(Instant::now());
    if remaining_budget.is_zero() {
        errors.push(RadarScanError {
            worktree: anchor_path.to_string_lossy().into_owned(),
            error: "ODB peer-ref merge layer skipped: 25s radar budget exhausted".to_string(),
        });
        return (conflicts, true, errors);
    }

    if let Err(reason) = crate::engine::object_quarantine::refuse_partial_clone(anchor_path) {
        errors.push(RadarScanError {
            worktree: anchor_path.to_string_lossy().into_owned(),
            error: format!(
                "ODB peer-ref merge layer skipped: {}",
                reason.into_message()
            ),
        });
        return (conflicts, truncated, errors);
    }

    // Prioritize the main/anchor worktree first so CI single-checkout and primary
    // worktree pairs always consume budget before secondary worktrees.
    let mut ordered_local: Vec<&WorktreeInfo> = non_bare.to_vec();
    ordered_local.sort_by_key(|w| (!w.is_main, w.path.as_str()));

    let mut stream: Option<Result<crate::engine::object_quarantine::MergeTreeStream, String>> =
        None;
    let mut pairs_checked = 0usize;
    let pair_budget_cap = Duration::from_secs(5);

    'outer: for local in ordered_local {
        if !crate::engine::git_writer::is_full_oid(&local.head) {
            continue;
        }
        for peer in peer_lanes {
            if !crate::engine::git_writer::is_full_oid(&peer.head) || local.head == peer.head {
                continue;
            }
            if pairs_checked >= max_pairs {
                truncated = true;
                break 'outer;
            }
            let now = Instant::now();
            if now >= deadline {
                truncated = true;
                errors.push(RadarScanError {
                    worktree: anchor_path.to_string_lossy().into_owned(),
                    error: "ODB peer-ref merge layer truncated: 25s radar budget exhausted"
                        .to_string(),
                });
                break 'outer;
            }
            pairs_checked += 1;
            let stream_res = stream.get_or_insert_with(|| {
                crate::engine::object_quarantine::ObjectQuarantine::open_stream(
                    anchor_path,
                    deadline,
                )
                .map_err(|err| err.to_string())
            });
            let verdict = match stream_res {
                Ok(active_stream) => {
                    let pair_deadline = now
                        .checked_add(pair_budget_cap)
                        .unwrap_or(deadline)
                        .min(deadline);
                    active_stream.merge_candidate_until(&local.head, &peer.head, pair_deadline)
                }
                Err(reason) => MergeCandidate::Unknown {
                    reason: reason.clone(),
                },
            };
            match verdict {
                MergeCandidate::Clean { .. } => {}
                MergeCandidate::Conflict { paths, paths_total } => {
                    conflicts.push(OdbPairConflict {
                        worktree_a: local.path.clone(),
                        branch_a: local.branch.clone(),
                        worktree_b: peer.path.clone(),
                        branch_b: peer.branch.clone(),
                        state: "conflict".to_string(),
                        paths,
                        paths_total,
                        reason: None,
                    });
                }
                MergeCandidate::Unknown { reason } => {
                    conflicts.push(OdbPairConflict {
                        worktree_a: local.path.clone(),
                        branch_a: local.branch.clone(),
                        worktree_b: peer.path.clone(),
                        branch_b: peer.branch.clone(),
                        state: "unknown".to_string(),
                        paths: Vec::new(),
                        paths_total: 0,
                        reason: Some(reason),
                    });
                }
            }
        }
    }

    (conflicts, truncated, errors)
}

struct RadarScanInternal {
    report: ParallelAgentRadarReport,
    anchor_path: PathBuf,
    worktrees: Vec<WorktreeInfo>,
    layer1_holders: Vec<AgentLaneClaim>,
    overlays: Vec<(String, Option<String>, RoaringBitmap)>,
    /// [`OverlayScan::signature_changed`], with the peer refs' own.
    signature_changed: HashMap<String, RoaringBitmap>,
    csr_opt: Option<(devmap_store::CsrGraphReader, u64)>,
    /// `report.truncated`, had the list of semantic conflicts not been cut.
    truncated_elsewhere: bool,
    deadline: Instant,
}

fn scan_parallel_agent_radar_internal(
    repo_path: &str,
    peer_refs: &[String],
) -> Result<RadarScanInternal, CommandError> {
    let radar_started = Instant::now();
    let radar_deadline = radar_started + RADAR_TOTAL_BUDGET;
    let overlay_deadline = radar_started + RADAR_OVERLAY_BUDGET;

    let repo = validate_repo_git_safe(repo_path)?;
    // Comparing with other refs reads what a fetch brought in from elsewhere:
    // only for a repository a person has approved.
    if !peer_refs.is_empty() {
        crate::repository_trust::require(&repo)?;
    }
    let lanes = list_live_lanes(repo_path)?;
    // An entry whose folder is gone holds no files to collide with, so it is not
    // a worktree that could not be scanned. A locked one may be on a volume that
    // is not mounted: the listing calls that a failed read, and it stays.
    let worktrees: Vec<WorktreeInfo> = list_worktrees_lite(repo_path)?
        .into_iter()
        .filter(|w| !matches!(w.status_read, StatusRead::Missing))
        .collect();
    let non_bare: Vec<_> = worktrees.iter().filter(|w| !w.is_bare).collect();

    let anchor_path = non_bare
        .iter()
        .find(|w| w.is_main)
        .map(|w| PathBuf::from(&w.path))
        .unwrap_or_else(|| repo.clone());

    let mut scan_errors = Vec::new();
    let layer1_holders = merge_file_claims_into_radar_holders(
        &repo,
        &lanes,
        &non_bare,
        &mut scan_errors,
        &anchor_path,
    );
    let mut claim_conflicts = compute_claim_conflicts(&layer1_holders);
    let mut truncated = false;
    if claim_conflicts.len() > MAX_RADAR_CONFLICTS_PER_LAYER {
        claim_conflicts.truncate(MAX_RADAR_CONFLICTS_PER_LAYER);
        truncated = true;
    }

    let csr_opt = open_worktree_or_anchor_csr(&anchor_path);
    let csr_graph_available = csr_opt.is_some();
    let csr_generation = csr_opt.as_ref().map(|(_, g)| *g);
    let peer_lanes = resolve_peer_ref_lanes(&anchor_path, peer_refs, &mut scan_errors);

    let anchor_index = AnchorIndex::open(&anchor_path);
    let OverlayScan {
        scanned: mut worktrees_scanned,
        unscanned: mut worktrees_unscanned,
        truncated: overlays_truncated,
        errors: overlay_errors,
        mut overlays,
        mut signature_changed,
    } = scan_worktree_overlays_within(&non_bare, Some(overlay_deadline), |wt| {
        compute_worktree_dirty_nodes_with(&wt.path, anchor_index.as_ref().ok())
    });
    scan_errors.extend(overlay_errors);
    truncated |= overlays_truncated;

    // Each peer ref is scanned from the object store: nothing is checked out.
    if csr_opt.is_some() {
        for (index, peer) in peer_lanes.iter().enumerate() {
            if Instant::now() >= overlay_deadline {
                worktrees_unscanned += peer_lanes.len() - index;
                truncated = true;
                scan_errors.push(RadarScanError {
                    worktree: peer.path.clone(),
                    error: "peer-ref overlay scan budget (10s) exhausted".to_string(),
                });
                break;
            }
            let scanned = match &anchor_index {
                Ok(index) => compute_ref_dirty_nodes(&anchor_path, &peer.head, index),
                Err(err) => Err(err.clone()),
            };
            match scanned {
                Ok(found) => {
                    worktrees_scanned += 1;
                    truncated |= found.truncated;
                    if !found.dirty_nodes.is_empty() {
                        signature_changed.insert(peer.path.clone(), found.signature_changed_nodes);
                        overlays.push((peer.path.clone(), peer.branch.clone(), found.dirty_nodes));
                    }
                }
                Err(err) => {
                    worktrees_unscanned += 1;
                    scan_errors.push(RadarScanError {
                        worktree: peer.path.clone(),
                        error: err.message().to_string(),
                    });
                }
            }
        }
    }

    let mut semantic_conflicts = match csr_opt.as_ref() {
        Some((csr, _)) => compute_semantic_conflicts(&overlays, &signature_changed, csr)
            .into_iter()
            // Match `radar_odb_conflicts_with_peer_refs`: compare local vs local
            // and local vs peer, never peer vs peer.
            .filter(|c| {
                !(c.worktree_a.starts_with("peer-ref:") && c.worktree_b.starts_with("peer-ref:"))
            })
            .collect(),
        None => Vec::new(),
    };
    crate::engine::research_runtime::on_worktree_radar_semantic_scan(
        &anchor_path,
        &overlays,
        csr_opt.as_ref().map(|(csr, _)| csr),
    );
    let semantic_cut = semantic_conflicts.len() > MAX_RADAR_CONFLICTS_PER_LAYER;
    semantic_conflicts.truncate(MAX_RADAR_CONFLICTS_PER_LAYER);

    let mut active_paths: HashSet<String> = overlays.iter().map(|(wt, _, _)| wt.clone()).collect();
    for lane in &lanes {
        if let Some(ref wt) = lane.worktree_path {
            active_paths.insert(wt.clone());
        }
    }
    let odb_budget = RADAR_ODB_BUDGET.min(radar_deadline.saturating_duration_since(Instant::now()));
    let (odb_merge_conflicts, odb_truncated, odb_errors) = radar_odb_conflicts_with_peer_refs(
        &anchor_path,
        &non_bare,
        &peer_lanes,
        &active_paths,
        crate::tool_config::fleet_limits().max_odb_radar_pairs,
        odb_budget,
    );
    truncated |= odb_truncated;
    scan_errors.extend(odb_errors);

    let report = ParallelAgentRadarReport {
        worktrees_scanned,
        worktrees_unscanned,
        lanes_registered: lanes.len(),
        csr_graph_available,
        csr_generation,
        claim_conflicts,
        semantic_conflicts,
        odb_merge_conflicts,
        truncated: truncated || semantic_cut,
        scan_errors,
        semantic_unchecked: crate::codeintel::semantic_layer_unchecked(
            &anchor_path,
            csr_graph_available,
        ),
        gate_verdict: None,
    };

    Ok(RadarScanInternal {
        report,
        truncated_elsewhere: truncated,
        anchor_path,
        worktrees,
        layer1_holders,
        overlays,
        signature_changed,
        csr_opt,
        deadline: radar_deadline,
    })
}

/// Study 008 consolidated opt-in deterministic watchdog telemetry, legacy-safe
/// `watchdog.json` persistence, read-only bus status, and deduplicated advisory
/// emission.
///
/// Compiled only behind `--features research-watchdog` and refused at runtime
/// unless `WAYLODE_RESEARCH_WATCHDOG=1` is set. All state lives under
/// `<git-common-dir>/gitpulse/lanes/watchdog.json` using canonical schema v2
/// (`BTreeMap<String, LaneWatchdogTelemetry>` + `emitted_fingerprints`), written
/// atomically with `0600` permissions under `.bus.lock` with zero working-tree
/// or Git-ref mutations.
#[cfg(feature = "research-watchdog")]
pub mod watchdog {
    use super::*;
    use crate::engine::research_watchdog::{
        append_bounded_sample, evaluate_lanes_sweep, normalize_rel_path, require_runtime_flag,
        FileHashSample, LaneWatchdogInput, LaneWatchdogTelemetry, WatchdogConfig, WatchdogError,
        WatchdogFinding, WatchdogSweepReport, DEFAULT_HASH_WINDOW_SIZE,
        MAX_TRACKED_FILES_PER_SUBJECT,
    };
    use std::collections::BTreeMap;

    pub const WATCHDOG_FILE: &str = "watchdog.json";
    pub const WATCHDOG_LANES_DIR: &str = "watchdog";
    pub const WATCHDOG_SCHEMA_VERSION: u32 = 2;
    const MAX_WATCHDOG_FILE_BYTES: u64 = 4 * 1024 * 1024;
    const MAX_PER_LANE_WATCHDOG_BYTES: u64 = 512 * 1024;
    const MAX_WATCHDOG_LANES: usize = 256;
    const MAX_EMITTED_FINGERPRINTS: usize = 512;

    /// Per-lane atomic telemetry record stored at
    /// `<git-common-dir>/gitpulse/lanes/watchdog/<sanitized_agent_id>.json`.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct PerLaneWatchdogRecord {
        pub schema_version: u32,
        pub agent_id: String,
        pub telemetry: LaneWatchdogTelemetry,
    }

    /// Produces a deterministic, path-traversal-proof filename stem for `agent_id`
    /// under `<git-common-dir>/gitpulse/lanes/watchdog/<stem>.json`.
    ///
    /// Pure `[A-Za-z0-9_-]` IDs are preserved verbatim; any ID containing other
    /// characters (such as `:` or `/`) has unsafe bytes replaced with `_` and a
    /// deterministic 8-hex SHA-256 suffix appended to prevent filename collisions.
    pub fn sanitize_lane_filename(agent_id: &str) -> String {
        use sha2::{Digest, Sha256};
        let trimmed = agent_id.trim();
        let is_simple = !trimmed.is_empty()
            && trimmed.len() <= 96
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if is_simple {
            return trimmed.to_string();
        }
        let mut prefix = String::with_capacity(trimmed.len().min(64));
        for b in trimmed.bytes() {
            if prefix.len() >= 64 {
                break;
            }
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                prefix.push(b as char);
            } else {
                prefix.push('_');
            }
        }
        let cleaned = prefix.trim_matches('_');
        let stem = if cleaned.is_empty() { "lane" } else { cleaned };
        let digest = Sha256::digest(trimmed.as_bytes());
        let mut hex = String::with_capacity(8);
        for byte in &digest[..4] {
            use std::fmt::Write as _;
            let _ = write!(&mut hex, "{byte:02x}");
        }
        format!("{stem}-{hex}")
    }

    fn lane_telemetry_path(lanes_dir: &Path, agent_id: &str) -> PathBuf {
        lanes_dir
            .join(WATCHDOG_LANES_DIR)
            .join(format!("{}.json", sanitize_lane_filename(agent_id)))
    }

    fn clamp_telemetry_bounds(tel: &mut LaneWatchdogTelemetry) {
        while tel.touched_files.len() > MAX_TRACKED_FILES_PER_SUBJECT {
            if let Some(last) = tel.touched_files.iter().next_back().cloned() {
                tel.touched_files.remove(&last);
            } else {
                break;
            }
        }
        while tel.file_hash_history.len() > MAX_TRACKED_FILES_PER_SUBJECT {
            if let Some(last) = tel.file_hash_history.keys().next_back().cloned() {
                tel.file_hash_history.remove(&last);
            } else {
                break;
            }
        }
        for samples in tel.file_hash_history.values_mut() {
            while samples.len() > DEFAULT_HASH_WINDOW_SIZE {
                samples.pop_front();
            }
        }
    }

    fn read_per_lane_record_bounded(path: &Path) -> Option<PerLaneWatchdogRecord> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() > MAX_PER_LANE_WATCHDOG_BYTES {
            return None;
        }
        let bytes = fs::read(path).ok()?;
        let mut rec = serde_json::from_slice::<PerLaneWatchdogRecord>(&bytes).ok()?;
        if rec.agent_id.trim().is_empty() {
            return None;
        }
        clamp_telemetry_bounds(&mut rec.telemetry);
        Some(rec)
    }

    fn ensure_watchdog_dir_0700(dir: &Path) -> Result<(), WatchdogError> {
        fs::create_dir_all(dir)
            .map_err(|e| WatchdogError::Storage(format!("create watchdog dir: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    fn update_lane_telemetry(
        repo_path: &str,
        agent_id: &str,
        now_ms: u64,
        mutate: impl FnOnce(&mut LaneWatchdogTelemetry),
    ) -> Result<(), WatchdogError> {
        require_runtime_flag()?;
        let clean_agent = sanitize_token("agent_id", agent_id, 128)
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;
        let (repo, lanes_dir) =
            lanes_dir_for_repo(repo_path).map_err(|e| WatchdogError::Storage(e.into_message()))?;
        crate::repository_trust::require(&repo)
            .map_err(|e| WatchdogError::OperationFailed(e.into_message()))?;
        let wd_dir = lanes_dir.join(WATCHDOG_LANES_DIR);
        ensure_watchdog_dir_0700(&wd_dir)?;

        let path = lane_telemetry_path(&lanes_dir, &clean_agent);
        let mut telemetry = read_per_lane_record_bounded(&path)
            .filter(|rec| rec.agent_id == clean_agent)
            .map(|rec| rec.telemetry)
            .unwrap_or_else(|| LaneWatchdogTelemetry::new(now_ms));
        mutate(&mut telemetry);
        clamp_telemetry_bounds(&mut telemetry);

        let record = PerLaneWatchdogRecord {
            schema_version: WATCHDOG_SCHEMA_VERSION,
            agent_id: clean_agent,
            telemetry,
        };
        let bytes = serde_json::to_vec(&record)
            .map_err(|e| WatchdogError::Storage(format!("serialize lane watchdog state: {e}")))?;
        write_ephemeral_atomic(&path, &bytes)
            .map_err(|e| WatchdogError::Storage(format!("write {}: {e}", path.display())))
    }

    fn merge_lane_telemetry(
        base: LaneWatchdogTelemetry,
        overlay: LaneWatchdogTelemetry,
    ) -> LaneWatchdogTelemetry {
        let overlay_fresher = overlay.last_heartbeat_ms >= base.last_heartbeat_ms;
        let mut merged = if overlay_fresher {
            LaneWatchdogTelemetry {
                branch: overlay.branch.or(base.branch),
                last_heartbeat_ms: overlay.last_heartbeat_ms.max(base.last_heartbeat_ms),
                consecutive_retries: overlay.consecutive_retries,
                file_hash_history: BTreeMap::new(),
                touched_files: base.touched_files,
                lease_scopes: if !overlay.lease_scopes.is_empty() {
                    overlay.lease_scopes
                } else {
                    base.lease_scopes
                },
            }
        } else {
            LaneWatchdogTelemetry {
                branch: base.branch.or(overlay.branch),
                last_heartbeat_ms: base.last_heartbeat_ms.max(overlay.last_heartbeat_ms),
                consecutive_retries: base.consecutive_retries,
                file_hash_history: BTreeMap::new(),
                touched_files: base.touched_files,
                lease_scopes: if !base.lease_scopes.is_empty() {
                    base.lease_scopes
                } else {
                    overlay.lease_scopes
                },
            }
        };

        for f in overlay.touched_files {
            if merged.touched_files.len() < MAX_TRACKED_FILES_PER_SUBJECT
                || merged.touched_files.contains(&f)
            {
                merged.touched_files.insert(f);
            }
        }

        let mut all_paths: BTreeSet<String> = base.file_hash_history.keys().cloned().collect();
        all_paths.extend(overlay.file_hash_history.keys().cloned());
        for path in all_paths {
            if merged.file_hash_history.len() >= MAX_TRACKED_FILES_PER_SUBJECT {
                break;
            }
            let mut combined: Vec<FileHashSample> = Vec::new();
            if let Some(samples) = base.file_hash_history.get(&path) {
                combined.extend(samples.iter().cloned());
            }
            if let Some(samples) = overlay.file_hash_history.get(&path) {
                combined.extend(samples.iter().cloned());
            }
            combined.sort_by_key(|s| s.observed_at_ms);
            let hist = merged.file_hash_history.entry(path).or_default();
            for sample in combined {
                append_bounded_sample(hist, sample, DEFAULT_HASH_WINDOW_SIZE);
            }
        }

        clamp_telemetry_bounds(&mut merged);
        merged
    }

    fn read_per_lane_telemetry_dir(lanes_dir: &Path) -> BTreeMap<String, LaneWatchdogTelemetry> {
        let mut out = BTreeMap::new();
        let wd_dir = lanes_dir.join(WATCHDOG_LANES_DIR);
        let Ok(entries) = fs::read_dir(&wd_dir) else {
            return out;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        paths.sort();
        for path in paths.into_iter().take(MAX_WATCHDOG_LANES) {
            if let Some(rec) = read_per_lane_record_bounded(&path) {
                let agent_id = rec.agent_id;
                let tel = rec.telemetry;
                match out.remove(&agent_id) {
                    Some(existing) => {
                        out.insert(agent_id, merge_lane_telemetry(existing, tel));
                    }
                    None => {
                        out.insert(agent_id, tel);
                    }
                }
            }
        }
        out
    }

    /// Removes per-lane telemetry files for released or expired `agent_ids` without
    /// mutating working trees or Git refs.
    pub(crate) fn prune_lane_telemetry(lanes_dir: &Path, agent_ids: &[String]) {
        if agent_ids.is_empty() || !crate::engine::research_watchdog::is_runtime_flag_enabled() {
            return;
        }
        let wd_dir = lanes_dir.join(WATCHDOG_LANES_DIR);
        if !wd_dir.is_dir() {
            return;
        }
        for agent_id in agent_ids {
            if agent_id.trim().is_empty() {
                continue;
            }
            let path = lane_telemetry_path(lanes_dir, agent_id);
            let _ = fs::remove_file(path);
        }
    }

    /// Strictly read-only snapshot of merged legacy `watchdog.json` and per-lane
    /// `lanes/watchdog/<sanitized_agent_id>.json` telemetry.
    pub fn read_merged_telemetry(
        repo_path: &str,
    ) -> Result<BTreeMap<String, LaneWatchdogTelemetry>, WatchdogError> {
        require_runtime_flag()?;
        let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;
        let mut merged = with_bus_lock(&lanes_dir, false, || {
            read_store_bounded(&lanes_dir.join(WATCHDOG_FILE))
        })
        .map_err(|e| WatchdogError::Storage(e.into_message()))?
        .lanes;
        for (agent_id, per_lane) in read_per_lane_telemetry_dir(&lanes_dir) {
            match merged.remove(&agent_id) {
                Some(existing) => {
                    merged.insert(agent_id, merge_lane_telemetry(existing, per_lane));
                }
                None => {
                    merged.insert(agent_id, per_lane);
                }
            }
        }
        Ok(merged)
    }

    /// Canonical schema-versioned `watchdog.json` store (schema v2).
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct WatchdogStore {
        pub schema_version: u32,
        #[serde(default)]
        pub lanes: BTreeMap<String, LaneWatchdogTelemetry>,
        #[serde(default)]
        pub emitted_fingerprints: BTreeMap<String, u64>,
    }

    impl Default for WatchdogStore {
        fn default() -> Self {
            Self {
                schema_version: WATCHDOG_SCHEMA_VERSION,
                lanes: BTreeMap::new(),
                emitted_fingerprints: BTreeMap::new(),
            }
        }
    }

    impl WatchdogStore {
        fn clamp_bounds(&mut self) {
            self.schema_version = WATCHDOG_SCHEMA_VERSION;
            while self.lanes.len() > MAX_WATCHDOG_LANES {
                if let Some(oldest_key) = self
                    .lanes
                    .iter()
                    .min_by_key(|(_, tel)| tel.last_heartbeat_ms)
                    .map(|(k, _)| k.clone())
                {
                    self.lanes.remove(&oldest_key);
                } else {
                    break;
                }
            }
            while self.emitted_fingerprints.len() > MAX_EMITTED_FINGERPRINTS {
                if let Some(oldest_key) = self
                    .emitted_fingerprints
                    .iter()
                    .min_by_key(|(_, ts)| *ts)
                    .map(|(k, _)| k.clone())
                {
                    self.emitted_fingerprints.remove(&oldest_key);
                } else {
                    break;
                }
            }
        }
    }

    /// Parses canonical v2 `watchdog.json` bytes or migrates legacy PR #2099
    /// (array `lanes`) and PR #2093 (map `lanes` with raw string hash histories)
    /// formats without failing deserialization.
    pub fn load_store_from_bytes(bytes: &[u8]) -> WatchdogStore {
        if bytes.iter().all(|b| b.is_ascii_whitespace()) {
            return WatchdogStore::default();
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) else {
            return WatchdogStore::default();
        };
        let Some(obj) = value.as_object() else {
            return WatchdogStore::default();
        };

        // Fast path: canonical schema v2.
        if obj.get("schema_version").and_then(|v| v.as_u64())
            == Some(u64::from(WATCHDOG_SCHEMA_VERSION))
        {
            if let Ok(mut store) = serde_json::from_value::<WatchdogStore>(value.clone()) {
                store.clamp_bounds();
                return store;
            }
        }

        let mut store = WatchdogStore::default();

        // Preserve any legacy `emitted_fingerprints` map (PR #2093).
        if let Some(fps) = obj.get("emitted_fingerprints").and_then(|v| v.as_object()) {
            for (k, v) in fps {
                if let Some(ts) = v.as_u64() {
                    store.emitted_fingerprints.insert(k.clone(), ts);
                }
            }
        }

        match obj.get("lanes") {
            // Legacy PR #2099 array format: `lanes: [{ agent_id, branch, last_heartbeat_ms, ... }]`.
            Some(serde_json::Value::Array(items)) => {
                for item in items {
                    let Some(rec) = item.as_object() else {
                        continue;
                    };
                    let Some(agent_id) = rec
                        .get("agent_id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    let mut tel = LaneWatchdogTelemetry::new(
                        rec.get("last_heartbeat_ms")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0),
                    );
                    tel.branch = rec
                        .get("branch")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    tel.consecutive_retries = rec
                        .get("consecutive_retries")
                        .and_then(|v| v.as_u64())
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(0);
                    if let Some(touched) = rec.get("touched_files").and_then(|v| v.as_array()) {
                        for f in touched.iter().filter_map(|v| v.as_str()) {
                            let norm =
                                normalize_rel_path(f).unwrap_or_else(|_| f.trim().to_string());
                            if !norm.is_empty()
                                && tel.touched_files.len() < MAX_TRACKED_FILES_PER_SUBJECT
                            {
                                tel.touched_files.insert(norm);
                            }
                        }
                    }
                    if let Some(leases) = rec.get("lease_scopes").and_then(|v| v.as_array()) {
                        tel.lease_scopes = leases
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect();
                    }
                    if let Some(samples) = rec.get("file_hash_history").and_then(|v| v.as_array()) {
                        for sample_val in samples {
                            if let Ok(sample) =
                                serde_json::from_value::<FileHashSample>(sample_val.clone())
                            {
                                let key = normalize_rel_path(&sample.path)
                                    .unwrap_or_else(|_| sample.path.trim().to_string());
                                if key.is_empty() || sample.sha256.trim().is_empty() {
                                    continue;
                                }
                                if tel.file_hash_history.len() < MAX_TRACKED_FILES_PER_SUBJECT
                                    || tel.file_hash_history.contains_key(&key)
                                {
                                    let entry =
                                        tel.file_hash_history.entry(key.clone()).or_default();
                                    append_bounded_sample(
                                        entry,
                                        FileHashSample {
                                            path: key,
                                            sha256: sample.sha256,
                                            observed_at_ms: sample.observed_at_ms,
                                        },
                                        DEFAULT_HASH_WINDOW_SIZE,
                                    );
                                }
                            }
                        }
                    }
                    store.lanes.insert(agent_id.to_string(), tel);
                }
            }
            // Legacy PR #2093 map format: `lanes: { "<agent_id>": { last_heartbeat_ms, file_hash_history: { path: [hash, ...] }, ... } }`.
            Some(serde_json::Value::Object(map)) => {
                for (agent_id, item) in map {
                    let Some(rec) = item.as_object() else {
                        continue;
                    };
                    let hb = rec
                        .get("last_heartbeat_ms")
                        .and_then(|v| v.as_u64())
                        .unwrap_or(0);
                    let mut tel = LaneWatchdogTelemetry::new(hb);
                    tel.branch = rec
                        .get("branch")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    tel.consecutive_retries = rec
                        .get("consecutive_retries")
                        .and_then(|v| v.as_u64())
                        .and_then(|v| u32::try_from(v).ok())
                        .unwrap_or(0);
                    if let Some(touched) = rec.get("touched_files").and_then(|v| v.as_array()) {
                        for f in touched.iter().filter_map(|v| v.as_str()) {
                            let norm =
                                normalize_rel_path(f).unwrap_or_else(|_| f.trim().to_string());
                            if !norm.is_empty()
                                && tel.touched_files.len() < MAX_TRACKED_FILES_PER_SUBJECT
                            {
                                tel.touched_files.insert(norm);
                            }
                        }
                    }
                    if let Some(leases) = rec.get("lease_scopes").and_then(|v| v.as_array()) {
                        tel.lease_scopes = leases
                            .iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect();
                    }
                    if let Some(hist_map) = rec.get("file_hash_history").and_then(|v| v.as_object())
                    {
                        for (raw_path, hashes_val) in hist_map {
                            let Some(arr) = hashes_val.as_array() else {
                                continue;
                            };
                            let key = normalize_rel_path(raw_path)
                                .unwrap_or_else(|_| raw_path.trim().to_string());
                            if key.is_empty() {
                                continue;
                            }
                            if tel.file_hash_history.len() >= MAX_TRACKED_FILES_PER_SUBJECT
                                && !tel.file_hash_history.contains_key(&key)
                            {
                                continue;
                            }
                            let entry = tel.file_hash_history.entry(key.clone()).or_default();
                            for h in arr {
                                if let Some(hash_str) = h.as_str() {
                                    if !hash_str.trim().is_empty() {
                                        append_bounded_sample(
                                            entry,
                                            FileHashSample {
                                                path: key.clone(),
                                                sha256: hash_str.trim().to_string(),
                                                observed_at_ms: hb,
                                            },
                                            DEFAULT_HASH_WINDOW_SIZE,
                                        );
                                    }
                                } else if let Ok(sample) =
                                    serde_json::from_value::<FileHashSample>(h.clone())
                                {
                                    if !sample.sha256.trim().is_empty() {
                                        append_bounded_sample(
                                            entry,
                                            FileHashSample {
                                                path: key.clone(),
                                                sha256: sample.sha256,
                                                observed_at_ms: sample.observed_at_ms,
                                            },
                                            DEFAULT_HASH_WINDOW_SIZE,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    store.lanes.insert(agent_id.clone(), tel);
                }
            }
            _ => {}
        }

        store.clamp_bounds();
        store
    }

    fn read_store_bounded(path: &Path) -> Result<WatchdogStore, CommandError> {
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(WatchdogStore::default());
            }
            Err(err) => {
                return Err(CommandError::from(format!(
                    "stat {}: {err}",
                    path.display()
                )));
            }
        };
        if meta.len() > MAX_WATCHDOG_FILE_BYTES {
            return Err(CommandError::from(format!(
                "{} exceeds {} byte limit",
                path.display(),
                MAX_WATCHDOG_FILE_BYTES
            )));
        }
        let bytes = fs::read(path)
            .map_err(|e| CommandError::from(format!("read {}: {e}", path.display())))?;
        Ok(load_store_from_bytes(&bytes))
    }

    fn write_store_atomic(path: &Path, store: &mut WatchdogStore) -> Result<(), CommandError> {
        store.clamp_bounds();
        let bytes = serde_json::to_vec_pretty(store)
            .map_err(|e| CommandError::from(format!("serialize watchdog state: {e}")))?;
        write_durable_atomic_0600(path, &bytes)
            .map_err(|e| CommandError::from(format!("write {}: {e}", path.display())))
    }

    /// Incremental telemetry observation recorded for a lane in `watchdog.json`.
    #[derive(Debug, Clone, Default)]
    pub struct WatchdogObservation {
        pub agent_id: String,
        pub branch: Option<String>,
        pub heartbeat_ms: Option<u64>,
        pub consecutive_retries: Option<u32>,
        pub file_hash_samples: Vec<FileHashSample>,
        pub touched_files: Vec<String>,
        pub lease_scopes: Option<Vec<String>>,
    }

    /// Records bounded watchdog telemetry for a lane under
    /// `<git-common-dir>/gitpulse/lanes/watchdog.json` (canonical schema v2).
    pub fn record_observation(
        repo_path: &str,
        obs: WatchdogObservation,
    ) -> Result<LaneWatchdogTelemetry, WatchdogError> {
        require_runtime_flag()?;
        let agent = sanitize_token("agent_id", &obs.agent_id, 128)
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;
        let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;
        fs::create_dir_all(&lanes_dir)
            .map_err(|e| WatchdogError::Storage(format!("create lanes dir: {e}")))?;

        with_bus_lock(&lanes_dir, true, || {
            let path = lanes_dir.join(WATCHDOG_FILE);
            let mut store = read_store_bounded(&path)?;
            let now = obs.heartbeat_ms.unwrap_or_else(now_epoch_ms);

            let entry = store
                .lanes
                .entry(agent)
                .or_insert_with(|| LaneWatchdogTelemetry::new(now));
            if let Some(branch) = obs.branch {
                entry.branch = Some(branch);
            }
            if let Some(hb) = obs.heartbeat_ms {
                entry.last_heartbeat_ms = hb;
            }
            if let Some(retries) = obs.consecutive_retries {
                entry.consecutive_retries = retries;
            }
            for sample in obs.file_hash_samples {
                let key = normalize_rel_path(&sample.path)
                    .unwrap_or_else(|_| sample.path.trim().to_string());
                if key.is_empty() || sample.sha256.trim().is_empty() {
                    continue;
                }
                if entry.touched_files.len() < MAX_TRACKED_FILES_PER_SUBJECT
                    || entry.touched_files.contains(&key)
                {
                    entry.touched_files.insert(key.clone());
                }
                if entry.file_hash_history.len() < MAX_TRACKED_FILES_PER_SUBJECT
                    || entry.file_hash_history.contains_key(&key)
                {
                    let hist = entry.file_hash_history.entry(key.clone()).or_default();
                    append_bounded_sample(
                        hist,
                        FileHashSample {
                            path: key,
                            sha256: sample.sha256,
                            observed_at_ms: sample.observed_at_ms,
                        },
                        DEFAULT_HASH_WINDOW_SIZE,
                    );
                }
            }
            for f in obs.touched_files {
                let key = normalize_rel_path(&f).unwrap_or_else(|_| f.trim().to_string());
                if !key.is_empty()
                    && (entry.touched_files.len() < MAX_TRACKED_FILES_PER_SUBJECT
                        || entry.touched_files.contains(&key))
                {
                    entry.touched_files.insert(key);
                }
            }
            if let Some(leases) = obs.lease_scopes {
                entry.lease_scopes = leases;
            }
            let cloned = entry.clone();
            write_store_atomic(&path, &mut store)?;
            Ok(cloned)
        })
        .map_err(|e| WatchdogError::Storage(e.into_message()))
    }

    /// Records a heartbeat for `agent_id` in its lock-free per-lane atomic file
    /// under `<git-common-dir>/gitpulse/lanes/watchdog/<sanitized_agent_id>.json`.
    pub fn record_heartbeat(
        repo_path: &str,
        agent_id: &str,
        now_ms: u64,
    ) -> Result<(), WatchdogError> {
        update_lane_telemetry(repo_path, agent_id, now_ms, |tel| {
            tel.record_heartbeat(now_ms);
        })
    }

    /// Records a retry outcome (`failed = true` increments consecutive retries; `false` resets)
    /// in the lane's lock-free per-lane atomic file.
    pub fn record_retry(
        repo_path: &str,
        agent_id: &str,
        failed: bool,
        now_ms: u64,
    ) -> Result<(), WatchdogError> {
        record_retry_for_lane(repo_path, agent_id, None, failed, now_ms)
    }

    /// Records a retry outcome and optional branch metadata in the lane's lock-free
    /// per-lane atomic file.
    pub fn record_retry_for_lane(
        repo_path: &str,
        agent_id: &str,
        branch: Option<&str>,
        failed: bool,
        now_ms: u64,
    ) -> Result<(), WatchdogError> {
        update_lane_telemetry(repo_path, agent_id, now_ms, |tel| {
            if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
                tel.branch = Some(b.to_string());
            }
            tel.record_retry(failed, now_ms);
        })
    }

    /// Records a file edit and its content hash in the lane's lock-free per-lane
    /// atomic file for oscillation and scope-drift detection.
    pub fn record_file_edit(
        repo_path: &str,
        agent_id: &str,
        file_path: &str,
        content_hash: &str,
        now_ms: u64,
        window: usize,
    ) -> Result<(), WatchdogError> {
        update_lane_telemetry(repo_path, agent_id, now_ms, |tel| {
            tel.record_file_edit(file_path, content_hash, now_ms, window);
        })
    }

    /// Records a successful file edit (path + optional SHA-256 content hash), resets
    /// `consecutive_retries` to `0`, and updates optional branch metadata in a single
    /// lock-free per-lane atomic write.
    pub fn record_file_edit_and_reset_retry(
        repo_path: &str,
        agent_id: &str,
        branch: Option<&str>,
        file_path: &str,
        content_hash: &str,
        now_ms: u64,
        window: usize,
    ) -> Result<(), WatchdogError> {
        update_lane_telemetry(repo_path, agent_id, now_ms, |tel| {
            if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
                tel.branch = Some(b.to_string());
            }
            tel.record_retry(false, now_ms);
            tel.record_file_edit(file_path, content_hash, now_ms, window);
        })
    }

    /// Strictly read-only bus status sweep over `claims.json`, `peers.json`,
    /// legacy `watchdog.json`, and per-lane `watchdog/<agent_id>.json` files
    /// under `<git-common-dir>/gitpulse/lanes/`.
    ///
    /// Performs zero writes to `watchdog.json`, zero per-lane writes, zero
    /// working-tree mutations, and zero Git-ref mutations.
    pub fn read_status(
        repo_path: &str,
        now_ms: u64,
        config: &WatchdogConfig,
    ) -> Result<WatchdogSweepReport, WatchdogError> {
        require_runtime_flag()?;
        config.validate()?;
        let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;

        let (claims, peers, mut store) = with_bus_lock(&lanes_dir, false, || {
            let claims: ClaimsState =
                read_json_bounded(&lanes_dir.join(CLAIMS_FILE), 4 * 1024 * 1024)?;
            let peers: PeersState =
                read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
            let watchdog = read_store_bounded(&lanes_dir.join(WATCHDOG_FILE))?;
            Ok((claims.lanes, peers.peers, watchdog))
        })
        .map_err(|e| WatchdogError::Storage(e.into_message()))?;

        for (agent_id, per_lane) in read_per_lane_telemetry_dir(&lanes_dir) {
            match store.lanes.remove(&agent_id) {
                Some(existing) => {
                    store
                        .lanes
                        .insert(agent_id, merge_lane_telemetry(existing, per_lane));
                }
                None => {
                    store.lanes.insert(agent_id, per_lane);
                }
            }
        }

        let mut peer_heartbeat_by_id: HashMap<&str, u64> = HashMap::new();
        for p in &peers {
            peer_heartbeat_by_id.insert(p.peer_id.as_str(), p.updated_at_ms);
        }

        let mut seen_ids: BTreeSet<String> = BTreeSet::new();
        let mut inputs: Vec<LaneWatchdogInput> =
            Vec::with_capacity(claims.len() + store.lanes.len());

        for lane in &claims {
            seen_ids.insert(lane.agent_id.clone());
            let peer_hb = peer_heartbeat_by_id
                .get(lane.agent_id.as_str())
                .copied()
                .unwrap_or(0);
            let telemetry = store
                .lanes
                .get(&lane.agent_id)
                .cloned()
                .unwrap_or_else(|| LaneWatchdogTelemetry::new(lane.updated_at_ms.max(peer_hb)));
            let mut sparse_cone =
                Vec::with_capacity(lane.sparse_cone.len() + lane.claimed_files.len());
            if !lane.sparse_cone.is_empty() {
                sparse_cone.extend(lane.sparse_cone.iter().cloned());
            } else {
                sparse_cone.extend(lane.claimed_files.iter().cloned());
            }
            let lease_scopes = telemetry.lease_scopes.clone();
            inputs.push(LaneWatchdogInput {
                subject_id: lane.agent_id.clone(),
                branch: Some(lane.branch.clone()),
                telemetry,
                sparse_cone,
                lease_scopes,
            });
        }

        for (agent_id, telemetry) in store.lanes {
            if seen_ids.contains(&agent_id) {
                continue;
            }
            let lease_scopes = telemetry.lease_scopes.clone();
            let branch = telemetry.branch.clone();
            inputs.push(LaneWatchdogInput {
                subject_id: agent_id,
                branch,
                telemetry,
                sparse_cone: Vec::new(),
                lease_scopes,
            });
        }

        evaluate_lanes_sweep(&inputs, now_ms, config)
    }

    /// Emits deduplicated watchdog advisories to `agent_bus` + `agent_mailbox` +
    /// `AgentDeliver`, persisting deduplication fingerprints atomically in
    /// canonical `watchdog.json` with `0600` permissions under `.bus.lock`.
    pub fn emit_advisories(
        repo_path: &str,
        findings: &[WatchdogFinding],
        mailbox_override: Option<&Path>,
    ) -> Result<usize, WatchdogError> {
        require_runtime_flag()?;
        if findings.is_empty() {
            return Ok(0);
        }
        let (repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;
        crate::repository_trust::require(&repo)
            .map_err(|e| WatchdogError::OperationFailed(e.into_message()))?;
        fs::create_dir_all(&lanes_dir)
            .map_err(|e| WatchdogError::Storage(format!("create lanes dir: {e}")))?;
        let lanes = list_live_lanes(repo_path).unwrap_or_default();
        let peers = list_stored_peers(repo_path).unwrap_or_default();

        let path = lanes_dir.join(WATCHDOG_FILE);
        let mut store = with_bus_lock(&lanes_dir, false, || read_store_bounded(&path))
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;

        let mut emitted = 0usize;
        for finding in findings {
            let dedup_key = format!(
                "{}:{}:{}",
                finding.subject_id,
                finding.kind.as_str(),
                finding.fingerprint
            );
            if store.emitted_fingerprints.contains_key(&dedup_key) {
                continue;
            }
            let msg_id = format!("wdog-{}", finding.fingerprint);
            let thread_key = format!("watchdog:{}", finding.subject_id);
            let body = format!(
                "[waylode-watchdog] {} ({:?}): {} [evidence: {}]",
                finding.kind.as_str(),
                finding.severity,
                finding.detail,
                finding.evidence.join(", ")
            );
            let bus_msg = post_peer_message(
                repo_path,
                MessageOrigin::Agent,
                "waylode:watchdog",
                Some(&finding.subject_id),
                Some(&thread_key),
                "watchdog_advisory",
                &body,
                finding.branch.as_deref(),
                Some(&msg_id),
                1,
                DEFAULT_MAX_HOPS,
            )
            .map_err(|e| WatchdogError::OperationFailed(e.into_message()))?;
            let session_id = lanes
                .iter()
                .find(|l| l.agent_id == finding.subject_id)
                .and_then(|l| l.session_id.clone())
                .or_else(|| {
                    peers
                        .iter()
                        .find(|p| p.peer_id == finding.subject_id)
                        .and_then(|p| p.provider_session_id.clone())
                });
            let provenance = crate::agent_mailbox::EnvelopeProvenance::PeerAgent {
                msg_id: bus_msg.msg_id.clone().unwrap_or_else(|| msg_id.clone()),
                from_peer: "waylode:watchdog".to_string(),
                provider: "waylode".to_string(),
                branch: finding.branch.clone().unwrap_or_default(),
                thread_key,
                hop: bus_msg.hop.unwrap_or(1),
                max_hops: bus_msg.max_hops.unwrap_or(DEFAULT_MAX_HOPS),
                truncated_in_bus: false,
                withdrawal: false,
                labels: Default::default(),
                repo_root: repo.to_string_lossy().into_owned(),
                to_provider: mailbox_addressee(
                    &repo.to_string_lossy(),
                    &finding.subject_id,
                    session_id.as_deref(),
                ),
            };
            let _ = crate::mcp::a2a::deliver_agent_or_mailbox_fallback(
                &repo.to_string_lossy(),
                &finding.subject_id,
                &msg_id,
                session_id.as_deref(),
                &body,
                provenance,
                mailbox_override,
            );
            store
                .emitted_fingerprints
                .insert(dedup_key, finding.detected_at_ms);
            emitted += 1;
        }

        if emitted > 0 {
            with_bus_lock(&lanes_dir, true, || {
                let mut latest = read_store_bounded(&path)?;
                for (k, v) in store.emitted_fingerprints {
                    latest.emitted_fingerprints.insert(k, v);
                }
                write_store_atomic(&path, &mut latest)
            })
            .map_err(|e| WatchdogError::Storage(e.into_message()))?;
        }

        Ok(emitted)
    }
}

/// Runs the 3-layer parallel agent collision radar across all worktrees and registered
/// lanes of `repo_path`:
/// 1. Pre-edit file & symbol claim overlaps (`claims.json` + `file-claims.jsonl`)
/// 2. Zero-copy `WorktreeOverlay` `RoaringBitmap` + 1-hop `CsrGraphReader` caller/callee collisions
/// 3. Quarantined ODB 3-way `git merge-tree` committed conflict checks
pub fn scan_parallel_agent_radar(
    repo_path: &str,
) -> Result<ParallelAgentRadarReport, CommandError> {
    scan_parallel_agent_radar_with_peer_refs(repo_path, &[])
}

/// Runs the 3-layer parallel agent collision radar across all worktrees,
/// registered lanes, and additional read-only peer Git refs (for example,
/// fetched peer pull request head refs on a single-checkout CI runner).
pub fn scan_parallel_agent_radar_with_peer_refs(
    repo_path: &str,
    peer_refs: &[String],
) -> Result<ParallelAgentRadarReport, CommandError> {
    Ok(scan_parallel_agent_radar_internal(repo_path, peer_refs)?.report)
}

fn normalize_preflight_rel_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    let stripped = trimmed.trim_start_matches("./").trim_end_matches('/');
    if stripped.is_empty() || stripped == ".." || stripped.starts_with("../") {
        return None;
    }
    Some(stripped.to_string())
}

fn canonical_path_key(path: &str) -> String {
    fs::canonicalize(path)
        .ok()
        .map(|p| crate::engine::process::plain_path_text(&p.to_string_lossy()))
        .unwrap_or_else(|| crate::engine::process::plain_path_text(path))
}

pub(crate) fn same_worktree_path(a: &str, b: &str) -> bool {
    a == b || canonical_path_key(a) == canonical_path_key(b)
}

/// Reads uncommitted paths from `wt_path`, preferring in-process `gix_status`
/// and falling back to `git status --porcelain=v1 -z` on unsupported worktrees,
/// when an untracked path lies below a directory, or when git may read other
/// config than gix does.
fn read_worktree_dirty_paths(wt_path: &Path) -> Result<DirtyPaths, String> {
    // The in-process status lists every untracked file, where git's `normal`
    // mode collapses a directory holding no tracked file into one `dir/`
    // entry. The two agree only while every untracked path is top-level, so
    // once one is nested git is asked, and the bounded list holds its answer.
    let in_process = if gix_may_ignore_other_files_than_git(wt_path) {
        Ok(crate::engine::gix_status::GixStatus::Fallback(
            "divergent_config",
        ))
    } else {
        crate::engine::gix_status::porcelain_v1_z(wt_path, None)
    };
    let stdout: Vec<u8> = match in_process {
        Ok(crate::engine::gix_status::GixStatus::Porcelain(s))
            if !s
                .split('\0')
                .any(|entry| entry.strip_prefix("?? ").is_some_and(|p| p.contains('/'))) =>
        {
            s.into_bytes()
        }
        Ok(crate::engine::gix_status::GixStatus::Porcelain(_))
        | Ok(crate::engine::gix_status::GixStatus::Fallback(_))
        | Err(_) => {
            let out = crate::engine::git_cli::git_captured(
                wt_path,
                &["status", "--porcelain=v1", "-z", "--untracked-files=normal"],
            )
            .and_then(|r| r.require_complete("preflight dirty status"))
            .map_err(|e| e.into_message())?;
            if out.status_code != 0 {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
            }
            out.stdout
        }
    };
    let mut tracked = BTreeSet::new();
    let mut untracked = BTreeSet::new();
    let mut truncated = false;
    let mut iter = stdout.split(|&b| b == 0).peekable();
    while let Some(entry) = iter.next() {
        if entry.len() < 4 {
            continue;
        }
        if tracked.len() + untracked.len() >= MAX_PREFLIGHT_DIRTY_PATHS {
            truncated = true;
            break;
        }
        let x = entry[0];
        let y = entry[1];
        let path_bytes = &entry[3..];
        let is_rename = x == b'R' || x == b'C' || y == b'R' || y == b'C';
        let path_str = String::from_utf8_lossy(path_bytes);
        if let Some(norm) = normalize_preflight_rel_path(&path_str) {
            if x == b'?' && y == b'?' {
                untracked.insert(norm);
            } else {
                tracked.insert(norm);
            }
        }
        if is_rename {
            if let Some(orig) = iter.next() {
                let orig_str = String::from_utf8_lossy(orig);
                if let Some(norm) = normalize_preflight_rel_path(&orig_str) {
                    tracked.insert(norm);
                }
            }
        }
    }
    Ok(DirtyPaths {
        tracked: tracked.into_iter().collect(),
        untracked: untracked.into_iter().collect(),
        truncated,
    })
}

/// Most uncommitted paths one worktree contributes to a launch preflight.
const MAX_PREFLIGHT_DIRTY_PATHS: usize = 256;

/// Uncommitted paths of one worktree, relative to it.
struct DirtyPaths {
    tracked: Vec<String>,
    untracked: Vec<String>,
    /// More paths exist than are listed, so a path that is not listed may still
    /// be dirty.
    truncated: bool,
}

impl DirtyPaths {
    fn is_clean(&self) -> bool {
        self.tracked.is_empty() && self.untracked.is_empty() && !self.truncated
    }
}

/// Whether gix could take `core.excludesFile` or another setting from config a
/// git child would not, and so leave out a file git lists. Git children do not
/// see this process's `GIT_CONFIG_*`, and the pooled gix repository is not
/// reopened when a file its config includes changes.
fn gix_may_ignore_other_files_than_git(wt_path: &Path) -> bool {
    if std::env::var_os("GIT_CONFIG_GLOBAL").is_some()
        || crate::engine::land_queue::process_git_env_diverges_from_git_children()
    {
        return true;
    }
    let Ok(Some(repo)) = crate::engine::gix_pool::open_repo(wt_path, "gix status") else {
        return true;
    };
    let config = repo.config_snapshot();
    ["include", "includeIf"].iter().any(|name| {
        config
            .plumbing()
            .sections_by_name(name)
            .is_some_and(|mut sections| sections.next().is_some())
    })
}

fn holder_matches_exclusion(holder: &AgentLaneClaim, req: &LaunchPreflightRequest) -> bool {
    if let Some(ref agent) = req.exclude_agent_id {
        if !agent.is_empty()
            && (holder.agent_id == *agent || holder.agent_id == format!("run:lane:{agent}"))
        {
            return true;
        }
    }
    if let Some(ref sid) = req.exclude_session_id {
        if !sid.is_empty()
            && (holder.session_id.as_deref() == Some(sid.as_str())
                || holder.agent_id == format!("session:{sid}"))
        {
            return true;
        }
    }
    if let Some(ref rid) = req.exclude_run_id {
        if !rid.is_empty() && holder.agent_id == format!("run:{rid}") {
            return true;
        }
    }
    false
}

/// What the preflight reports for a pair of worktrees git gave no answer for,
/// which is not "no conflict". A worktree whose history has nothing in common with
/// the other's, such as one for `gh-pages`, is not reported: git never merges the
/// two, so there is nothing to find out, and every launch would ask about it. The
/// branch a launch is meant for has a check of its own, which does report it.
///
/// Git says the same of two branches whose common ancestor a shallow clone left
/// out, and those can conflict. So it counts only where `whole_history` says that
/// the repository is not shallow; not being able to tell is not that.
fn unanswered_pair(
    pair: &OdbPairConflict,
    whole_history: impl FnOnce() -> bool,
) -> Option<RadarScanError> {
    let reason = pair.reason.as_deref().unwrap_or("no reason was given");
    if reason.contains(UNRELATED_HISTORIES) && whole_history() {
        return None;
    }
    Some(RadarScanError {
        worktree: pair.worktree_a.clone(),
        error: format!(
            "whether it merges with {} was not established: {reason}",
            pair.branch_b.as_deref().unwrap_or(&pair.worktree_b)
        ),
    })
}

/// The `overlays` that hold work a new worktree would not have.
///
/// An overlay is a checkout compared with the commit the graph was made for, not with
/// the one a launch starts from. So once the graph is older than HEAD, every checkout
/// of HEAD counts as work under way, with nothing in it. One is left out only where that
/// is certain: it has no uncommitted path, and the launch starts from a commit that has
/// its own. Whatever cannot be read keeps its overlay. `clean` says of the checkouts
/// already read whether they have no uncommitted path: reading one twice would spend
/// the time the comparison itself needs.
fn overlays_beyond_launch(
    req: &LaunchPreflightRequest,
    checkout_ref: &str,
    worktrees: &[&WorktreeInfo],
    overlays: Vec<(String, Option<String>, RoaringBitmap)>,
    clean: &HashMap<&str, bool>,
    deadline: Instant,
) -> Vec<(String, Option<String>, RoaringBitmap)> {
    let repo = Path::new(&req.repo_path);
    // A branch that exists is launched from its own commit, which can be an older one.
    if let Some(branch) = req.target_branch.as_deref().map(str::trim) {
        let absent = crate::engine::git_cli::git_captured(
            repo,
            &[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ],
        )
        .is_ok_and(|run| !run.cancelled && run.status_code == 1);
        if !branch.is_empty() && !absent {
            return overlays;
        }
    }
    // Callers start the new worktree from the repository they name or from the checkout,
    // which are mostly the same: what is left out must be in both.
    let head_of = |path: &str| {
        worktrees
            .iter()
            .find(|w| same_worktree_path(&w.path, path))
            .map(|w| w.head.as_str())
    };
    let (Some(ours), Some(theirs)) = (head_of(&req.repo_path), head_of(checkout_ref)) else {
        return overlays;
    };
    let holds_nothing = |path: &str| {
        let known = clean.get(path).copied();
        let path = Path::new(path);
        let clean = known
            .unwrap_or_else(|| read_worktree_dirty_paths(path).is_ok_and(|dirty| dirty.is_clean()));
        // Read after the paths: a commit made between the two moves it.
        clean
            && crate::engine::handoff::head_oid(path).is_ok_and(|head| {
                [ours, theirs].into_iter().all(|base| {
                    head == base
                        || crate::harness::review::contains(repo, base, &head).unwrap_or(false)
                })
            })
    };
    overlays
        .into_iter()
        .filter(|(path, _, bits)| {
            bits.is_empty() || Instant::now() >= deadline || !holds_nothing(path)
        })
        .collect()
}

/// Evaluates all 3 radar layers plus worktree dirtiness and target branch divergence
/// for a candidate launch before any worktree, branch, or task state is mutated.
///
/// Strictly local: uses only local Git state, local claim files, and local DevMap CSR
/// indexes, bounded by [`RADAR_TOTAL_BUDGET`]. When no `.devmap` graph exists, Layer 1
/// claim checks and Layer 3 ODB merge checks still run and enforce conflicts gracefully.
pub fn evaluate_launch_preflight(
    req: &LaunchPreflightRequest,
) -> Result<LaunchPreflightVerdict, CommandError> {
    run_siblings::evaluate_launch_preflight_beside(req, None)
}

/// What a finished radar scan means for the launch `req`.
fn judge_launch(
    req: &LaunchPreflightRequest,
    scan: RadarScanInternal,
) -> Result<LaunchPreflightVerdict, CommandError> {
    let RadarScanInternal {
        mut report,
        anchor_path,
        worktrees,
        layer1_holders,
        mut overlays,
        signature_changed,
        csr_opt,
        truncated_elsewhere,
        deadline,
    } = scan;
    // Whether the pairs were cut is judged below, once it is known which count.
    let mut pairs_cut = report.truncated;
    report.truncated = truncated_elsewhere;

    let non_bare: Vec<&WorktreeInfo> = worktrees.iter().filter(|w| !w.is_bare).collect();
    let mut candidate_file_symbols: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut candidate_files_set: BTreeSet<String> = BTreeSet::new();
    for f in &req.candidate_files {
        if let Some(norm) = normalize_preflight_rel_path(f) {
            candidate_files_set.insert(norm);
        }
    }
    let mut candidate_symbols_set: BTreeSet<String> = BTreeSet::new();
    for s in &req.candidate_symbols {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            candidate_symbols_set.insert(trimmed.to_string());
        }
    }
    for (raw_file, raw_syms) in &req.candidate_file_symbols {
        let Some(norm) = normalize_preflight_rel_path(raw_file) else {
            continue;
        };
        candidate_files_set.insert(norm.clone());
        let mut syms = BTreeSet::new();
        for s in raw_syms {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                syms.insert(trimmed.to_string());
                candidate_symbols_set.insert(trimmed.to_string());
            }
        }
        if !syms.is_empty() {
            candidate_file_symbols.insert(norm, syms.into_iter().collect());
        }
    }
    let candidate_files: Vec<String> = candidate_files_set.into_iter().collect();
    let candidate_symbols: Vec<String> = candidate_symbols_set.into_iter().collect();
    let checkout_ref = req
        .checkout_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&req.repo_path);
    let target_checkout_branch: Option<String> = non_bare
        .iter()
        .find(|w| same_worktree_path(&w.path, checkout_ref))
        .and_then(|w| w.branch.clone());

    let effective_scope_source = if candidate_files.is_empty() && candidate_symbols.is_empty() {
        PreflightScopeSource::Empty
    } else if req.scope_source == PreflightScopeSource::Inferred {
        PreflightScopeSource::Inferred
    } else {
        PreflightScopeSource::Explicit
    };
    let unscoped_isolated =
        req.isolate_worktree && candidate_files.is_empty() && candidate_symbols.is_empty();
    let mut unscoped_holding_lanes: BTreeSet<String> = BTreeSet::new();

    let mut claim_hits: Vec<PreflightClaimHit> = Vec::new();
    let mut dirty_hits: Vec<PreflightDirtyHit> = Vec::new();
    let mut semantic_hits: Vec<PreflightSemanticHit> = Vec::new();
    let mut odb_hits: Vec<PreflightOdbHit> = Vec::new();
    let mut branch_divergence: Option<PreflightBranchDivergence> = None;

    // Layer 1: Candidate files/symbols against active claims (lanes + file-claims.jsonl).
    if !candidate_files.is_empty() || !candidate_symbols.is_empty() {
        for holder in &layer1_holders {
            if holder_matches_exclusion(holder, req) {
                continue;
            }
            let mut file_hits = BTreeSet::new();
            let mut sym_hits = BTreeSet::new();
            for cf in &candidate_files {
                for hf in &holder.claimed_files {
                    if let Some(hnorm) = normalize_preflight_rel_path(hf) {
                        if paths_overlap(cf, &hnorm) {
                            let cand_syms = effective_symbols_for_file(
                                &candidate_files,
                                &candidate_symbols,
                                &candidate_file_symbols,
                                cf,
                            );
                            let holder_syms = effective_symbols_for_file(
                                &holder.claimed_files,
                                &holder.claimed_symbols,
                                &holder.file_symbols,
                                &hnorm,
                            );
                            if is_disjoint_file_symbol_claim(cf, &hnorm, &cand_syms, &holder_syms) {
                                continue;
                            }
                            if cf == &hnorm {
                                for s in shared_symbols_between(&cand_syms, &holder_syms) {
                                    sym_hits.insert(s);
                                }
                            }
                            let narrower = if cf.len() >= hnorm.len() {
                                cf.clone()
                            } else {
                                hnorm
                            };
                            file_hits.insert(narrower);
                        }
                    }
                }
            }
            for s in shared_symbols_between(&candidate_symbols, &holder.claimed_symbols) {
                sym_hits.insert(s);
            }
            if !file_hits.is_empty() || !sym_hits.is_empty() {
                claim_hits.push(PreflightClaimHit {
                    holder: holder.agent_id.clone(),
                    branch: holder.branch.clone(),
                    overlapping_files: file_hits.into_iter().collect(),
                    overlapping_symbols: sym_hits.into_iter().collect(),
                });
            }
        }
    } else if !req.isolate_worktree {
        // Launching in-place with no explicit file scope: check if another holder actively
        // claims files in this exact checkout or branch.
        for holder in &layer1_holders {
            if holder_matches_exclusion(holder, req) {
                continue;
            }
            let same_wt = holder
                .worktree_path
                .as_deref()
                .is_some_and(|wt| same_worktree_path(wt, checkout_ref));
            let same_branch = req
                .target_branch
                .as_deref()
                .or(target_checkout_branch.as_deref())
                .is_some_and(|b| !b.is_empty() && holder.branch == b);
            if (same_wt || same_branch)
                && (!holder.claimed_files.is_empty() || !holder.claimed_symbols.is_empty())
            {
                claim_hits.push(PreflightClaimHit {
                    holder: holder.agent_id.clone(),
                    branch: holder.branch.clone(),
                    overlapping_files: holder.claimed_files.clone(),
                    overlapping_symbols: holder.claimed_symbols.clone(),
                });
            }
        }
    } else {
        // Strict unscoped isolated launch: if any sibling lane holds active claims,
        // block the launch until explicit scope or an override is provided.
        for holder in &layer1_holders {
            if holder_matches_exclusion(holder, req) {
                continue;
            }
            if !holder.claimed_files.is_empty() || !holder.claimed_symbols.is_empty() {
                unscoped_holding_lanes.insert(holder.agent_id.clone());
            }
        }
    }

    // Dirty worktree check (within remaining radar budget).
    let mut clean: HashMap<&str, bool> = HashMap::new();
    for wt in &non_bare {
        if Instant::now() >= deadline {
            report.truncated = true;
            report.scan_errors.push(RadarScanError {
                worktree: wt.path.clone(),
                error: "preflight dirty-path scan skipped: radar budget exhausted".to_string(),
            });
            break;
        }
        let is_target_wt = same_worktree_path(&wt.path, checkout_ref);
        if !unscoped_isolated && !is_target_wt && candidate_files.is_empty() {
            continue;
        }
        if !unscoped_isolated && is_target_wt && req.isolate_worktree && candidate_files.is_empty()
        {
            continue;
        }
        let dirty = read_worktree_dirty_paths(Path::new(&wt.path));
        clean.insert(&wt.path, dirty.as_ref().is_ok_and(DirtyPaths::is_clean));
        match dirty {
            Ok(DirtyPaths {
                tracked,
                untracked,
                truncated,
            }) => {
                if truncated {
                    report.scan_errors.push(RadarScanError {
                        worktree: wt.path.clone(),
                        error: format!(
                            "only the first {MAX_PREFLIGHT_DIRTY_PATHS} uncommitted paths were compared"
                        ),
                    });
                }
                if unscoped_isolated {
                    if !tracked.is_empty() {
                        if let Some(ref b) = wt.branch {
                            unscoped_holding_lanes.insert(format!("branch:{b}"));
                        } else {
                            unscoped_holding_lanes.insert(wt.path.clone());
                        }
                    }
                    continue;
                }
                let colliding: Vec<String> = if !candidate_files.is_empty() {
                    tracked
                        .iter()
                        .chain(untracked.iter())
                        .filter(|p| candidate_files.iter().any(|cf| paths_overlap(cf, p)))
                        .cloned()
                        .collect()
                } else if is_target_wt && !req.isolate_worktree {
                    tracked
                } else {
                    Vec::new()
                };
                if !colliding.is_empty() {
                    dirty_hits.push(PreflightDirtyHit {
                        worktree: wt.path.clone(),
                        branch: wt.branch.clone(),
                        paths: colliding,
                    });
                }
            }
            Err(err) => {
                report.scan_errors.push(RadarScanError {
                    worktree: wt.path.clone(),
                    error: format!("dirty status check failed: {err}"),
                });
            }
        }
    }

    // A new worktree meets only work its commit does not have.
    if let (true, Some((csr, _))) = (req.isolate_worktree, &csr_opt) {
        let before = overlays.len();
        overlays = overlays_beyond_launch(req, checkout_ref, &non_bare, overlays, &clean, deadline);
        if overlays.len() < before {
            report.semantic_conflicts =
                compute_semantic_conflicts(&overlays, &signature_changed, csr);
            pairs_cut = report.semantic_conflicts.len() > MAX_RADAR_CONFLICTS_PER_LAYER;
            report
                .semantic_conflicts
                .truncate(MAX_RADAR_CONFLICTS_PER_LAYER);
        }
    }
    report.truncated |= pairs_cut;

    // Layer 2: 1-hop DevMap CSR semantic collisions (gracefully skipped if no `.devmap`).
    if let Some((ref csr, _)) = csr_opt {
        let scoped = !candidate_files.is_empty() || !candidate_symbols.is_empty();
        if scoped && Instant::now() >= deadline {
            // Not compared is not free of conflicts.
            report.truncated = true;
            report.scan_errors.push(RadarScanError {
                worktree: anchor_path.to_string_lossy().into_owned(),
                error: "semantic check skipped: radar budget exhausted".to_string(),
            });
        } else if scoped {
            if let Some(cand_bits) =
                map_candidate_scope_to_csr_nodes(&anchor_path, &candidate_files, &candidate_symbols)
            {
                if !cand_bits.is_empty() {
                    crate::engine::research_runtime::on_worktree_preflight_semantic_scan(
                        &anchor_path,
                        checkout_ref,
                        req.target_branch.as_deref(),
                        &cand_bits,
                        &overlays,
                        csr,
                    );
                    let cand_vec = cand_bits.to_vec();
                    let cand_label = req
                        .target_branch
                        .clone()
                        .unwrap_or_else(|| "(candidate)".to_string());
                    for (wt, br, bits) in &overlays {
                        if bits.is_empty() {
                            continue;
                        }
                        let mut direct_overlap = 0usize;
                        let mut linked_1hop = 0usize;
                        for &u in &cand_vec {
                            if bits.contains(u) {
                                direct_overlap += 1;
                            }
                            for &target in csr.outgoing_edges(u) {
                                if target != u && bits.contains(target) {
                                    linked_1hop += 1;
                                }
                            }
                        }
                        for &v in &bits.to_vec() {
                            for &target in csr.outgoing_edges(v) {
                                if target != v && cand_bits.contains(target) {
                                    linked_1hop += 1;
                                }
                            }
                        }
                        if direct_overlap > 0 || linked_1hop > 0 {
                            let relation = if direct_overlap > 0 {
                                "same_csr_node"
                            } else {
                                "caller_callee_1hop"
                            };
                            semantic_hits.push(PreflightSemanticHit {
                                worktree_a: checkout_ref.to_string(),
                                branch_a: Some(cand_label.clone()),
                                worktree_b: wt.clone(),
                                branch_b: br.clone(),
                                relation: relation.to_string(),
                                direct_dirty_node_overlap: direct_overlap,
                                caller_callee_linked_nodes: linked_1hop,
                            });
                        }
                    }
                }
            }
        }
        // Also surface existing cross-worktree semantic conflicts involving the target checkout or branch.
        for sc in &report.semantic_conflicts {
            let touches_target = same_worktree_path(&sc.worktree_a, checkout_ref)
                || same_worktree_path(&sc.worktree_b, checkout_ref)
                || req.target_branch.as_deref().is_some_and(|tb| {
                    sc.branch_a.as_deref() == Some(tb) || sc.branch_b.as_deref() == Some(tb)
                });
            if touches_target {
                let already = semantic_hits.iter().any(|h| {
                    (same_worktree_path(&h.worktree_a, &sc.worktree_a)
                        && same_worktree_path(&h.worktree_b, &sc.worktree_b))
                        || (same_worktree_path(&h.worktree_a, &sc.worktree_b)
                            && same_worktree_path(&h.worktree_b, &sc.worktree_a))
                });
                if !already {
                    semantic_hits.push(PreflightSemanticHit {
                        worktree_a: sc.worktree_a.clone(),
                        branch_a: sc.branch_a.clone(),
                        worktree_b: sc.worktree_b.clone(),
                        branch_b: sc.branch_b.clone(),
                        relation: sc.relation.clone(),
                        direct_dirty_node_overlap: sc.direct_dirty_node_overlap,
                        caller_callee_linked_nodes: sc.caller_callee_linked_nodes,
                    });
                }
            }
        }
    }

    // Layer 3: Quarantined ODB 3-way merge conflicts & target branch divergence.
    let mut whole_history: Option<bool> = None;
    for odb in &report.odb_merge_conflicts {
        let touches_target = same_worktree_path(&odb.worktree_a, checkout_ref)
            || same_worktree_path(&odb.worktree_b, checkout_ref)
            || req.target_branch.as_deref().is_some_and(|tb| {
                odb.branch_a.as_deref() == Some(tb) || odb.branch_b.as_deref() == Some(tb)
            })
            || (!candidate_files.is_empty()
                && odb
                    .paths
                    .iter()
                    .any(|p| candidate_files.iter().any(|cf| paths_overlap(cf, p))));
        // Where one side has every commit of the other there is nothing to merge, so git
        // not saying so (its merge took too long, say) leaves nothing open.
        let nothing_to_merge = || {
            let head = |path: &str| {
                non_bare
                    .iter()
                    .find(|w| w.path == path)
                    .map(|w| w.head.as_str())
            };
            let (Some(a), Some(b)) = (head(&odb.worktree_a), head(&odb.worktree_b)) else {
                return false;
            };
            [(a, b), (b, a)].into_iter().any(|(tip, commit)| {
                crate::harness::review::contains(&anchor_path, tip, commit).unwrap_or(false)
            })
        };
        if touches_target && odb.state != "conflict" {
            if req.isolate_worktree && nothing_to_merge() {
                continue;
            }
            let whole_history = || {
                *whole_history.get_or_insert_with(|| {
                    crate::engine::provenance::is_shallow(&anchor_path)
                        .is_ok_and(|shallow| !shallow)
                })
            };
            report
                .scan_errors
                .extend(unanswered_pair(odb, whole_history));
        } else if touches_target {
            odb_hits.push(PreflightOdbHit {
                worktree_a: odb.worktree_a.clone(),
                branch_a: odb.branch_a.clone(),
                worktree_b: odb.worktree_b.clone(),
                branch_b: odb.branch_b.clone(),
                state: odb.state.clone(),
                paths: odb.paths.clone(),
                paths_total: odb.paths_total,
                reason: odb.reason.clone(),
            });
        }
    }

    if let Some(ref tb) = req.target_branch {
        let tb = tb.trim();
        if !tb.is_empty() && Instant::now() >= deadline {
            report.scan_errors.push(RadarScanError {
                worktree: anchor_path.to_string_lossy().into_owned(),
                error: format!("branch merge-tree check against {tb} skipped: out of time"),
            });
        } else if !tb.is_empty() {
            let target_ref = format!("refs/heads/{tb}");
            let target_exists = crate::engine::git_cli::git_text(
                &anchor_path,
                &["show-ref", "--verify", "--quiet", &target_ref],
            )
            .is_ok();
            let anchor_branch = non_bare
                .iter()
                .find(|w| same_worktree_path(&w.path, &anchor_path.to_string_lossy()))
                .and_then(|w| w.branch.clone())
                .unwrap_or_else(|| "HEAD".to_string());
            if target_exists && anchor_branch != tb {
                let base_ref = if anchor_branch == "HEAD" {
                    "HEAD".to_string()
                } else {
                    format!("refs/heads/{anchor_branch}")
                };
                let counted = crate::engine::git_cli::git_text(
                    &anchor_path,
                    &[
                        "rev-list",
                        "--left-right",
                        "--count",
                        &format!("{base_ref}...{target_ref}"),
                    ],
                )
                .ok()
                .and_then(|text| {
                    let mut parts = text.split_whitespace();
                    let l = parts.next()?.parse::<usize>().ok()?;
                    let r = parts.next()?.parse::<usize>().ok()?;
                    Some((l, r))
                });
                if counted.is_none() {
                    report.scan_errors.push(RadarScanError {
                        worktree: anchor_path.to_string_lossy().into_owned(),
                        error: format!(
                            "branch merge-tree check ({anchor_branch} vs {tb}) skipped: \
                             their commits could not be compared"
                        ),
                    });
                }
                let (behind, ahead) = counted.unwrap_or((0, 0));

                let mut merge_conflicts = Vec::new();
                // Past the deadline this answers `Unknown`, which is reported.
                if ahead > 0 && behind > 0 {
                    match crate::engine::object_quarantine::merge_tree_candidate(
                        &anchor_path,
                        &base_ref,
                        &target_ref,
                        deadline,
                    ) {
                        MergeCandidate::Clean { .. } => {}
                        MergeCandidate::Conflict { paths, paths_total } => {
                            merge_conflicts = paths.clone();
                            let already = odb_hits.iter().any(|h| {
                                (h.branch_a.as_deref() == Some(anchor_branch.as_str())
                                    && h.branch_b.as_deref() == Some(tb))
                                    || (h.branch_b.as_deref() == Some(anchor_branch.as_str())
                                        && h.branch_a.as_deref() == Some(tb))
                            });
                            if !already {
                                odb_hits.push(PreflightOdbHit {
                                    worktree_a: anchor_path.to_string_lossy().into_owned(),
                                    branch_a: Some(anchor_branch.clone()),
                                    worktree_b: tb.to_string(),
                                    branch_b: Some(tb.to_string()),
                                    state: "conflict".to_string(),
                                    paths,
                                    paths_total,
                                    reason: None,
                                });
                            }
                        }
                        MergeCandidate::Unknown { reason } => {
                            report.scan_errors.push(RadarScanError {
                                worktree: anchor_path.to_string_lossy().into_owned(),
                                error: format!(
                                    "branch merge-tree check ({anchor_branch} vs {tb}) skipped: {reason}"
                                ),
                            });
                        }
                    }
                }
                if ahead > 0 || behind > 0 || !merge_conflicts.is_empty() {
                    branch_divergence = Some(PreflightBranchDivergence {
                        branch: tb.to_string(),
                        base_branch: anchor_branch,
                        ahead,
                        behind,
                        merge_conflicts,
                    });
                }
            }
        }
    }

    // Deterministic offending paths and holding lanes aggregation.
    let mut offending_set = BTreeSet::new();
    let mut holding_set = BTreeSet::new();
    for hit in &claim_hits {
        holding_set.insert(hit.holder.clone());
        for f in &hit.overlapping_files {
            offending_set.insert(f.clone());
        }
    }
    for hit in &dirty_hits {
        if let Some(ref b) = hit.branch {
            holding_set.insert(format!("branch:{b}"));
        } else {
            holding_set.insert(hit.worktree.clone());
        }
        for p in &hit.paths {
            offending_set.insert(p.clone());
        }
    }
    for hit in &semantic_hits {
        if let Some(ref b) = hit.branch_b {
            holding_set.insert(format!("branch:{b}"));
        } else {
            holding_set.insert(hit.worktree_b.clone());
        }
    }
    for hit in &odb_hits {
        if hit.state == "conflict" {
            if let Some(ref b) = hit.branch_b {
                holding_set.insert(format!("branch:{b}"));
            }
            for p in &hit.paths {
                offending_set.insert(p.clone());
            }
        }
    }
    if let Some(ref div) = branch_divergence {
        for p in &div.merge_conflicts {
            offending_set.insert(p.clone());
        }
    }

    let unscoped_isolated_block = unscoped_isolated && !unscoped_holding_lanes.is_empty();
    for lane in &unscoped_holding_lanes {
        holding_set.insert(lane.clone());
    }

    let offending_paths: Vec<String> = offending_set.into_iter().collect();
    let holding_lanes: Vec<String> = holding_set.into_iter().collect();
    let blocked = !claim_hits.is_empty()
        || !dirty_hits.is_empty()
        || !semantic_hits.is_empty()
        || odb_hits.iter().any(|h| h.state == "conflict")
        || branch_divergence
            .as_ref()
            .is_some_and(|d| !d.merge_conflicts.is_empty())
        || unscoped_isolated_block;
    let degraded = report.truncated
        || report.worktrees_unscanned > 0
        || !report.scan_errors.is_empty()
        || (unscoped_isolated && !unscoped_isolated_block);

    let summary = build_preflight_summary(
        blocked,
        degraded,
        unscoped_isolated,
        unscoped_isolated_block,
        &claim_hits,
        &dirty_hits,
        &semantic_hits,
        &odb_hits,
        branch_divergence.as_ref(),
        &offending_paths,
        &holding_lanes,
    );

    let policy_decision = if blocked || degraded {
        crate::preflight_policy::PreflightGateDecision::RequireOverride
    } else {
        crate::preflight_policy::PreflightGateDecision::Allow
    };
    let policy_reason = (blocked || degraded).then(|| summary.clone());

    Ok(LaunchPreflightVerdict {
        ok: !blocked && !degraded,
        blocked,
        degraded,
        scope_source: effective_scope_source,
        summary,
        offending_paths,
        holding_lanes,
        claim_hits,
        dirty_hits,
        semantic_hits,
        odb_hits,
        branch_divergence,
        csr_graph_available: report.csr_graph_available,
        worktrees_scanned: report.worktrees_scanned,
        worktrees_unscanned: report.worktrees_unscanned,
        truncated: report.truncated,
        scan_errors: report.scan_errors,
        semantic_unchecked: report.semantic_unchecked,
        inferred_files: candidate_files,
        inferred_symbols: candidate_symbols,
        policy_decision,
        policy_reason,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_preflight_summary(
    blocked: bool,
    degraded: bool,
    unscoped_isolated: bool,
    unscoped_isolated_block: bool,
    claim_hits: &[PreflightClaimHit],
    dirty_hits: &[PreflightDirtyHit],
    semantic_hits: &[PreflightSemanticHit],
    odb_hits: &[PreflightOdbHit],
    branch_divergence: Option<&PreflightBranchDivergence>,
    offending_paths: &[String],
    holding_lanes: &[String],
) -> String {
    if !blocked {
        if unscoped_isolated {
            return "Isolated worktree launch is unscoped (no explicit or inferred files/symbols); Layer 1 claim and dirty-worktree checks were skipped.".to_string();
        }
        if degraded {
            return "No blocking conflicts found, but preflight coverage was partial.".to_string();
        }
        return "Preflight passed with no detected conflicts.".to_string();
    }
    let mut parts = Vec::new();
    if !claim_hits.is_empty() {
        parts.push(format!(
            "{} active claim overlap{}",
            claim_hits.len(),
            if claim_hits.len() == 1 { "" } else { "s" }
        ));
    }
    if !dirty_hits.is_empty() {
        parts.push(format!(
            "{} dirty worktree collision{}",
            dirty_hits.len(),
            if dirty_hits.len() == 1 { "" } else { "s" }
        ));
    }
    if !semantic_hits.is_empty() {
        parts.push(format!(
            "{} 1-hop semantic dependency collision{}",
            semantic_hits.len(),
            if semantic_hits.len() == 1 { "" } else { "s" }
        ));
    }
    let odb_count = odb_hits.iter().filter(|h| h.state == "conflict").count();
    if odb_count > 0 {
        parts.push(format!(
            "{} ODB merge conflict{}",
            odb_count,
            if odb_count == 1 { "" } else { "s" }
        ));
    } else if let Some(div) = branch_divergence {
        if !div.merge_conflicts.is_empty() {
            parts.push(format!(
                "branch {} conflicts with {}",
                div.branch, div.base_branch
            ));
        }
    }
    if unscoped_isolated_block && parts.is_empty() {
        let mut summary = "Preflight blocked unscoped isolated launch: no file or symbol scope was declared or inferred while sibling lanes hold active claims or dirty tracked files.".to_string();
        if !holding_lanes.is_empty() {
            let preview: Vec<&str> = holding_lanes.iter().take(3).map(String::as_str).collect();
            summary.push_str(&format!(" Held by: {}.", preview.join(", ")));
        }
        summary.push_str(
            " Declare explicit scope (claimed_files/planned_files) or explicitly override preflight to proceed.",
        );
        return summary;
    }
    if unscoped_isolated_block {
        parts.push("unscoped isolated launch with active sibling lanes".to_string());
    }
    let mut summary = format!("Preflight blocked launch: {}.", parts.join(", "));
    if !offending_paths.is_empty() {
        let preview: Vec<&str> = offending_paths.iter().take(3).map(String::as_str).collect();
        let extra = offending_paths.len().saturating_sub(preview.len());
        summary.push_str(&format!(
            " Paths: {}{}.",
            preview.join(", "),
            if extra > 0 {
                format!(" (+{extra} more)")
            } else {
                String::new()
            }
        ));
    }
    if !holding_lanes.is_empty() {
        let preview: Vec<&str> = holding_lanes.iter().take(3).map(String::as_str).collect();
        summary.push_str(&format!(" Held by: {}.", preview.join(", ")));
    }
    let overlapping_symbols: Vec<&str> = {
        let mut set = BTreeSet::new();
        for hit in claim_hits {
            for sym in &hit.overlapping_symbols {
                set.insert(sym.as_str());
            }
        }
        set.into_iter().collect()
    };
    if !overlapping_symbols.is_empty() {
        let preview: Vec<&str> = overlapping_symbols.iter().take(3).copied().collect();
        let extra = overlapping_symbols.len().saturating_sub(preview.len());
        summary.push_str(&format!(
            " Symbols: {}{}.",
            preview.join(", "),
            if extra > 0 {
                format!(" (+{extra} more)")
            } else {
                String::new()
            }
        ));
    }
    summary
}

/// Formats a concise refusal message for workbench and MCP launch gates.
pub fn format_preflight_refusal(verdict: &LaunchPreflightVerdict) -> String {
    if verdict.summary.ends_with("to proceed.") {
        return verdict.summary.clone();
    }
    format!(
        "{} Resolve the conflict or explicitly override preflight to proceed.",
        verdict.summary
    )
}

/// Deterministic conflict-graph batch planner for Wave Launch.
///
/// Builds a conflict graph over up to [`MAX_WAVE_PLANNER_CANDIDATES`] queued
/// candidates using:
/// 1. Fail-closed unknown-scope conflicts (a candidate with no valid file or
///    symbol scope conflicts with every other candidate so it runs alone).
/// 2. Normalized repo-relative file path overlap (`paths_overlap`).
/// 3. Shared symbol overlap (`planned_symbols` + `agent_appended_symbols`).
/// 4. Local DevMap CSR node overlap and 1-hop caller/callee edges via
///    [`map_candidate_scope_to_csr_nodes`], with directed CSR edges providing
///    topological ordering hints.
///
/// When no `.devmap` store or CSR sidecar exists, falls back cleanly to file
/// and symbol overlap edges and emits a degraded coverage notice.
///
/// Reads only: a repository that is neither approved nor inert is refused, and
/// no ledger is created or consolidated to answer.
pub fn plan_wave_batch(req: &WaveBatchPlanRequest) -> Result<WaveBatchPlanResult, CommandError> {
    let repo = validate_repo_git_safe(&req.repo_path)?;
    let anchor_path = crate::ledger::bindings::repository_address_readonly(&req.repo_path)
        .map(|addr| PathBuf::from(addr.anchor))
        .unwrap_or(repo);
    let csr_reader = crate::codeintel::open_local_indexed_store(&anchor_path)
        .ok()
        .and_then(|store| store.open_latest_csr_sidecar().ok().flatten());

    let mut normalized_candidates = prepare_wave_candidates(&req.candidates);
    let csr_graph_available = csr_reader.is_some();
    let mut csr_nodes: Vec<RoaringBitmap> = vec![RoaringBitmap::new(); normalized_candidates.len()];
    if csr_reader.is_some() {
        for (idx, cand) in normalized_candidates.iter().enumerate() {
            if cand.unknown_scope {
                continue;
            }
            if let Some(bits) =
                map_candidate_scope_to_csr_nodes(&anchor_path, &cand.files, &cand.symbols)
            {
                csr_nodes[idx] = bits;
            }
        }
    }

    let mut result = plan_wave_batch_core(
        &mut normalized_candidates,
        req.max_batch_size,
        csr_graph_available,
        &csr_nodes,
        |node_id| {
            csr_reader
                .as_ref()
                .map(|csr| csr.outgoing_edges(node_id).to_vec())
                .unwrap_or_default()
        },
    );
    // A map that is there and could not be read is not a missing one.
    if !csr_graph_available {
        if let Some(why) = crate::codeintel::unread_map_reason(&anchor_path) {
            result.degraded_notice = Some(format!(
                "{}. Scheduled using file-overlap and symbol-overlap edges only.",
                why.trim_end_matches('.')
            ));
        }
    }
    Ok(result)
}

#[derive(Debug, Clone)]
struct PreparedWaveCandidate {
    id: String,
    title: String,
    rank: usize,
    files: Vec<String>,
    symbols: Vec<String>,
    unknown_scope: bool,
}

fn prepare_wave_candidates(raw: &[WaveBatchCandidate]) -> Vec<PreparedWaveCandidate> {
    let mut seen = BTreeSet::new();
    let mut indexed: Vec<(usize, &WaveBatchCandidate)> = Vec::new();
    for (pos, cand) in raw.iter().enumerate() {
        if seen.insert(cand.id.as_str()) {
            indexed.push((pos, cand));
        }
    }
    indexed.sort_by(|(pos_a, a), (pos_b, b)| {
        a.rank
            .cmp(&b.rank)
            .then_with(|| pos_a.cmp(pos_b))
            .then_with(|| a.id.cmp(&b.id))
    });
    indexed.truncate(MAX_WAVE_PLANNER_CANDIDATES);

    indexed
        .into_iter()
        .map(|(_, cand)| {
            let mut has_invalid_file = false;
            let mut file_set = BTreeSet::new();
            for raw_file in &cand.files {
                match normalize_preflight_rel_path(raw_file) {
                    Some(norm) => {
                        file_set.insert(norm);
                    }
                    None => {
                        has_invalid_file = true;
                    }
                }
            }
            let mut sym_set = BTreeSet::new();
            for raw_sym in &cand.symbols {
                let trimmed = raw_sym.trim();
                if !trimmed.is_empty() {
                    sym_set.insert(trimmed.to_string());
                }
            }
            let files: Vec<String> = file_set.into_iter().collect();
            let symbols: Vec<String> = sym_set.into_iter().collect();
            let unknown_scope = has_invalid_file || (files.is_empty() && symbols.is_empty());
            PreparedWaveCandidate {
                id: cand.id.clone(),
                title: cand.title.clone(),
                rank: cand.rank,
                files,
                symbols,
                unknown_scope,
            }
        })
        .collect()
}

fn plan_wave_batch_core<F>(
    candidates: &mut [PreparedWaveCandidate],
    max_batch_size: usize,
    csr_graph_available: bool,
    csr_nodes: &[RoaringBitmap],
    outgoing_edges: F,
) -> WaveBatchPlanResult
where
    F: Fn(u32) -> Vec<u32>,
{
    let n = candidates.len();
    let degraded = !csr_graph_available;
    let degraded_notice = if degraded {
        Some(
            "DevMap CSR graph unavailable (.devmap store missing); scheduled using file-overlap and symbol-overlap edges only."
                .to_string(),
        )
    } else {
        None
    };

    if n == 0 || max_batch_size == 0 {
        return WaveBatchPlanResult {
            chosen_ids: Vec::new(),
            waves: Vec::new(),
            deferred: Vec::new(),
            edges: Vec::new(),
            csr_graph_available,
            degraded,
            degraded_notice,
        };
    }

    let mut conflict_mask: Vec<u32> = vec![0; n];
    // prereq_mask[caller] has bit `callee` set when CSR has a directed 1-hop
    // edge caller -> callee (and not vice versa), hinting callee should run first.
    let mut prereq_mask: Vec<u32> = vec![0; n];
    let mut edges: Vec<WaveBatchConflictEdge> = Vec::new();
    // Map (i, j) -> (kind, detail) for deterministic deferred reason lookup.
    let mut pair_reason: std::collections::BTreeMap<(usize, usize), (String, String)> =
        std::collections::BTreeMap::new();

    for i in 0..n {
        for j in (i + 1)..n {
            let mut found: Option<(&'static str, String)> = None;

            if candidates[i].unknown_scope || candidates[j].unknown_scope {
                found = Some((
                    "unknown_scope",
                    "unknown scope cannot run in parallel".to_string(),
                ));
            } else if let Some(path) =
                first_overlapping_path(&candidates[i].files, &candidates[j].files)
            {
                found = Some(("file_overlap", path));
            } else if let Some(sym) =
                first_overlapping_symbol(&candidates[i].symbols, &candidates[j].symbols)
            {
                found = Some(("symbol_overlap", sym));
            } else if csr_graph_available && !csr_nodes[i].is_empty() && !csr_nodes[j].is_empty() {
                let i_nodes = csr_nodes[i].to_vec();
                let j_nodes = csr_nodes[j].to_vec();
                let direct = i_nodes
                    .iter()
                    .filter(|&&u| csr_nodes[j].contains(u))
                    .count();
                if direct > 0 {
                    found = Some((
                        "csr_direct",
                        format!(
                            "{direct} shared DevMap CSR symbol node{}",
                            if direct == 1 { "" } else { "s" }
                        ),
                    ));
                } else {
                    let mut i_calls_j = 0usize;
                    for &u in &i_nodes {
                        for target in outgoing_edges(u) {
                            if target != u && csr_nodes[j].contains(target) {
                                i_calls_j += 1;
                            }
                        }
                    }
                    let mut j_calls_i = 0usize;
                    for &v in &j_nodes {
                        for target in outgoing_edges(v) {
                            if target != v && csr_nodes[i].contains(target) {
                                j_calls_i += 1;
                            }
                        }
                    }
                    let total_1hop = i_calls_j + j_calls_i;
                    if total_1hop > 0 {
                        if i_calls_j > 0 && j_calls_i == 0 {
                            prereq_mask[i] |= 1u32 << j;
                        } else if j_calls_i > 0 && i_calls_j == 0 {
                            prereq_mask[j] |= 1u32 << i;
                        }
                        found = Some((
                            "csr_1hop",
                            format!(
                                "{total_1hop} 1-hop DevMap CSR caller/callee link{}",
                                if total_1hop == 1 { "" } else { "s" }
                            ),
                        ));
                    }
                }
            }

            if let Some((kind, detail)) = found {
                conflict_mask[i] |= 1u32 << j;
                conflict_mask[j] |= 1u32 << i;
                edges.push(WaveBatchConflictEdge {
                    from_id: candidates[i].id.clone(),
                    to_id: candidates[j].id.clone(),
                    kind: kind.to_string(),
                    detail: detail.clone(),
                });
                pair_reason.insert((i, j), (kind.to_string(), detail));
            }
        }
    }

    // Partition all candidates into ordered conflict-free waves using exact
    // priority-weighted independent set selection (N <= 20).
    let mut remaining_mask: u32 = if n == 32 { u32::MAX } else { (1u32 << n) - 1 };
    let mut waves: Vec<WaveBatchWave> = Vec::new();
    let mut wave_index = 1usize;

    // Priority comes from the candidate's rank, not its position: candidates
    // that share a rank share a priority tier, so the topological hint below
    // can break their tie. With distinct ranks (sorted by
    // `prepare_wave_candidates`) the tiers equal the old positional weights.
    let mut rank_tiers: Vec<usize> = candidates.iter().map(|c| c.rank).collect();
    rank_tiers.sort_unstable();
    rank_tiers.dedup();
    let rank_weight = |i: usize| -> u64 {
        let tier = rank_tiers.partition_point(|&rank| rank < candidates[i].rank);
        ((rank_tiers.len() - tier) as u64) * 1_000
    };

    while remaining_mask != 0 {
        // Compute per-node weights for this wave:
        // - Packing weight (100_000) maximizes safe parallel throughput per wave.
        // - Rank priority weight (rank tier * 1_000) keeps higher-ranked candidates first.
        // - Topological hint (+250) prefers candidates with no remaining CSR
        //   prerequisites that unblock other remaining candidates (breaks equal-rank
        //   ties in favor of callees without overriding strict rank priority).
        let mut weights = vec![0u64; n];
        for i in 0..n {
            if (remaining_mask & (1u32 << i)) == 0 {
                continue;
            }
            let base = 100_000u64 + rank_weight(i);
            let has_unmet_prereq = (prereq_mask[i] & remaining_mask) != 0;
            let unblocks_other = (0..n).any(|other| {
                other != i
                    && (remaining_mask & (1u32 << other)) != 0
                    && (prereq_mask[other] & (1u32 << i)) != 0
            });
            let topo_bonus = if !has_unmet_prereq && unblocks_other {
                250u64
            } else {
                0u64
            };
            weights[i] = base + topo_bonus;
        }

        let best_mask = select_best_independent_set(
            n,
            remaining_mask,
            max_batch_size,
            &conflict_mask,
            &weights,
        );
        let mut wave_indices: Vec<usize> =
            (0..n).filter(|&i| (best_mask & (1u32 << i)) != 0).collect();
        wave_indices.sort_unstable();

        waves.push(WaveBatchWave {
            wave_index,
            candidate_ids: wave_indices
                .iter()
                .map(|&i| candidates[i].id.clone())
                .collect(),
        });
        remaining_mask &= !best_mask;
        wave_index += 1;
    }

    let chosen_ids = waves
        .first()
        .map(|w| w.candidate_ids.clone())
        .unwrap_or_default();
    let chosen_indices: Vec<usize> = (0..n)
        .filter(|&i| chosen_ids.iter().any(|id| id == &candidates[i].id))
        .collect();

    let mut deferred = Vec::new();
    for i in 0..n {
        if chosen_indices.contains(&i) {
            continue;
        }
        // Find the highest-ranked chosen wave-1 candidate that conflicts with i.
        if let Some(&blocker) = chosen_indices
            .iter()
            .find(|&&c| (conflict_mask[i] & (1u32 << c)) != 0)
        {
            let key = if i < blocker {
                (i, blocker)
            } else {
                (blocker, i)
            };
            let (kind, detail) = pair_reason
                .get(&key)
                .cloned()
                .unwrap_or_else(|| ("conflict".to_string(), String::new()));
            let blocker_title = &candidates[blocker].title;
            let reason = match kind.as_str() {
                "unknown_scope" => {
                    format!("its scope is unknown next to \"{blocker_title}\"")
                }
                "file_overlap" => {
                    format!("its files overlap \"{blocker_title}\" on {detail}")
                }
                "symbol_overlap" => {
                    format!("its symbol scope overlaps \"{blocker_title}\" on {detail}")
                }
                "csr_direct" => {
                    format!("shares DevMap CSR symbol graph with \"{blocker_title}\" ({detail})")
                }
                "csr_1hop" => {
                    format!("1-hop DevMap CSR dependency with \"{blocker_title}\" ({detail})")
                }
                _ => format!("conflicts with \"{blocker_title}\""),
            };
            deferred.push(WaveBatchDeferred {
                id: candidates[i].id.clone(),
                title: candidates[i].title.clone(),
                blocked_by_id: candidates[blocker].id.clone(),
                blocked_by_title: blocker_title.clone(),
                kind,
                reason,
            });
        }
    }

    WaveBatchPlanResult {
        chosen_ids,
        waves,
        deferred,
        edges,
        csr_graph_available,
        degraded,
        degraded_notice,
    }
}

fn first_overlapping_path(a: &[String], b: &[String]) -> Option<String> {
    for x in a {
        for y in b {
            if paths_overlap(x, y) {
                return Some(if x.len() >= y.len() {
                    x.clone()
                } else {
                    y.clone()
                });
            }
        }
    }
    None
}

fn first_overlapping_symbol(a: &[String], b: &[String]) -> Option<String> {
    let b_set: BTreeSet<&str> = b.iter().map(String::as_str).collect();
    a.iter().find(|s| b_set.contains(s.as_str())).cloned()
}

/// Exact branch-and-bound maximum priority-weighted independent set of size
/// `<= max_size` over `eligible_mask` (`n <= 20`). Ties break deterministically
/// in favor of the lexicographically smaller rank index sequence.
fn select_best_independent_set(
    n: usize,
    eligible_mask: u32,
    max_size: usize,
    conflict_mask: &[u32],
    weights: &[u64],
) -> u32 {
    struct Search<'a> {
        n: usize,
        max_size: usize,
        conflict_mask: &'a [u32],
        weights: &'a [u64],
        best_score: u64,
        best_mask: u32,
    }

    impl Search<'_> {
        fn better_tie(&self, cand_mask: u32, best_mask: u32) -> bool {
            // Compare lowest differing bit index: smaller index = higher rank.
            let diff = cand_mask ^ best_mask;
            if diff == 0 {
                return false;
            }
            let lowest = diff.trailing_zeros();
            (cand_mask & (1u32 << lowest)) != 0
        }

        fn dfs(&mut self, current_mask: u32, current_score: u64, current_len: usize, avail: u32) {
            if current_score > self.best_score
                || (current_score == self.best_score
                    && current_mask != 0
                    && (self.best_mask == 0 || self.better_tie(current_mask, self.best_mask)))
            {
                self.best_score = current_score;
                self.best_mask = current_mask;
            }
            let slots_left = self.max_size.saturating_sub(current_len);
            if slots_left == 0 || avail == 0 {
                return;
            }
            // Upper bound: sum of top `slots_left` weights in `avail`.
            let mut avail_weights: Vec<u64> = Vec::with_capacity(avail.count_ones() as usize);
            let mut tmp = avail;
            while tmp != 0 {
                let idx = tmp.trailing_zeros() as usize;
                avail_weights.push(self.weights[idx]);
                tmp &= tmp - 1;
            }
            avail_weights.sort_unstable_by(|a, b| b.cmp(a));
            let optimistic: u64 = avail_weights.into_iter().take(slots_left).sum();
            if current_score + optimistic < self.best_score {
                return;
            }

            let idx = avail.trailing_zeros() as usize;
            let bit = 1u32 << idx;
            let rest = avail & !bit;

            // Branch 1: include idx (and prune all neighbors conflicting with idx).
            let next_avail = rest & !self.conflict_mask[idx];
            self.dfs(
                current_mask | bit,
                current_score + self.weights[idx],
                current_len + 1,
                next_avail,
            );

            // Branch 2: exclude idx.
            self.dfs(current_mask, current_score, current_len, rest);
        }
    }

    let mut search = Search {
        n,
        max_size,
        conflict_mask,
        weights,
        best_score: 0,
        best_mask: 0,
    };
    let _ = search.n;
    search.dfs(0, 0, 0, eligible_mask);
    search.best_mask
}

#[cfg(test)]
mod contract_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codeintel::worktree_overlay::CSR_LOOKUPS_BUILT;
    use crate::codeintel::{provision_worktree_devmap_zero_copy, sync_worktree_overlay};
    use crate::engine::worktree::list_worktrees;
    use crate::procguard::LockedSpawn;
    use std::process::Command;

    fn git(repo: &Path, args: &[&str]) {
        let mut out_cmd = Command::new("git");
        crate::test_support::pin_git(&mut out_cmd);
        let out = out_cmd
            .current_dir(repo)
            .args(args)
            .output_locked()
            .expect("git spawn");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn agent_bus_claims_and_messages_coordinate_across_sibling_worktrees_with_caps() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path();
        crate::test_support::trust_repo(anchor);

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_a = wt_parent.path().join("agent-a");
        let wt_b = wt_parent.path().join("agent-b");
        git(
            anchor,
            &["worktree", "add", "-b", "agent/a", wt_a.to_str().unwrap()],
        );
        git(
            anchor,
            &["worktree", "add", "-b", "agent/b", wt_b.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&wt_a);
        crate::test_support::trust_repo(&wt_b);

        // Register claims from two DIFFERENT worktree paths; both resolve to `<common>/gitpulse/lanes/`!
        register_or_update_lane(
            wt_a.to_str().unwrap(),
            "claude-1",
            "agent/a",
            Some(wt_a.to_str().unwrap()),
            &["src".into()],
            &["src/auth".into()],
            &["verify_token".into()],
        )
        .unwrap();

        register_or_update_lane(
            wt_b.to_str().unwrap(),
            "codex-2",
            "agent/b",
            Some(wt_b.to_str().unwrap()),
            &["src".into()],
            &["src/auth/jwt.rs".into()],
            &["verify_token".into()],
        )
        .unwrap();

        let lanes = list_lanes(anchor.to_str().unwrap()).unwrap();
        assert_eq!(lanes.len(), 2);
        let claim_hits = compute_claim_conflicts(&lanes);
        assert_eq!(claim_hits.len(), 1);
        assert_eq!(claim_hits[0].overlapping_files, vec!["src/auth/jwt.rs"]);
        assert_eq!(claim_hits[0].overlapping_symbols, vec!["verify_token"]);

        // Post direct & broadcast messages from wt_a and read from wt_b; git status stays clean!
        let m1 = post_message(
            wt_a.to_str().unwrap(),
            MessageOrigin::Agent,
            "claude-1",
            Some("codex-2"),
            "interface_change",
            "Updated verify_token() to return Result<Claims, AuthError>",
            Some("agent/a"),
        )
        .unwrap();
        assert_eq!(m1.seq, 1);

        let _m2 = post_message(
            wt_a.to_str().unwrap(),
            MessageOrigin::Agent,
            "claude-1",
            Some("other-agent"),
            "private",
            "Not for codex-2",
            None,
        )
        .unwrap();

        let inbox_b = read_messages(wt_b.to_str().unwrap(), Some("codex-2"), 0).unwrap();
        assert_eq!(inbox_b.messages.len(), 1);
        assert_eq!(inbox_b.messages[0].seq, 1);

        // Adversarial validation: empty body and oversized body are rejected!
        assert!(post_message(
            wt_a.to_str().unwrap(),
            MessageOrigin::Agent,
            "claude-1",
            None,
            "note",
            "   ",
            None
        )
        .is_err());
        let huge = "x".repeat(MAX_MESSAGE_BODY_BYTES + 1);
        assert!(post_message(
            wt_a.to_str().unwrap(),
            MessageOrigin::Agent,
            "claude-1",
            None,
            "note",
            &huge,
            None
        )
        .is_err());

        // Release lane cleans up claim.
        assert!(release_lane(wt_a.to_str().unwrap(), "claude-1").unwrap());
        assert_eq!(list_lanes(anchor.to_str().unwrap()).unwrap().len(), 1);
    }

    fn seed_clean_indexed_anchor_with_csr() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let anchor = dir.path();
        git(anchor, &["init", "-q", "-b", "main"]);
        fs::write(anchor.join(".gitignore"), ".devmap/\n.devcouncil/\n").unwrap();
        fs::create_dir_all(anchor.join("src")).unwrap();
        let caller_src = "pub fn probe_caller() { probe_callee(); }\n";
        let callee_src = "pub fn probe_callee() {}\n";
        fs::write(anchor.join("src/caller.rs"), caller_src).unwrap();
        fs::write(anchor.join("src/callee.rs"), callee_src).unwrap();
        git(
            anchor,
            &["add", ".gitignore", "src/caller.rs", "src/callee.rs"],
        );
        git(
            anchor,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "seed caller and callee",
            ],
        );

        let canon_anchor = crate::engine::process::canonicalize_plain(anchor).unwrap();
        crate::test_support::trust_repo(&canon_anchor);
        crate::devmap::ensure_state_dir_excluded(&canon_anchor);

        let mut head_cmd = Command::new("git");
        crate::test_support::pin_git(&mut head_cmd);
        let head_out = head_cmd
            .current_dir(&canon_anchor)
            .args(["rev-parse", "HEAD"])
            .output_locked()
            .unwrap();
        let head_sha = String::from_utf8_lossy(&head_out.stdout).trim().to_string();

        let scanned = devmap_extract::scan_tree(&canon_anchor).unwrap();
        let hashes: std::collections::BTreeMap<String, u64> = scanned
            .file_hashes()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();

        let db = devmap_query::paths::store_path(&canon_anchor);
        fs::create_dir_all(db.parent().unwrap()).unwrap();
        let store = devmap_store::Store::open(&db).unwrap();
        store.bind_repo_root(&canon_anchor).unwrap();
        drop(store);

        let root_str = canon_anchor.to_string_lossy().into_owned();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &head_sha,
                r#"{"total_files":2,"total_symbols":2,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                &root_str,
            ),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);

        let primary = [
            ("src/caller.rs", "probe_caller", caller_src.len() as i64),
            ("src/callee.rs", "probe_callee", callee_src.len() as i64),
        ];
        for (idx, (path, sym, span_end)) in primary.iter().enumerate() {
            let id = (idx + 1) as i64;
            let raw_hash = *hashes.get(*path).expect("scanned hash");
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": *path,
                "language": "rust",
                "content_hash": raw_hash,
                "parse_outcome": "Clean",
                "symbols": [{
                    "name": *sym,
                    "qualified_name": format!("{path}::{sym}"),
                    "kind": "Function",
                    "span": { "start_byte": 0, "end_byte": *span_end as usize },
                    "is_exported": true
                }],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
                (
                    id,
                    raw_hash as i64,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
            let qname = format!("{path}::{sym}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
                (id, *sym, &qname, *span_end),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?3, ?4)",
                (id << 24, *sym, &qname, *path),
            )
            .unwrap();
        }
        conn.execute_batch(include_str!("../../tests/fixtures/devmap_edge_rows.sql"))
            .unwrap();
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (0, 1, 2, 'probe_caller', 'probe_callee', 'Calls', 0.95, 1, NULL)",
            [],
        )
        .unwrap();
        drop(conn);

        let store = devmap_store::Store::open(&db).unwrap();
        let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
        let csr_path = devmap_store::Store::csr_sidecar_path(&db);
        edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
        drop(store);
        dir
    }

    #[test]
    fn radar_detects_cross_file_1hop_caller_callee_collision_over_zero_copy_csr() {
        let _devmap = crate::test_support::bind_real_devmap();
        let anchor_dir = seed_clean_indexed_anchor_with_csr();
        let anchor = anchor_dir.path();

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_a = wt_parent.path().join("lane-caller");
        let wt_b = wt_parent.path().join("lane-callee");
        git(
            anchor,
            &[
                "worktree",
                "add",
                "-b",
                "lane/caller",
                wt_a.to_str().unwrap(),
            ],
        );
        git(
            anchor,
            &[
                "worktree",
                "add",
                "-b",
                "lane/callee",
                wt_b.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&wt_a);
        crate::test_support::trust_repo(&wt_b);

        // Provision BOTH worktrees in Stacked Zero-Copy mode (zero SQLite copies!).
        let pa = provision_worktree_devmap_zero_copy(anchor, &wt_a).unwrap();
        let pb = provision_worktree_devmap_zero_copy(anchor, &wt_b).unwrap();
        assert!(pa.zero_copy_base_ref && pb.zero_copy_base_ref);

        // Agent A edits ONLY `src/caller.rs`; Agent B edits ONLY `src/callee.rs`!
        // Textual diff overlap is ZERO — they touch completely different files!
        fs::write(
            wt_a.join("src/caller.rs"),
            "pub fn probe_caller() { probe_callee(123); }\n",
        )
        .unwrap();
        fs::write(
            wt_b.join("src/callee.rs"),
            "pub fn probe_callee(flag: bool) {}\n",
        )
        .unwrap();
        sync_worktree_overlay(wt_a.to_str().unwrap()).unwrap();
        sync_worktree_overlay(wt_b.to_str().unwrap()).unwrap();

        let radar = scan_parallel_agent_radar(anchor.to_str().unwrap()).expect("radar scan");
        assert!(radar.csr_graph_available, "{radar:?}");
        assert!(
            radar
                .semantic_conflicts
                .iter()
                .any(|c| c.relation == "caller_callee_1hop" && c.caller_callee_linked_nodes >= 1),
            "expected cross-file 1-hop caller/callee semantic conflict, got: {radar:?}"
        );
    }

    /// Parallel worktrees of one repository whose graph is a commit behind.
    struct FanOut {
        anchor: PathBuf,
        lanes: PathBuf,
        _dirs: [tempfile::TempDir; 2],
    }

    impl FanOut {
        /// The graph knows the first commit. The parent has committed to both files since.
        fn new() -> Self {
            use crate::engine::process::canonicalize_plain;
            let anchor_dir = seed_clean_indexed_anchor_with_csr();
            let anchor = canonicalize_plain(anchor_dir.path()).unwrap();
            let lanes_dir = tempfile::tempdir().unwrap();
            let lanes = canonicalize_plain(lanes_dir.path()).unwrap();
            let fan = Self {
                anchor,
                lanes,
                _dirs: [anchor_dir, lanes_dir],
            };
            // Leases the graph of the first commit. The later ones can no longer, and are
            // compared with the parent's.
            let leased = fan.lane("leased");
            provision_worktree_devmap_zero_copy(&fan.anchor, &leased).unwrap();
            fan.commit(
                &fan.anchor,
                "src/caller.rs",
                "pub fn probe_caller() { probe_callee(1); }",
            );
            fan.commit(
                &fan.anchor,
                "src/callee.rs",
                "pub fn probe_callee(a: u8) {}",
            );
            fan
        }

        fn write(&self, at: &Path, file: &str, text: &str) {
            fs::write(at.join(file), format!("{text}\n")).unwrap();
        }

        fn commit(&self, at: &Path, file: &str, text: &str) {
            self.write(at, file, text);
            git(at, &["add", file]);
            git(
                at,
                &[
                    "-c",
                    "user.name=t",
                    "-c",
                    "user.email=t@t",
                    "commit",
                    "-qm",
                    file,
                ],
            );
        }

        /// Brings the first lane to the parent's commit.
        fn follow(&self) -> PathBuf {
            let path = self.lanes.join("leased");
            git(&path, &["merge", "-q", "--ff-only", "main"]);
            path
        }

        /// A worktree of its own at the parent's commit.
        fn lane(&self, name: &str) -> PathBuf {
            let path = self.lanes.join(name);
            git(
                &self.anchor,
                &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
            );
            crate::test_support::trust_repo(&path);
            path
        }

        fn launch(&self, isolate: bool, branch: &str, file: &str) -> LaunchPreflightVerdict {
            let repo = self.anchor.to_str().unwrap().to_string();
            evaluate_launch_preflight(&LaunchPreflightRequest {
                repo_path: repo.clone(),
                checkout_path: Some(repo),
                target_branch: Some(branch.into()),
                candidate_files: vec![file.into()],
                isolate_worktree: isolate,
                ..Default::default()
            })
            .unwrap()
        }
    }

    /// Launching one worktree after another from a parent that commits as it goes. None of
    /// the earlier ones holds anything the next would not have, so none may refuse it,
    /// whatever files it is for.
    #[test]
    fn worktrees_with_nothing_of_their_own_do_not_refuse_an_isolated_launch() {
        let _devmap = crate::test_support::bind_real_devmap();
        let fan = FanOut::new();
        fan.lane("behind");
        let merged = fan.lane("merged");
        fan.commit(&merged, "src/callee.rs", "pub fn probe_callee(b: u8) {}");
        git(&fan.anchor, &["merge", "-q", "--ff-only", "merged"]);
        fan.lane("idle");
        fan.follow();
        for file in ["src/caller.rs", "src/callee.rs", ".gitignore"] {
            let next = fan.launch(true, "next", file);
            assert!(next.csr_graph_available, "{next:?}");
            assert!(next.ok, "{file}: {next:?}");
        }
        // A launch into the checkout itself is judged as before, and so is one onto a
        // branch that is there: it need not start from the parent's commit.
        assert!(!fan
            .launch(false, "next", "src/caller.rs")
            .semantic_hits
            .is_empty());
        assert!(!fan
            .launch(true, "behind", "src/caller.rs")
            .semantic_hits
            .is_empty());
    }

    /// Enough idle worktrees that their pairs alone fill the list of conflicts, which
    /// used to count as a scan cut short.
    #[test]
    fn many_idle_worktrees_do_not_cut_the_scan_of_an_isolated_launch() {
        let _devmap = crate::test_support::bind_real_devmap();
        let fan = FanOut::new();
        for at in 0..17 {
            fan.lane(&format!("idle-{at}"));
        }
        let next = fan.launch(true, "next", "src/caller.rs");
        assert!(next.ok, "{next:?}");
    }

    /// Work the next worktree would not have refuses it, committed or not.
    #[test]
    fn unmerged_and_uncommitted_work_still_refuses_an_isolated_launch() {
        let _devmap = crate::test_support::bind_real_devmap();
        let refused_by = |fan: &FanOut, lane: &str| {
            let next = fan.launch(true, "next", "src/caller.rs");
            assert!(next.blocked, "{next:?}");
            assert!(
                next.semantic_hits
                    .iter()
                    .any(|hit| hit.branch_b.as_deref() == Some(lane)),
                "{next:?}"
            );
        };
        let fan = FanOut::new();
        fan.lane("idle");
        let works = fan.follow();
        assert!(fan.launch(true, "next", "src/caller.rs").ok);
        // Not the file itself: one the graph binds it to.
        fan.write(&works, "src/callee.rs", "pub fn probe_callee(c: u8) {}");
        refused_by(&fan, "leased");
        fan.commit(&works, "src/callee.rs", "pub fn probe_callee(c: u8) {}");
        refused_by(&fan, "leased");
        git(&fan.anchor, &["merge", "-q", "--ff-only", "leased"]);
        assert!(fan.launch(true, "next", "src/caller.rs").ok);
        // A file Git does not know yet is work too.
        fan.write(&works, "src/new.rs", "pub fn fresh() {}");
        refused_by(&fan, "leased");
    }

    /// Time that runs out just before the semantic comparison leaves the launch undecided.
    #[test]
    fn a_semantic_check_out_of_time_degrades_the_verdict() {
        let _devmap = crate::test_support::bind_real_devmap();
        let fan = FanOut::new();
        let works = fan.follow();
        fan.write(&works, "src/callee.rs", "pub fn probe_callee(c: u8) {}");
        let repo = fan.anchor.to_str().unwrap().to_string();
        let judged = |deadline: Instant| {
            let mut scan = scan_parallel_agent_radar_internal(&repo, &[]).unwrap();
            scan.deadline = deadline;
            // Nothing before the comparison may notice the time, nor stand in for it.
            scan.worktrees.clear();
            scan.report.semantic_conflicts.clear();
            judge_launch(
                &LaunchPreflightRequest {
                    repo_path: repo.clone(),
                    candidate_files: vec!["src/caller.rs".into()],
                    isolate_worktree: true,
                    ..Default::default()
                },
                scan,
            )
            .unwrap()
        };
        let in_time = judged(Instant::now() + Duration::from_secs(600));
        assert!(!in_time.semantic_hits.is_empty(), "{in_time:?}");
        assert!(!in_time.degraded, "{in_time:?}");
        let late = judged(Instant::now());
        assert!(late.semantic_hits.is_empty(), "{late:?}");
        assert!(!late.ok && late.degraded && late.truncated, "{late:?}");
        assert!(
            late.scan_errors
                .iter()
                .any(|e| e.error.starts_with("semantic check skipped")),
            "{late:?}"
        );
    }

    /// The status of each worktree is read once for a launch, whatever asks for it.
    #[test]
    fn an_isolated_launch_reads_the_status_of_a_worktree_once() {
        let _devmap = crate::test_support::bind_real_devmap();
        let fan = FanOut::new();
        let idle = fan.lane("idle");
        // Makes the read a git process, which is counted.
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial)
            .set("GIT_CONFIG_GLOBAL", fan.lanes.join("no-config"));
        let reads = || {
            crate::engine::process::spawn_log::spawns_in(&idle)
                .iter()
                .filter(|args| args.iter().any(|arg| arg == "--untracked-files=normal"))
                .count()
        };
        let before = reads();
        let next = fan.launch(true, "next", "src/caller.rs");
        assert!(next.ok, "{next:?}");
        assert_eq!(reads() - before, 1);
    }

    /// Not knowing whether a worktree's commits are merged is not that they are.
    #[test]
    fn an_unanswered_question_about_a_worktree_keeps_it_in_the_preflight() {
        let _devmap = crate::test_support::bind_real_devmap();
        let fan = FanOut::new();
        fan.lane("behind");
        fan.commit(
            &fan.anchor,
            "src/caller.rs",
            "pub fn probe_caller() { probe_callee(2); }",
        );
        assert!(fan.launch(true, "next", "src/caller.rs").ok);
        let unanswered = crate::engine::process::with_forced_spawn_failure_of("merge-base", || {
            fan.launch(true, "next", "src/caller.rs")
        });
        assert!(!unanswered.semantic_hits.is_empty(), "{unanswered:?}");
    }

    /// A merge that could not be tried is no gap where one side holds all of the other.
    #[test]
    fn a_merge_that_was_not_tried_matters_only_between_diverged_worktrees() {
        let _devmap = crate::test_support::bind_real_devmap();
        let fan = FanOut::new();
        let launch = || {
            crate::engine::process::with_forced_spawn_failure_of("merge-tree", || {
                fan.launch(true, "next", "src/caller.rs")
            })
        };
        let behind = launch();
        assert!(behind.ok, "{behind:?}");
        let leased = fan.lanes.join("leased");
        fan.commit(&leased, "src/callee.rs", "pub fn probe_callee(d: u8) {}");
        let diverged = launch();
        assert!(!diverged.scan_errors.is_empty(), "{diverged:?}");
    }

    #[test]
    fn a_body_only_edit_to_a_called_function_is_not_a_semantic_conflict() {
        let anchor_dir = seed_clean_indexed_anchor_with_csr();
        let anchor = anchor_dir.path();
        let wt_parent = tempfile::tempdir().unwrap();
        let caller = wt_parent.path().join("body-caller");
        let callee = wt_parent.path().join("body-callee");
        for (wt, branch) in [(&caller, "body/caller"), (&callee, "body/callee")] {
            git(
                anchor,
                &["worktree", "add", "-b", branch, wt.to_str().unwrap()],
            );
            crate::test_support::trust_repo(wt);
        }
        fs::write(
            caller.join("src/caller.rs"),
            "pub fn probe_caller() { probe_callee(); probe_callee(); }\n",
        )
        .unwrap();
        let links = |callee_src: &str| {
            fs::write(callee.join("src/callee.rs"), callee_src).unwrap();
            let radar = scan_parallel_agent_radar(anchor.to_str().unwrap()).unwrap();
            assert!(radar.csr_graph_available, "{radar:?}");
            radar
                .semantic_conflicts
                .iter()
                .map(|c| c.caller_callee_linked_nodes)
                .sum::<usize>()
        };

        assert_eq!(links("pub fn probe_callee() { let _ = 1; }\n"), 0);
        for changed in [
            "pub fn probe_callee(x: u8) { let _ = x; }\n",
            "fn probe_callee() {}\n",
            "// moved down\n\npub fn probe_callee() -> u8 {\n    1\n}\n",
            "pub fn renamed() {}\n",
        ] {
            assert!(links(changed) >= 1, "missed {changed:?}");
        }

        // A committed body-only edit reads the same as an uncommitted one.
        fs::write(
            callee.join("src/callee.rs"),
            "pub fn probe_callee() { let _ = 2; }\n",
        )
        .unwrap();
        git(
            &callee,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qam",
                "body",
            ],
        );
        assert_eq!(links("pub fn probe_callee() { let _ = 3; }\n"), 0);
    }

    #[test]
    fn a_radar_scan_builds_the_anchor_lookup_once_and_only_for_a_change() {
        let anchor_dir = seed_clean_indexed_anchor_with_csr();
        let anchor = anchor_dir.path();
        let wt_parent = tempfile::tempdir().unwrap();
        let lanes: Vec<PathBuf> = (0..3)
            .map(|n| {
                let wt = wt_parent.path().join(format!("shared-{n}"));
                let branch = format!("shared/{n}");
                git(
                    anchor,
                    &["worktree", "add", "-b", &branch, wt.to_str().unwrap()],
                );
                crate::test_support::trust_repo(&wt);
                wt
            })
            .collect();
        let scan = || {
            CSR_LOOKUPS_BUILT.with(|built| built.set(0));
            let radar = scan_parallel_agent_radar(anchor.to_str().unwrap()).unwrap();
            assert_eq!(radar.worktrees_scanned, 4, "{radar:?}");
            assert!(radar.csr_graph_available, "{radar:?}");
            let conflicts = radar.semantic_conflicts.len();
            (CSR_LOOKUPS_BUILT.with(std::cell::Cell::get), conflicts)
        };
        assert_eq!(scan(), (0, 0), "every worktree is clean");

        fs::write(
            lanes[0].join("src/caller.rs"),
            "pub fn probe_caller() { probe_callee(1); }\n",
        )
        .unwrap();
        for lane in &lanes[1..] {
            fs::write(
                lane.join("src/callee.rs"),
                "pub fn probe_callee(x: u8) {}\n",
            )
            .unwrap();
        }
        assert_eq!(scan(), (1, 3), "one lookup serves three changed lanes");
    }

    #[test]
    fn a_lane_with_unknown_declarations_still_conflicts_with_its_callers() {
        let anchor_dir = seed_clean_indexed_anchor_with_csr();
        let (csr, _) = open_worktree_or_anchor_csr(anchor_dir.path()).expect("graph");
        let (caller, callee) = (0..csr.node_count() as u32)
            .find_map(|node| Some((node, *csr.outgoing_edges(node).first()?)))
            .expect("one call edge");
        let only = |node: u32| {
            let mut nodes = RoaringBitmap::new();
            nodes.insert(node);
            nodes
        };
        let overlays = [
            ("/a".to_string(), None, only(caller)),
            ("/b".to_string(), None, only(callee)),
        ];
        let mut signature_changed = HashMap::new();
        let count = |changed: &HashMap<String, RoaringBitmap>| {
            compute_semantic_conflicts(&overlays, changed, &csr).len()
        };
        assert_eq!(count(&signature_changed), 1, "unknown must be flagged");
        signature_changed.insert("/b".to_string(), RoaringBitmap::new());
        assert_eq!(count(&signature_changed), 0, "body-only edit was flagged");
        signature_changed.insert("/b".to_string(), only(callee));
        assert_eq!(count(&signature_changed), 1, "changed declaration missed");
    }

    #[test]
    fn radar_is_strictly_read_only_and_detects_live_1hop_csr_without_writing_overlays() {
        // 1. Plain repository that has never initialized `.devmap`: `scan_parallel_agent_radar`
        //    must NEVER touch `.git/info/exclude` or create `.devmap`!
        let plain_dir = tempfile::tempdir().unwrap();
        let plain = plain_dir.path();
        git(plain, &["init", "-q", "-b", "main"]);
        fs::write(plain.join("hello.rs"), "pub fn hi() {}\n").unwrap();
        git(plain, &["add", "hello.rs"]);
        git(
            plain,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        crate::test_support::trust_repo(plain);

        let exclude_path = plain.join(".git/info/exclude");
        let exclude_before = fs::read(&exclude_path).unwrap_or_default();
        let plain_radar = scan_parallel_agent_radar(plain.to_str().unwrap()).unwrap();
        assert_eq!(plain_radar.worktrees_scanned, 1);
        assert!(
            !plain.join(".devmap").exists() && !plain.join(".devcouncil").exists(),
            "read-only radar must not create .devmap/.devcouncil directories"
        );
        let exclude_after = fs::read(&exclude_path).unwrap_or_default();
        assert_eq!(
            exclude_before, exclude_after,
            "read-only radar must not mutate .git/info/exclude"
        );

        // 2. Indexed anchor + stacked worktree with uncommitted edits and NO prior
        //    `sync_worktree_overlay` call: radar must compute live `dirty_nodes` in memory
        //    and detect 1-hop caller/callee collisions WITHOUT creating `delta.sqlite`!
        let anchor_dir = seed_clean_indexed_anchor_with_csr();
        let anchor = anchor_dir.path();

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_a = wt_parent.path().join("ro-caller");
        let wt_b = wt_parent.path().join("ro-callee");
        git(
            anchor,
            &["worktree", "add", "-b", "ro/caller", wt_a.to_str().unwrap()],
        );
        git(
            anchor,
            &["worktree", "add", "-b", "ro/callee", wt_b.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&wt_a);
        crate::test_support::trust_repo(&wt_b);
        provision_worktree_devmap_zero_copy(anchor, &wt_a).unwrap();
        // Leave `wt_b` completely unprovisioned (no `.devmap` directory at all) to also
        // exercise `anchor` resolution in `compute_worktree_dirty_nodes_with`.

        fs::write(
            wt_a.join("src/caller.rs"),
            "pub fn probe_caller() { probe_callee(99); }\n",
        )
        .unwrap();
        fs::write(
            wt_b.join("src/callee.rs"),
            "pub fn probe_callee(x: i32) {}\n",
        )
        .unwrap();

        let radar = scan_parallel_agent_radar(anchor.to_str().unwrap()).unwrap();
        assert!(
            !devmap_extract::paths::stack_delta_path(&wt_a).exists()
                && !wt_b.join(".devmap").exists()
                && !wt_b.join(".devcouncil").exists(),
            "read-only radar must not materialize delta.sqlite or .devmap onto disk"
        );
        assert!(
            radar
                .semantic_conflicts
                .iter()
                .any(|c| c.relation == "caller_callee_1hop" && c.caller_callee_linked_nodes >= 1),
            "expected in-memory 1-hop caller/callee collision without delta.sqlite on disk, got: {radar:?}"
        );
    }

    #[test]
    fn claim_paths_are_repo_relative_and_never_absolute_or_drive_qualified() {
        for bad in [
            "/etc/passwd",
            "\\etc\\passwd",
            "  /etc/passwd",
            "C:/x",
            "c:x",
            "C:\\x",
            "//server/share/x",
        ] {
            assert!(
                sanitize_claim_paths(&[bad.to_string()], "files").is_err(),
                "{bad:?} must be refused, not rewritten to a relative path"
            );
        }
        assert_eq!(
            sanitize_claim_paths(&["./src//a.rs".into(), "dir/a:b".into()], "files").unwrap(),
            vec!["dir/a:b".to_string(), "src/a.rs".to_string()]
        );
    }

    #[test]
    fn claim_paths_normalize_dot_slash_and_duplicate_slashes_and_reject_parent_traversal() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        git(repo, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(repo);
        let repo_str = repo.to_str().unwrap();

        assert!(
            register_or_update_lane_with_conflicts(
                repo_str,
                "bad-agent",
                "feat/bad",
                None,
                &[],
                &["../secret.rs".into()],
                &[],
            )
            .is_err(),
            "parent traversal in claimed_files must be rejected"
        );

        register_or_update_lane_with_conflicts(
            repo_str,
            "agent-1",
            "feat/1",
            None,
            &["./packages//auth/".into()],
            &["./src/auth/jwt.rs".into()],
            &["auth::verify".into()],
        )
        .unwrap();

        let (claim2, conflicts) = register_or_update_lane_with_conflicts(
            repo_str,
            "agent-2",
            "feat/2",
            None,
            &[],
            &["src//auth//jwt.rs".into()],
            &["auth::verify".into()],
        )
        .unwrap();
        assert_eq!(claim2.claimed_files, vec!["src/auth/jwt.rs"]);
        assert_eq!(
            conflicts.len(),
            1,
            "normalized path claims must overlap: {conflicts:?}"
        );
        assert_eq!(conflicts[0].overlapping_files, vec!["src/auth/jwt.rs"]);
        assert_eq!(conflicts[0].overlapping_symbols, vec!["auth::verify"]);
    }

    #[cfg(unix)]
    #[test]
    fn sanitize_claim_paths_canonicalizes_intra_worktree_symlinks_and_rejects_escapes() {
        let outer = tempfile::tempdir().unwrap();
        let repo = outer.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(&repo);
        std::fs::write(repo.join("src/target.rs"), "pub fn x() {}\n").unwrap();
        std::os::unix::fs::symlink(repo.join("src/target.rs"), repo.join("alias.rs")).unwrap();

        let outside = outer.path().join("secret.rs");
        std::fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, repo.join("escape.rs")).unwrap();
        std::os::unix::fs::symlink("../missing-outside.rs", repo.join("dangling_escape.rs"))
            .unwrap();

        let repo_str = repo.to_str().unwrap();
        let (c1, _) = register_or_update_lane_with_conflicts(
            repo_str,
            "agent-1",
            "feat/1",
            None,
            &[],
            &["alias.rs".into()],
            &[],
        )
        .unwrap();
        assert_eq!(c1.claimed_files, vec!["src/target.rs"]);

        let (_c2, conflicts) = register_or_update_lane_with_conflicts(
            repo_str,
            "agent-2",
            "feat/2",
            None,
            &[],
            &["src/target.rs".into()],
            &[],
        )
        .unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].overlapping_files, vec!["src/target.rs"]);

        for bad in ["escape.rs", "dangling_escape.rs"] {
            assert!(
                register_or_update_lane_with_conflicts(
                    repo_str,
                    "agent-bad",
                    "feat/bad",
                    None,
                    &[],
                    &[bad.into()],
                    &[],
                )
                .is_err(),
                "{bad} must fail closed"
            );
        }
    }

    #[test]
    fn radar_counts_a_worktree_whose_scan_failed_as_unscanned_and_says_why() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path();
        crate::test_support::trust_repo(anchor);
        let _csr = crate::codeintel::open_repo_csr_graph(anchor.to_str().unwrap()).unwrap();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt = wt_parent.path().join("broken-overlay");
        git(
            anchor,
            &[
                "worktree",
                "add",
                "-b",
                "radar/broken",
                wt.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&wt);
        // Dirty, so the listing carries `dirty_files: Some(_)` -- the old code's
        // reason to count a failed scan as done.
        fs::write(wt.join("dirty.txt"), "x").unwrap();
        let lease_path = devmap_extract::paths::stack_lease_path(&wt);
        fs::create_dir_all(lease_path.parent().unwrap()).unwrap();
        fs::write(&lease_path, b"{ not json").unwrap();

        let radar = scan_parallel_agent_radar(anchor.to_str().unwrap()).unwrap();
        let wt_canon = crate::engine::process::canonicalize_plain(&wt).unwrap();
        let failed = radar
            .scan_errors
            .iter()
            .find(|e| {
                crate::engine::process::canonicalize_plain(Path::new(&e.worktree))
                    .ok()
                    .as_deref()
                    == Some(wt_canon.as_path())
            })
            .unwrap_or_else(|| panic!("scan failure must be surfaced: {radar:?}"));
        assert!(!failed.error.is_empty());
        assert!(radar.worktrees_unscanned >= 1, "{radar:?}");
    }

    /// Both planning tools say that they only read. Taking a sibling checkout's
    /// older ledger rows into the repository's own ledger is a write, and one of
    /// them used to do it on the way to finding the code map.
    #[test]
    fn planning_a_launch_or_a_wave_creates_no_ledger() {
        use crate::engine::process::canonicalize_plain;
        use crate::ledger::{append, ledger_path, ActorKind, Draft, Outcome};
        let repo_dir = crate::test_support::git_repo();
        let root = canonicalize_plain(repo_dir.path()).unwrap();
        crate::test_support::write(&root, "a.txt", "a\n");
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "base"]);
        let lanes = tempfile::tempdir().unwrap();
        let lane = canonicalize_plain(lanes.path()).unwrap().join("lane");
        let lane_path = lane.to_str().unwrap().to_string();
        git(&root, &["worktree", "add", "-q", "-b", "lane", &lane_path]);
        crate::test_support::trust_repo(&lane);
        append(Draft {
            repo_path: lane_path.clone(),
            worktree_path: Some(lane_path),
            action: "git.commit".to_string(),
            object: Some("older row of the lane's own".to_string()),
            actor_kind: Some(ActorKind::Human),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("the lane's own ledger");
        let repo = root.to_str().unwrap().to_string();
        assert!(!ledger_path(&repo).exists());

        plan_wave_batch(&WaveBatchPlanRequest {
            repo_path: repo.clone(),
            max_batch_size: 2,
            candidates: Vec::new(),
        })
        .expect("a plan");
        assert!(
            !ledger_path(&repo).exists(),
            "planning a wave wrote a ledger"
        );

        let cache = tempfile::tempdir().unwrap();
        crate::preflight_policy::LaunchCoordinator::with_cache_dir(
            root.clone(),
            cache.path().to_path_buf(),
        )
        .evaluate_launch(crate::preflight_policy::LaunchGateRequest {
            preflight: LaunchPreflightRequest {
                repo_path: repo.clone(),
                candidate_files: vec!["a.txt".into()],
                isolate_worktree: true,
                ..Default::default()
            },
            task_id: Some("TASK-1".into()),
            ..Default::default()
        })
        .expect("a verdict");
        assert!(
            !ledger_path(&repo).exists(),
            "checking a launch wrote a ledger"
        );
    }

    /// A worktree whose folder was deleted holds nothing to collide with. A locked
    /// one may be on a volume that is not mounted, so it stays an unknown.
    #[test]
    fn a_worktree_whose_folder_is_gone_is_absent_and_a_locked_one_is_unscanned() {
        let repo_dir = crate::test_support::git_repo();
        let root = repo_dir.path().canonicalize().unwrap();
        crate::test_support::write(&root, "a.txt", "a\n");
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "base"]);
        let lanes = tempfile::tempdir().unwrap();
        let gone = lanes.path().join("gone");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "gone",
                gone.to_str().unwrap(),
            ],
        );
        fs::remove_dir_all(&gone).unwrap();
        let launch = || {
            evaluate_launch_preflight(&LaunchPreflightRequest {
                repo_path: root.to_str().unwrap().into(),
                target_branch: Some("next".into()),
                candidate_files: vec!["a.txt".into()],
                isolate_worktree: true,
                ..Default::default()
            })
            .unwrap()
        };

        let absent = launch();
        assert_eq!(absent.worktrees_unscanned, 0, "{absent:?}");
        assert!(absent.scan_errors.is_empty(), "{absent:?}");
        assert!(absent.ok && !absent.degraded, "{absent:?}");

        git(&root, &["worktree", "lock", gone.to_str().unwrap()]);
        let locked = launch();
        assert_eq!(locked.worktrees_unscanned, 1, "{locked:?}");
        assert!(!locked.ok && locked.degraded, "{locked:?}");
    }

    fn listed_worktree_with_dirty_files(
    ) -> (tempfile::TempDir, tempfile::TempDir, Vec<WorktreeInfo>) {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path();
        crate::test_support::trust_repo(anchor);
        let wt_parent = tempfile::tempdir().unwrap();
        let wt = wt_parent.path().join("scan-seam");
        git(
            anchor,
            &["worktree", "add", "-b", "radar/seam", wt.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&wt);
        fs::write(wt.join("dirty.txt"), "x").unwrap();
        let listed = list_worktrees(anchor.to_str().unwrap()).unwrap();
        (anchor_dir, wt_parent, listed)
    }

    #[test]
    fn scan_tally_never_counts_an_errored_scan_as_scanned_even_with_a_dirty_count() {
        let (_a, _p, listed) = listed_worktree_with_dirty_files();
        let scan_seam: Vec<&WorktreeInfo> =
            listed.iter().filter(|w| w.name == "scan-seam").collect();
        assert_eq!(scan_seam.len(), 1);
        assert!(
            scan_seam[0].dirty_files.is_some(),
            "premise: listing counted dirty files"
        );

        let tally = scan_worktree_overlays(&scan_seam, |_| Err(CommandError::from("boom")));
        assert_eq!(tally.scanned, 0);
        assert_eq!(tally.unscanned, 1);
        assert_eq!(tally.errors.len(), 1);
        assert!(tally.errors[0].error.contains("boom"));
    }

    #[test]
    fn scan_tally_carries_a_truncated_worktree_scan_into_the_radar_flag() {
        let (_a, _p, listed) = listed_worktree_with_dirty_files();
        let scan_seam: Vec<&WorktreeInfo> =
            listed.iter().filter(|w| w.name == "scan-seam").collect();
        let tally = scan_worktree_overlays(&scan_seam, |_| {
            Ok(DirtyNodeScan {
                truncated: true,
                ..DirtyNodeScan::default()
            })
        });
        assert_eq!(tally.scanned, 1);
        assert!(tally.truncated);
        let tally = scan_worktree_overlays(&scan_seam, |_| Ok(DirtyNodeScan::default()));
        assert!(!tally.truncated);
    }

    #[test]
    fn test_threaded_messages_and_inbox_lifecycle_with_vespin_asks() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());

        // 1. Post a structured ask (decide) under thread "db-migration"
        let ask_body = serde_json::json!({
            "ask_type": "decide",
            "question": "Use SQLite or JSON?",
            "options": ["SQLite", "JSON"]
        })
        .to_string();

        let m1 = post_thread_message(
            anchor,
            MessageOrigin::Agent,
            "claude-worker-1",
            Some("orchestrator"),
            Some("db-migration"),
            "ask",
            &ask_body,
            Some("feat/migration"),
        )
        .unwrap();
        assert_eq!(m1.seq, 1);
        assert_eq!(m1.thread_key.as_deref(), Some("db-migration"));

        // 2. Read thread messages
        let thread_page = read_thread_messages(anchor, Some("db-migration"), None, 0).unwrap();
        assert_eq!(thread_page.messages.len(), 1);
        assert_eq!(
            thread_page.messages[0].thread_key.as_deref(),
            Some("db-migration")
        );

        // 3. List inbox threads: verify status is open and ask_type is decide
        let threads_open = list_inbox_threads(anchor, None, Some("open")).unwrap();
        assert_eq!(threads_open.len(), 1);
        assert_eq!(threads_open[0].thread_key, "db-migration");
        assert_eq!(threads_open[0].status, "open");
        assert_eq!(threads_open[0].ask_type.as_deref(), Some("decide"));
        assert_eq!(threads_open[0].title, "Use SQLite or JSON?");
        assert_eq!(threads_open[0].messages.len(), 1);

        // 4. Answer the ask
        let m2 = answer_ask(
            anchor,
            MessageOrigin::Person,
            "human-dev",
            "db-migration",
            "Selected option: SQLite",
        )
        .unwrap();
        assert_eq!(m2.seq, 2);
        assert_eq!(m2.kind, "reply");
        assert_eq!(m2.thread_key.as_deref(), Some("db-migration"));

        // Verify thread status transitioned to answered
        let threads_answered = list_inbox_threads(anchor, None, Some("answered")).unwrap();
        assert_eq!(threads_answered.len(), 1);
        assert_eq!(threads_answered[0].status, "answered");
        assert_eq!(threads_answered[0].messages.len(), 2);

        // Filter open threads: should be 0 now
        let threads_open_now = list_inbox_threads(anchor, None, Some("open")).unwrap();
        assert_eq!(threads_open_now.len(), 0);

        // 5. Post another ask in a separate thread and withdraw it
        let ask2_body = serde_json::json!({
            "ask_type": "do",
            "question": "Run manual database seed",
            "steps": ["Create test tables", "Seed admin user"]
        })
        .to_string();

        let m3 = post_thread_message(
            anchor,
            MessageOrigin::Agent,
            "claude-worker-2",
            None,
            Some("db-seed"),
            "ask",
            &ask2_body,
            None,
        )
        .unwrap();
        assert_eq!(m3.seq, 3);

        let m4 = withdraw_ask(
            anchor,
            MessageOrigin::Agent,
            "claude-worker-2",
            "db-seed",
            "Resolved automatically via migration script",
        )
        .unwrap();
        assert_eq!(m4.seq, 4);
        assert_eq!(m4.kind, "withdraw");

        // Verify thread status is withdrawn
        let threads_withdrawn = list_inbox_threads(anchor, None, Some("withdrawn")).unwrap();
        assert_eq!(threads_withdrawn.len(), 1);
        assert_eq!(threads_withdrawn[0].thread_key, "db-seed");
        assert_eq!(threads_withdrawn[0].status, "withdrawn");

        // Verify total threads in "all"
        let all_threads = list_inbox_threads(anchor, None, None).unwrap();
        assert_eq!(all_threads.len(), 2);
    }

    #[test]
    fn test_inbox_threads_multibyte_utf8_truncation_without_panic() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());

        // 1. Emoji 🚀 (4 bytes: 55..59)
        let body_emoji = format!(
            "{}🚀{}",
            "A".repeat(55),
            "tail_exceeding_sixty_characters_limit"
        );
        post_thread_message(
            anchor,
            MessageOrigin::Agent,
            "agent-1",
            None,
            Some("t-emoji"),
            "note",
            &body_emoji,
            None,
        )
        .unwrap();

        // 2. CJK character 中 (3 bytes: 56..59)
        let body_cjk = format!(
            "{}中{}",
            "B".repeat(56),
            "tail_exceeding_sixty_characters_limit"
        );
        post_thread_message(
            anchor,
            MessageOrigin::Agent,
            "agent-2",
            None,
            Some("t-cjk"),
            "note",
            &body_cjk,
            None,
        )
        .unwrap();

        // 3. Accented character é (2 bytes: 56..58)
        let body_accent = format!(
            "{}é{}",
            "C".repeat(56),
            "tail_exceeding_sixty_characters_limit"
        );
        post_thread_message(
            anchor,
            MessageOrigin::Agent,
            "agent-3",
            None,
            Some("t-accent"),
            "note",
            &body_accent,
            None,
        )
        .unwrap();

        // 4. Boundary cases: 60 chars and 61 chars
        let body_60 = "D".repeat(60);
        post_thread_message(
            anchor,
            MessageOrigin::Agent,
            "agent-4",
            None,
            Some("t-60"),
            "note",
            &body_60,
            None,
        )
        .unwrap();

        let body_61 = "E".repeat(61);
        post_thread_message(
            anchor,
            MessageOrigin::Agent,
            "agent-5",
            None,
            Some("t-61"),
            "note",
            &body_61,
            None,
        )
        .unwrap();

        let threads =
            list_inbox_threads(anchor, None, None).expect("must not panic on multi-byte UTF-8");
        assert_eq!(threads.len(), 5);

        let t_emoji = threads.iter().find(|t| t.thread_key == "t-emoji").unwrap();
        assert!(t_emoji.title.ends_with('…'));
        assert_eq!(t_emoji.title.chars().count(), 58);
        assert!(t_emoji.title.contains('🚀'));

        let t_cjk = threads.iter().find(|t| t.thread_key == "t-cjk").unwrap();
        assert!(t_cjk.title.ends_with('…'));
        assert_eq!(t_cjk.title.chars().count(), 58);
        assert!(t_cjk.title.contains('中'));

        let t_accent = threads.iter().find(|t| t.thread_key == "t-accent").unwrap();
        assert!(t_accent.title.ends_with('…'));
        assert_eq!(t_accent.title.chars().count(), 58);
        assert!(t_accent.title.contains('é'));

        let t_60 = threads.iter().find(|t| t.thread_key == "t-60").unwrap();
        assert_eq!(t_60.title, "D".repeat(60));

        let t_61 = threads.iter().find(|t| t.thread_key == "t-61").unwrap();
        assert_eq!(t_61.title, format!("{}…", "E".repeat(57)));
        assert_eq!(t_61.title.chars().count(), 58);
    }

    #[test]
    fn a_peer_may_describe_itself_as_a_developer_but_never_as_the_steward() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let peer = |role: &str| PeerUpsert {
            provider: "claude".into(),
            surface: "terminal".into(),
            provider_session_id: Some("0f0e0d0c-0b0a-4909-8807-060504030201".into()),
            worktree_path: anchor.into(),
            role: Some(role.into()),
            ..Default::default()
        };
        let registered = upsert_peer(anchor, peer("developer")).unwrap();
        assert_eq!(registered.role.as_deref(), Some("developer"));
        for reserved in ["system-steward", "Manvi-Steward:worker"] {
            assert!(
                upsert_peer(anchor, peer(reserved)).is_err(),
                "role {reserved} must be refused"
            );
        }
        // The sender identity itself still may not be a person's name.
        assert!(require_agent_sender("developer").is_err());
    }

    #[test]
    fn peer_registry_reconciles_antigravity_presence_flock_and_resumable_transcripts() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());

        let agy_home = tempfile::tempdir().unwrap();
        let presence_dir = agy_home.path().join("presence");
        fs::create_dir_all(&presence_dir).unwrap();

        let conv_live = "11111111-2222-4333-8444-555555555555";
        let conv_stale = "66666666-7777-4888-9999-aaaaaaaaaaaa";

        let live_lock_path = presence_dir.join(format!("{conv_live}.lock"));
        let stale_lock_path = presence_dir.join(format!("{conv_stale}.lock"));
        let live_lock_file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&live_lock_path)
            .unwrap();
        // Leave stale_lock_path on disk unlocked (exact Antigravity post-exit behavior).
        fs::write(&stale_lock_path, b"").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let rc =
                unsafe { libc::flock(live_lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            assert_eq!(rc, 0, "test holds active flock on conv_live");
        }

        let homes = vec![agy_home.path().to_path_buf()];
        // Antigravity's presence is read from a held `flock`, which only unix
        // has: elsewhere no presence is ever claimed, so a held lock reads as
        // no session rather than as a guess.
        assert_eq!(
            is_antigravity_presence_locked(&homes, conv_live),
            cfg!(unix),
            "a held presence lock is seen on unix only"
        );
        assert!(
            !is_antigravity_presence_locked(&homes, conv_stale),
            "unlocked 0-byte presence file must not report live"
        );

        let p1 = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "antigravity".into(),
                surface: "ide".into(),
                provider_session_id: Some(conv_live.into()),
                run_id: Some("run-agy-1".into()),
                worktree_path: anchor.into(),
                branch: Some("main".into()),
                role: Some("planner".into()),
                turn_state: Some("idle".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p1.provider, "agy");
        assert_eq!(p1.peer_id, format!("agy:{conv_live}"));
        assert_eq!(
            peer_session_id_for_run(anchor, "run-agy-1").as_deref(),
            Some(conv_live)
        );

        upsert_peer(
            anchor,
            PeerUpsert {
                provider: "agy".into(),
                surface: "terminal".into(),
                provider_session_id: Some(conv_stale.into()),
                worktree_path: anchor.into(),
                branch: Some("feat/stale".into()),
                turn_state: Some("idle".into()),
                ..Default::default()
            },
        )
        .unwrap();

        let reconciled = list_reconciled_peers_with(
            anchor,
            &homes,
            &|_pid, _birth| crate::workbench::process_birth::Liveness::Gone,
            &|_prov, sid| sid == conv_stale,
        )
        .unwrap();

        let r_live = reconciled
            .iter()
            .find(|p| p.record.provider_session_id.as_deref() == Some(conv_live))
            .expect("conv_live peer");
        assert_eq!(r_live.liveness, if cfg!(unix) { "live" } else { "exited" });

        let r_stale = reconciled
            .iter()
            .find(|p| p.record.provider_session_id.as_deref() == Some(conv_stale))
            .expect("conv_stale peer");
        assert_eq!(r_stale.liveness, "resumable");
        assert_eq!(r_stale.record.turn_state, "exited");

        drop(live_lock_file);
        // A child another test has just forked keeps the lock until its exec.
        assert!(crate::test_support::wait_until(
            Duration::from_secs(10),
            || !is_antigravity_presence_locked(&homes, conv_live)
        ));
        let reconciled_after_exit = list_reconciled_peers_with(
            anchor,
            &homes,
            &|_pid, _birth| crate::workbench::process_birth::Liveness::Gone,
            &|_prov, _sid| false,
        )
        .unwrap();
        let r_exited = reconciled_after_exit
            .iter()
            .find(|p| p.record.provider_session_id.as_deref() == Some(conv_live))
            .unwrap();
        assert_eq!(r_exited.liveness, "exited");
    }

    /// Registers an Antigravity IDE conversation whose record carries the IDE's pid, the shape
    /// every conversation of one IDE window has.
    fn ide_conversation(anchor: &str, sid: &str) {
        upsert_peer(
            anchor,
            PeerUpsert {
                provider: "agy".into(),
                surface: "ide".into(),
                provider_session_id: Some(sid.into()),
                worktree_path: anchor.into(),
                pid: Some(40908),
                proc_start_ns: Some(1),
                turn_state: Some("idle".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }

    /// Rewrites the record of `sid` as last updated `age_ms` ago, after every registration: a
    /// peer write prunes old records that are provably dead.
    fn age_conversation(anchor: &str, sid: &str, age_ms: u64) {
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        let path = lanes_dir.join(PEERS_FILE);
        let mut state: PeersState = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        for peer in &mut state.peers {
            if peer.provider_session_id.as_deref() == Some(sid) {
                peer.updated_at_ms = now_epoch_ms() - age_ms;
            }
        }
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    }

    fn reconcile_with_live_pid(anchor: &str, homes: &[PathBuf]) -> Vec<ReconciledPeer> {
        list_reconciled_peers_with(
            anchor,
            homes,
            &|_pid, _birth| crate::workbench::process_birth::Liveness::Alive,
            &|_prov, _sid| false,
        )
        .unwrap()
    }

    #[test]
    fn an_ide_conversation_sharing_the_live_ide_pid_is_dormant_unless_locked_or_recent() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let agy_home = tempfile::tempdir().unwrap();
        let presence_dir = agy_home.path().join("presence");
        fs::create_dir_all(&presence_dir).unwrap();
        let (stale, recent, locked) = (
            "aaaaaaaa-1111-4222-8333-444444444441",
            "aaaaaaaa-1111-4222-8333-444444444442",
            "aaaaaaaa-1111-4222-8333-444444444443",
        );
        let fifty_hours = 50 * 60 * 60 * 1000;
        for sid in [stale, recent, locked] {
            ide_conversation(anchor, sid);
        }
        age_conversation(anchor, stale, fifty_hours);
        age_conversation(anchor, recent, 10 * 60 * 1000);
        age_conversation(anchor, locked, fifty_hours);
        let lock_file = fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(presence_dir.join(format!("{locked}.lock")))
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            assert_eq!(
                unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
                0
            );
        }

        let peers = reconcile_with_live_pid(anchor, &[agy_home.path().to_path_buf()]);
        let liveness = |sid: &str| {
            peers
                .iter()
                .find(|p| p.record.provider_session_id.as_deref() == Some(sid))
                .map(|p| p.liveness.clone())
                .unwrap_or_default()
        };
        assert_eq!(liveness(stale), "dormant", "{peers:?}");
        assert_eq!(liveness(recent), "live", "{peers:?}");
        assert_eq!(
            liveness(locked),
            if cfg!(unix) { "live" } else { "dormant" },
            "its own presence lock keeps a conversation live: {peers:?}"
        );
        let dormant = peers
            .iter()
            .find(|p| p.record.provider_session_id.as_deref() == Some(stale))
            .unwrap();
        assert!(
            dormant
                .liveness_reason
                .as_deref()
                .is_some_and(|r| r.contains("next human turn")),
            "{dormant:?}"
        );
        drop(lock_file);
    }

    #[test]
    fn a_terminal_agy_session_with_a_live_pid_is_not_made_dormant_by_age() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let sid = "aaaaaaaa-1111-4222-8333-444444444450";
        upsert_peer(
            anchor,
            PeerUpsert {
                provider: "agy".into(),
                surface: "terminal".into(),
                provider_session_id: Some(sid.into()),
                worktree_path: anchor.into(),
                pid: Some(40909),
                proc_start_ns: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        let path = lanes_dir.join(PEERS_FILE);
        let mut state: PeersState = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        state.peers[0].updated_at_ms = now_epoch_ms() - 50 * 60 * 60 * 1000;
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        let peers = reconcile_with_live_pid(anchor, &[]);
        assert_eq!(peers[0].liveness, "live", "{peers:?}");
    }

    #[test]
    fn a_selector_prefers_a_live_peer_to_dormant_ones_and_never_fans_out_to_them() {
        let list = vec![
            reconciled("agy:live", "agy", "live", None),
            reconciled("agy:dormant-1", "agy", "dormant", None),
            reconciled("agy:dormant-2", "agy", "dormant", None),
        ];
        let single = resolve_target_from_list(&list, "agy").expect("the live peer wins");
        assert_eq!(single.record.peer_id, "agy:live");
        let fanned = resolve_provider_class(&list, "provider:agy", "claude:x").unwrap();
        assert_eq!(
            fanned
                .iter()
                .map(|p| p.record.peer_id.as_str())
                .collect::<Vec<_>>(),
            vec!["agy:live"]
        );

        let only_dormant = &list[1..];
        assert!(
            matches!(
                resolve_target_from_list(only_dormant, "agy"),
                Err(PeerResolutionError::AmbiguousPeer { .. })
            ),
            "several dormant matches stay ambiguous"
        );
        assert_eq!(
            resolve_target_from_list(&only_dormant[..1], "agy")
                .expect("a lone dormant peer is still reachable")
                .record
                .peer_id,
            "agy:dormant-1"
        );
        assert!(matches!(
            resolve_provider_class(only_dormant, "provider:agy", "claude:x"),
            Err(PeerResolutionError::NoLiveProviderPeers { .. })
        ));
    }

    /// The lock that serializes two runs of one hook is held against a second
    /// taker until it is dropped, on every platform. Off unix it was a no-op
    /// that returned at once, so two registrations of the worktree hook raced
    /// and one died on "a branch named ... already exists".
    #[test]
    fn an_exclusive_file_lock_is_held_against_a_second_taker_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let lock = dir.path().join("nested").join("one.lock");
        let held = exclusive_file_lock(&lock, std::time::Duration::from_secs(5), "test").unwrap();
        let refused = exclusive_file_lock(&lock, std::time::Duration::from_millis(60), "test");
        let message = refused.err().expect("a second taker waits and times out");
        assert!(
            message.message().contains("timed out"),
            "{}",
            message.message()
        );
        drop(held);
        exclusive_file_lock(&lock, std::time::Duration::from_secs(5), "test")
            .expect("free once dropped");
    }

    #[test]
    fn resolve_target_from_list_fails_closed_on_ambiguous_provider_or_branch() {
        let sid_a = "aaaaaaaa-1111-4222-8333-444444444444";
        let sid_b = "bbbbbbbb-1111-4222-8333-444444444444";
        let peers = vec![
            ReconciledPeer {
                record: PeerRecord {
                    peer_id: format!("claude:{sid_a}"),
                    provider: "claude".into(),
                    surface: "terminal".into(),
                    provider_session_id: Some(sid_a.into()),
                    terminal_session_id: Some("term-1".into()),
                    run_id: None,
                    worktree_path: "/repo/wt-a".into(),
                    branch: Some("main".into()),
                    role: Some("reviewer".into()),
                    turn_state: "idle".into(),
                    end_reason: None,
                    auto_wake: false,
                    pid: Some(101),
                    proc_identity: None,
                    proc_start_ns: Some(1000),
                    transcript_path: None,
                    skills: Vec::new(),
                    status_note: None,
                    updated_at_ms: 10,
                    capabilities: None,
                    model: None,
                    availability: None,
                    current_task_id: None,
                    current_task_summary: None,
                    workspace_paths: Vec::new(),
                    artifact_dir: None,
                    callsign: None,
                    job_id: None,
                    former_ids: Vec::new(),
                },
                liveness: "live".into(),
                liveness_reason: None,
                seen: None,
            },
            ReconciledPeer {
                record: PeerRecord {
                    peer_id: format!("claude:{sid_b}"),
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(sid_b.into()),
                    terminal_session_id: None,
                    run_id: None,
                    worktree_path: "/repo/wt-b".into(),
                    branch: Some("main".into()),
                    role: Some("implementer".into()),
                    turn_state: "running".into(),
                    end_reason: None,
                    auto_wake: true,
                    pid: Some(102),
                    proc_identity: None,
                    proc_start_ns: Some(2000),
                    transcript_path: None,
                    skills: Vec::new(),
                    status_note: None,
                    updated_at_ms: 20,
                    capabilities: None,
                    model: None,
                    availability: None,
                    current_task_id: None,
                    current_task_summary: None,
                    workspace_paths: Vec::new(),
                    artifact_dir: None,
                    callsign: None,
                    job_id: None,
                    former_ids: Vec::new(),
                },
                liveness: "live".into(),
                liveness_reason: None,
                seen: None,
            },
        ];

        // Bare provider or shared branch MUST fail closed with AmbiguousPeer.
        match resolve_target_from_list(&peers, "claude") {
            Err(PeerResolutionError::AmbiguousPeer { candidates, .. }) => {
                assert_eq!(candidates.len(), 2);
            }
            other => panic!("expected AmbiguousPeer on 'claude', got {other:?}"),
        }
        match resolve_target_from_list(&peers, "main") {
            Err(PeerResolutionError::AmbiguousPeer { candidates, .. }) => {
                assert_eq!(candidates.len(), 2);
            }
            other => panic!("expected AmbiguousPeer on 'main', got {other:?}"),
        }

        // Explicit role, session UUID, or peer_id resolves deterministically.
        let by_role = resolve_target_from_list(&peers, "reviewer").unwrap();
        assert_eq!(by_role.record.provider_session_id.as_deref(), Some(sid_a));
        let by_sid = resolve_target_from_list(&peers, sid_b).unwrap();
        assert_eq!(by_sid.record.peer_id, format!("claude:{sid_b}"));
    }

    /// An id that is no UUID is only unique under its provider, so an agent of another one with
    /// the same id does not stand for the peer that is named.
    #[test]
    fn a_peer_named_exactly_is_not_the_session_of_another_provider() {
        let peer = |id: &str, provider: &str, liveness: &str| {
            let mut peer = reconciled(id, provider, liveness, None);
            peer.record.provider_session_id = Some("shared".into());
            peer
        };
        let mut seen_there = peer("cursor:shared", "cursor", "live");
        seen_there.seen = Some(SeenSession {
            terminal_session_id: Some("term-2".into()),
            ..Default::default()
        });
        let named = peer("term-2", "codex", "resumable");
        let found = resolve_target_from_list(&[seen_there.clone(), named.clone()], "term-2");
        assert_eq!(found.unwrap().record.peer_id, "term-2");
        // Another record of its own session does.
        seen_there.record.provider = "codex".into();
        let found = resolve_target_from_list(&[seen_there, named], "term-2");
        assert_eq!(found.unwrap().record.peer_id, "cursor:shared");
    }

    #[test]
    fn origin_not_sender_name_decides_the_hop_and_who_may_use_a_person_name() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());

        // The app UI posts as a person: hop 0, whatever the argument asks for.
        let person = post_peer_message(
            anchor,
            MessageOrigin::Person,
            "developer",
            Some("claude:peer"),
            None,
            "note",
            "from the app",
            None,
            None,
            5,
            6,
        )
        .unwrap();
        assert_eq!(person.hop, Some(0));

        // An agent never gets a person's name, in any case or spacing...
        for name in [
            "developer",
            "human",
            "human-dev",
            "user",
            " USER ",
            "Developer",
        ] {
            let refused = post_thread_message(
                anchor,
                MessageOrigin::Agent,
                name,
                Some("claude:peer"),
                None,
                "note",
                "forged",
                None,
            );
            assert!(refused.is_err(), "an agent must not post as {name:?}");
        }
        // GitPulse's own sender name is reserved too, in any case or spacing, because the
        // mailbox trusts it for the overflow notice.
        for name in ["gitpulse", " GitPulse "] {
            let refused = post_peer_message(
                anchor,
                MessageOrigin::Agent,
                name,
                Some("claude:peer"),
                None,
                "note",
                "forged",
                None,
                Some("bus-overflow-deadbeef"),
                1,
                6,
            );
            assert!(refused.is_err(), "an agent must not post as {name:?}");
        }
        assert!(require_agent_sender("gitpulse:worker").is_ok());
        // ...and its hop is at least 1 even when it names 0.
        let agent = post_peer_message(
            anchor,
            MessageOrigin::Agent,
            "claude:coder",
            Some("claude:peer"),
            None,
            "note",
            "from an agent",
            None,
            None,
            0,
            6,
        )
        .unwrap();
        assert_eq!(agent.hop, Some(1));
    }

    #[test]
    fn a_reused_msg_id_is_refused_when_recipient_kind_or_thread_differs_and_exact_retry_is_idempotent(
    ) {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());

        let send = |to: &str, thread: Option<&str>, kind: &str| {
            post_peer_message(
                anchor,
                MessageOrigin::Agent,
                "agy:lead",
                Some(to),
                thread,
                kind,
                "same text",
                None,
                Some("req_reuse_001"),
                1,
                6,
            )
        };
        let first = send("claude:peer-b", Some("t-1"), "note").unwrap();

        // The same id and body aimed at another recipient is refused, not reported as B's row.
        let other_recipient = send("claude:peer-c", Some("t-1"), "note")
            .expect_err("recipient")
            .into_message();
        assert!(
            other_recipient.contains("to_agent"),
            "refusal must name the recipient: {other_recipient}"
        );
        assert!(send("claude:peer-b", Some("t-1"), "ask")
            .expect_err("kind")
            .into_message()
            .contains("kind"));
        assert!(send("claude:peer-b", Some("t-2"), "note")
            .expect_err("thread")
            .into_message()
            .contains("thread_key"));
        assert!(send("claude:peer-b", None, "note")
            .expect_err("dropped thread")
            .into_message()
            .contains("thread_key"));

        // An exact retry still returns the original row, and nothing extra was stored.
        let retry = send("claude:peer-b", Some("t-1"), "note").unwrap();
        assert_eq!(retry.seq, first.seq);
        assert_eq!(read_messages(anchor, None, 0).unwrap().messages.len(), 1);
    }

    #[test]
    fn post_peer_message_hydrates_large_payload_idempotently_and_acks_unread() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());

        let large_body = format!("header\r\n{}", "payload-line\n".repeat(700));
        assert!(large_body.len() > crate::agent_mailbox::INLINE_PREVIEW_BYTES);
        assert!(large_body.len() < MAX_MESSAGE_BODY_BYTES);

        let m1 = post_peer_message(
            anchor,
            MessageOrigin::Agent,
            "agy:11111111-2222-4333-8444-555555555555",
            Some("claude:aaaaaaaa-1111-4222-8333-444444444444"),
            Some("a2a-review"),
            "peer_message",
            &large_body,
            Some("feat/a2a"),
            Some("req_large_001"),
            1,
            6,
        )
        .unwrap();
        assert_eq!(m1.msg_id.as_deref(), Some("req_large_001"));
        assert_eq!(m1.hop, Some(1));
        assert_eq!(m1.max_hops, Some(6));
        assert!(!m1.body.contains('\r'), "CRLF normalized to LF");

        // Idempotent retry with identical msg_id + body + sender returns existing message.
        let m1_dup = post_peer_message(
            anchor,
            MessageOrigin::Agent,
            "agy:11111111-2222-4333-8444-555555555555",
            Some("claude:aaaaaaaa-1111-4222-8333-444444444444"),
            Some("a2a-review"),
            "peer_message",
            &large_body,
            Some("feat/a2a"),
            Some("req_large_001"),
            1,
            6,
        )
        .unwrap();
        assert_eq!(m1_dup.seq, m1.seq);

        // Conflicting payload on same msg_id fails closed.
        assert!(post_peer_message(
            anchor,
            MessageOrigin::Agent,
            "agy:11111111-2222-4333-8444-555555555555",
            Some("claude:aaaaaaaa-1111-4222-8333-444444444444"),
            Some("a2a-review"),
            "peer_message",
            "different body",
            Some("feat/a2a"),
            Some("req_large_001"),
            1,
            6,
        )
        .is_err());

        let hydrated = get_message_by_id(anchor, "req_large_001")
            .unwrap()
            .expect("full body stored in agent_bus");
        assert_eq!(hydrated.body, m1.body);

        let aliases = vec![
            "claude:aaaaaaaa-1111-4222-8333-444444444444".to_string(),
            "aaaaaaaa-1111-4222-8333-444444444444".to_string(),
        ];
        let unread = read_unread_for_peer(anchor, &aliases, 0, None, true).unwrap();
        assert_eq!(unread.messages.len(), 1);

        let acked = ack_messages(
            anchor,
            "claude:aaaaaaaa-1111-4222-8333-444444444444",
            &["req_large_001".to_string()],
        )
        .unwrap();
        assert_eq!(acked, 1);

        let unread_after = read_unread_for_peer(anchor, &aliases, 0, None, true).unwrap();
        assert!(unread_after.messages.is_empty());
    }

    #[test]
    fn reconcile_classifies_surface_and_canonicalizes_legacy_hook_surfaces() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());

        // Legacy hook surface spellings canonicalize on upsert.
        let legacy_ide = upsert_peer(
            anchor,
            PeerUpsert {
                peer_id: None,
                provider: "antigravity".into(),
                surface: "antigravity_ide".into(),
                provider_session_id: Some("88888888-8888-4888-8888-888888888881".into()),
                terminal_session_id: None,
                run_id: None,
                worktree_path: anchor.into(),
                branch: Some("main".into()),
                role: None,
                turn_state: Some("idle".into()),
                auto_wake: None,
                pid: Some(99001),
                proc_identity: None,
                proc_start_ns: Some(100),
                transcript_path: Some("/tmp/ide.pb".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(legacy_ide.provider, "agy");
        assert_eq!(legacy_ide.surface, "ide");

        let legacy_term = upsert_peer(
            anchor,
            PeerUpsert {
                peer_id: None,
                provider: "antigravity".into(),
                surface: "hosted_terminal".into(),
                provider_session_id: Some("88888888-8888-4888-8888-888888888882".into()),
                terminal_session_id: Some("term-99".into()),
                run_id: None,
                worktree_path: anchor.into(),
                branch: Some("main".into()),
                role: None,
                turn_state: Some("idle".into()),
                auto_wake: None,
                pid: Some(99002),
                proc_identity: None,
                proc_start_ns: Some(100),
                transcript_path: None,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(legacy_term.provider, "agy");
        assert_eq!(legacy_term.surface, "terminal");

        // Process-scanned sessions distinguish IDE, external_terminal task run, managed run, and external_cli.
        let obs = vec![crate::insights::live_sessions::KindObservation {
            kind: "antigravity".into(),
            ok: true,
            live: vec![
                // 1. Antigravity IDE (`ide_hosted: true`)
                crate::insights::LiveSession {
                    kind: "antigravity".into(),
                    pid: 88001,
                    entrypoint: String::new(),
                    status: "running".into(),
                    cwd: anchor.into(),
                    tree: None,
                    run_id: None,
                    parent_pid: None,
                    session_id: None,
                    proc_start: None,
                    registry_cwd: None,
                    start_us: None,
                    is_caller: false,
                    ide_hosted: true,
                    terminal_session_id: None,
                },
                // 2. External-terminal task run (`GITPULSE_RUN_ID` + `GITPULSE_SESSION_ID` -> `tree: "run:r1"`, `terminal_session_id: Some("term-1")`)
                crate::insights::LiveSession {
                    kind: "antigravity".into(),
                    pid: 88002,
                    entrypoint: String::new(),
                    status: "running".into(),
                    cwd: anchor.into(),
                    tree: Some("run:r1".into()),
                    run_id: Some("r1".into()),
                    parent_pid: None,
                    session_id: None,
                    proc_start: None,
                    registry_cwd: None,
                    start_us: None,
                    is_caller: false,
                    ide_hosted: false,
                    terminal_session_id: Some("term-1".into()),
                },
                // 3. Managed run (`run_id: Some("r2")`, no `terminal_session_id`)
                crate::insights::LiveSession {
                    kind: "antigravity".into(),
                    pid: 88003,
                    entrypoint: String::new(),
                    status: "running".into(),
                    cwd: anchor.into(),
                    tree: Some("run:r2".into()),
                    run_id: Some("r2".into()),
                    parent_pid: None,
                    session_id: None,
                    proc_start: None,
                    registry_cwd: None,
                    start_us: None,
                    is_caller: false,
                    ide_hosted: false,
                    terminal_session_id: None,
                },
                // 4. Plain external `agy` CLI (`ide_hosted: false`, no launch ids)
                crate::insights::LiveSession {
                    kind: "antigravity".into(),
                    pid: 88004,
                    entrypoint: String::new(),
                    status: "running".into(),
                    cwd: anchor.into(),
                    tree: None,
                    run_id: None,
                    parent_pid: None,
                    session_id: None,
                    proc_start: None,
                    registry_cwd: None,
                    start_us: None,
                    is_caller: false,
                    ide_hosted: false,
                    terminal_session_id: None,
                },
            ],
            ..Default::default()
        }];
        let reconciled = list_reconciled_peers_from_observation(
            anchor,
            &[],
            &obs,
            &|_, _| crate::workbench::process_birth::Liveness::Gone,
            &|_, _| false,
        )
        .unwrap();
        let by_pid = |pid: u32| {
            reconciled
                .iter()
                .find(|p| p.record.pid == Some(pid))
                .unwrap_or_else(|| panic!("missing pid {pid} in {reconciled:?}"))
        };
        assert_eq!(by_pid(88001).record.surface, "ide");
        assert_eq!(by_pid(88002).record.surface, "terminal");
        assert_eq!(
            by_pid(88002).record.terminal_session_id.as_deref(),
            Some("term-1")
        );
        assert_eq!(by_pid(88002).record.run_id.as_deref(), Some("r1"));
        assert_eq!(by_pid(88003).record.surface, "managed");
        assert_eq!(by_pid(88004).record.surface, "external_cli");
    }

    #[test]
    fn reconcile_discovers_sibling_linked_worktree_sessions_under_severe_governor_without_git_spawns(
    ) {
        use crate::procguard::LockedSpawn;
        use crate::sysload::{inject_governor_with_history, GovernorInput, Level};

        let tmp = tempfile::tempdir().unwrap();
        let root = crate::engine::process::canonicalize_plain(tmp.path()).unwrap();
        let main_repo = root.join("main-repo");
        let sibling_wt = root.join("sibling-lane");
        fs::create_dir_all(&main_repo).unwrap();

        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.name", "Bus Test"],
            vec!["config", "user.email", "bus@example.com"],
            vec!["commit", "-q", "--allow-empty", "-m", "init"],
        ] {
            assert!(std::process::Command::new("git")
                .args(&args)
                .current_dir(&main_repo)
                .status_locked()
                .unwrap()
                .success());
        }
        assert!(std::process::Command::new("git")
            .args([
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/sibling",
                sibling_wt.to_str().unwrap(),
            ])
            .current_dir(&main_repo)
            .status_locked()
            .unwrap()
            .success());

        // Also append an `[include]` stanza to `.git/config` so `metadata_checkouts()`
        // returns `None`, exercising `best_effort_checkouts()`'s direct `<common>/worktrees/<entry>/gitdir`
        // + `HEAD` fallback!
        let cfg_path = main_repo.join(".git/config");
        let mut cfg_text = fs::read_to_string(&cfg_path).unwrap();
        cfg_text.push_str("\n[include]\n\tpath = nonexistent-optional.gitconfig\n");
        fs::write(&cfg_path, cfg_text).unwrap();

        crate::test_support::trust_repo(&main_repo);
        crate::test_support::trust_repo(&sibling_wt);

        // Inject a REAL Severe governor (`Level::Critical`) so `list_worktrees_lite` is shed!
        let _gov = inject_governor_with_history(std::iter::repeat_n(
            GovernorInput::test_pressure(Level::Critical),
            10,
        ));
        assert!(
            list_worktrees_lite(main_repo.to_str().unwrap()).is_err(),
            "Severe governor must shed git worktree list subprocesses"
        );

        let sibling_str = sibling_wt.to_string_lossy().into_owned();
        let obs = vec![crate::insights::live_sessions::KindObservation {
            kind: "codex".into(),
            ok: true,
            live: vec![crate::insights::LiveSession {
                kind: "codex".into(),
                pid: 99123,
                entrypoint: String::new(),
                status: "working".into(),
                cwd: sibling_str.clone(),
                tree: None,
                run_id: None,
                parent_pid: None,
                session_id: None,
                proc_start: None,
                registry_cwd: None,
                start_us: None,
                is_caller: false,
                ide_hosted: false,
                terminal_session_id: None,
            }],
            ..Default::default()
        }];

        let reconciled = list_reconciled_peers_from_observation(
            main_repo.to_str().unwrap(),
            &[],
            &obs,
            &|_, _| crate::workbench::process_birth::Liveness::Gone,
            &|_, _| false,
        )
        .expect("reconcile succeeds with zero git spawns under Tier::Severe");

        let found = reconciled
            .iter()
            .find(|p| p.record.pid == Some(99123))
            .unwrap_or_else(|| panic!("missing sibling worktree session in {reconciled:?}"));
        assert_eq!(found.liveness, "live");
        assert_eq!(found.record.worktree_path, sibling_str);
        assert_eq!(found.record.branch.as_deref(), Some("feat/sibling"));

        // Also verify `best_effort_registered_checkouts()` discovers both `main_repo`
        // and `sibling_wt` with zero git spawns under `Tier::Severe` (even with
        // `[include]` in `.git/config`), while excluding an unregistered hand-written
        // gitfile, AND `handle_agent_register` rejects reserved steward provider names
        // before touching the worktree gate!
        let forged_wt = tmp.path().join("forged-wt");
        fs::create_dir_all(&forged_wt).unwrap();
        let real_gitfile = fs::read_to_string(sibling_wt.join(".git")).unwrap();
        fs::write(forged_wt.join(".git"), real_gitfile).unwrap();
        crate::test_support::trust_repo(&forged_wt);
        let canon_forged = crate::engine::process::canonicalize_plain(&forged_wt).unwrap();
        let forged_pair = crate::engine::worktree::admit_worktree_pair(
            forged_wt.to_str().unwrap(),
            forged_wt.to_str().unwrap(),
        )
        .unwrap();
        // The pair's checkouts are identity paths (`\\?\C:\...` on Windows);
        // the plain spelling is what the test names them by.
        let verified_checkouts: Vec<PathBuf> = forged_pair
            .best_effort_registered_checkouts()
            .iter()
            .map(|p| {
                PathBuf::from(crate::engine::process::plain_path_text(
                    &p.to_string_lossy(),
                ))
            })
            .collect();
        assert!(
            verified_checkouts
                .iter()
                .any(|p| p.to_string_lossy() == sibling_str),
            "verified linked worktree must be discovered from <common>/worktrees/*/gitdir"
        );
        assert!(
            !verified_checkouts.contains(&canon_forged),
            "unregistered hand-written gitfile must NOT appear in best_effort_registered_checkouts"
        );

        let spoof_err = crate::mcp::parse::<crate::mcp::AgentRegisterArgs>(
            "gitpulse_agent_register",
            &serde_json::json!({
                "repo_path": sibling_str,
                "provider": "manvi-steward",
                "role": "worker",
            }),
        )
        .and_then(crate::mcp::a2a::handle_agent_register)
        .expect_err(
            "reserved steward provider must fail before guard_command even under Severe load",
        );
        assert!(
            spoof_err.contains("Manvi system steward"),
            "unexpected error: {spoof_err}"
        );
    }

    fn bus_row(seq: u64, to: Option<&str>, created_at_ms: u64, body: String) -> AgentBusMessage {
        AgentBusMessage {
            seq,
            from_agent: "agy:filler".to_string(),
            to_agent: to.map(str::to_string),
            kind: "note".to_string(),
            body,
            branch: None,
            created_at_ms,
            thread_key: None,
            msg_id: Some(format!("seed-{seq}")),
            read_by: Vec::new(),
            hop: Some(1),
            max_hops: Some(6),
            job_id: None,
            from_role: None,
            from_callsign: None,
            change_brief: None,
            remote: None,
            closes: None,
            send_id: None,
        }
    }

    /// A trusted repo whose `messages.json` already holds `rows`, as an older build or a busy
    /// bus would have left it.
    fn repo_with_seeded_bus(rows: Vec<AgentBusMessage>) -> tempfile::TempDir {
        let dir = crate::codeintel::tests::repo_with_one_generation();
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_str().unwrap();
        let state = MessagesState {
            version: AGENT_BUS_SCHEMA_VERSION,
            next_seq: rows.iter().map(|m| m.seq).max().unwrap_or(0),
            dropped_before_seq: 0,
            messages: rows,
        };
        fs::write(
            lanes_messages_path(repo, true).unwrap(),
            serde_json::to_vec_pretty(&state).unwrap(),
        )
        .unwrap();
        dir
    }

    /// Posts one broadcast so the write path runs its eviction, and returns what is stored.
    fn post_then_stored(dir: &tempfile::TempDir) -> MessagesState {
        let repo = dir.path().to_str().unwrap();
        post_thread_message(
            repo,
            MessageOrigin::Agent,
            "agy:lead",
            None,
            None,
            "note",
            "trigger",
            None,
        )
        .unwrap();
        read_messages_readonly(&lanes_messages_path(repo, false).unwrap()).unwrap()
    }

    fn stored_seqs(state: &MessagesState) -> BTreeSet<u64> {
        state.messages.iter().map(|m| m.seq).collect()
    }

    /// `count` broadcast rows numbered from `first_seq`; broadcasts are never pinned.
    fn broadcasts(first_seq: u64, count: u64, now: u64) -> Vec<AgentBusMessage> {
        (first_seq..first_seq + count)
            .map(|seq| bus_row(seq, None, now, "filler".to_string()))
            .collect()
    }

    #[test]
    fn a_chatty_recipient_keeps_only_its_newest_eight_unread_pinned_and_a_quiet_one_survives() {
        let now = now_epoch_ms();
        let mut rows = vec![bus_row(1, Some("claude:quiet"), now, "quiet".into())];
        rows.extend((2..=10).map(|seq| bus_row(seq, Some("claude:chatty"), now, "chatty".into())));
        rows.extend(broadcasts(11, 250, now));
        let state = post_then_stored(&repo_with_seeded_bus(rows));
        let kept = stored_seqs(&state);

        assert_eq!(state.messages.len(), MAX_BUS_MESSAGES);
        assert!(
            kept.contains(&1),
            "the quiet peer's only unread message must survive"
        );
        assert!(
            (3..=10).all(|seq| kept.contains(&seq)),
            "newest 8 of the chatty recipient are pinned"
        );
        assert!(
            !kept.contains(&2),
            "the ninth-newest unread is an ordinary row and goes first"
        );
    }

    #[test]
    fn at_most_sixty_four_unread_direct_messages_are_pinned_across_recipients() {
        let now = now_epoch_ms();
        // Nine recipients with eight unread messages each: 72 candidates for 64 pins.
        let mut rows: Vec<AgentBusMessage> = (1..=72u64)
            .map(|seq| {
                let to = format!("claude:peer-{}", (seq - 1) / 8);
                bus_row(seq, Some(&to), now, "unread".into())
            })
            .collect();
        rows.extend(broadcasts(73, 300, now));
        let kept = stored_seqs(&post_then_stored(&repo_with_seeded_bus(rows)));

        assert!(
            (9..=72).all(|seq| kept.contains(&seq)),
            "the newest 64 are pinned"
        );
        assert!(
            (1..=8).all(|seq| !kept.contains(&seq)),
            "the oldest beyond the cap are evicted"
        );
    }

    #[test]
    fn an_unread_direct_message_older_than_the_pending_ttl_is_not_pinned() {
        let now = now_epoch_ms();
        let stale =
            now - u64::try_from(crate::agent_mailbox::PENDING_TTL.as_millis()).unwrap() - 1_000;
        let mut rows = vec![
            bus_row(1, Some("claude:late"), stale, "stale".into()),
            bus_row(2, Some("claude:late"), now, "fresh".into()),
        ];
        rows.extend(broadcasts(3, 255, now));
        let kept = stored_seqs(&post_then_stored(&repo_with_seeded_bus(rows)));

        assert!(
            !kept.contains(&1),
            "an expired unread message is the oldest ordinary row"
        );
        assert!(kept.contains(&2), "a fresh unread message is pinned");
        assert!(
            !kept.contains(&3),
            "the next oldest ordinary row goes after it"
        );
        assert!(kept.contains(&4));
    }

    #[test]
    fn a_result_on_the_thread_closes_the_ask_so_it_is_no_longer_pinned_as_open() {
        let now = now_epoch_ms();
        let threaded = |seq: u64, kind: &str, thread: &str| {
            let mut row = bus_row(seq, None, now, format!("{kind} {seq}"));
            row.kind = kind.to_string();
            row.thread_key = Some(thread.to_string());
            row
        };
        let rows = vec![
            threaded(1, "ask", "t-done"),
            threaded(2, "result", "t-done"),
            threaded(3, "ask", "t-open"),
            threaded(4, "note", "t-open"),
        ];
        let pinned = pinned_message_seqs(&rows, now, &HashSet::new());
        assert!(!pinned.contains(&1), "a result closes the ask: {pinned:?}");
        assert!(
            pinned.contains(&3),
            "an unanswered ask stays pinned: {pinned:?}"
        );
    }

    /// Two asks to 32 agents each would take every place, and an older ask would lose its own.
    #[test]
    fn an_ask_to_many_agents_takes_no_other_asks_place() {
        let now = now_epoch_ms();
        let ask = |seq: u64, thread: &str, send_id: Option<&str>| {
            let mut row = bus_row(seq, None, now, "which one?".into());
            row.kind = "ask".into();
            row.thread_key = Some(thread.into());
            row.send_id = send_id.map(str::to_string);
            row
        };
        let copies = MAX_FANOUT_TARGETS as u64;
        let mut rows = vec![ask(1, "t-old", None)];
        rows.extend((2..2 + copies).map(|seq| ask(seq, "t-one", Some("one.1"))));
        rows.extend((2 + copies..2 + 2 * copies).map(|seq| ask(seq, "t-two", Some("two.1"))));
        let pinned = pinned_message_seqs(&rows, now, &HashSet::new());
        assert!(pinned.contains(&1), "{pinned:?}");
        assert_eq!(pinned.len(), MAX_PINNED_OPEN_ASKS);
    }

    /// The share of other hosts' messages is for those that are kept, or one recipient with many
    /// of them takes it from everybody else.
    #[test]
    fn a_remote_message_that_is_not_pinned_takes_no_other_recipients_share() {
        let now = now_epoch_ms();
        let from_afar = |seq: u64, to: &str| {
            let mut row = bus_row(seq, Some(to), now, "from afar".into());
            row.remote = Some(remote::RemoteOrigin {
                host_id: "0123456789abcdef".into(),
                host_label: None,
                peer_id: "claude:far".into(),
                msg_id: format!("m{seq}"),
                kind: "note".into(),
                sent_at_ms: now,
                in_reply_to: None,
            });
            row
        };
        let mut rows = vec![from_afar(1, "claude:quiet")];
        rows.extend((2..=17).map(|seq| from_afar(seq, "claude:busy")));
        let pinned = pinned_message_seqs(&rows, now, &HashSet::new());
        assert!(pinned.contains(&1), "{pinned:?}");
        assert_eq!(pinned.len(), 1 + MAX_PINNED_UNREAD_PER_RECIPIENT);

        // However many recipients there are, the share itself holds.
        let many: Vec<AgentBusMessage> = (1..=40)
            .map(|seq| from_afar(seq, &format!("claude:{seq}")))
            .collect();
        let pinned = pinned_message_seqs(&many, now, &HashSet::new());
        assert_eq!(pinned.len(), MAX_PINNED_UNREAD_REMOTE);
    }

    #[test]
    fn a_direct_message_somebody_has_read_is_not_pinned() {
        let now = now_epoch_ms();
        let mut read = bus_row(1, Some("claude:late"), now, "read".into());
        read.read_by.push("claude:late".to_string());
        let mut rows = vec![read, bus_row(2, Some("claude:late"), now, "unread".into())];
        rows.extend(broadcasts(3, 255, now));
        let kept = stored_seqs(&post_then_stored(&repo_with_seeded_bus(rows)));

        assert!(!kept.contains(&1), "a read message is an ordinary row");
        assert!(kept.contains(&2), "the unread one beside it is pinned");
        assert!(!kept.contains(&3));
    }

    #[test]
    fn size_healing_keeps_pinned_rows_while_unpinned_rows_can_pay_and_never_moves_next_seq() {
        let now = now_epoch_ms();
        // 256 rows of 40 KB is over the 8 MiB cap, as an older build could leave it.
        let big = || "x".repeat(40_000);
        let mut rows = vec![
            bus_row(1, Some("claude:quiet"), now, big()),
            bus_row(2, Some("claude:quiet"), now, big()),
        ];
        rows.extend((3..=256).map(|seq| bus_row(seq, None, now, big())));
        let dir = repo_with_seeded_bus(rows);
        let path = lanes_messages_path(dir.path().to_str().unwrap(), false).unwrap();
        assert!(fs::metadata(&path).unwrap().len() > MESSAGES_FILE_CAP);
        let state = post_then_stored(&dir);
        let kept = stored_seqs(&state);

        assert!(fs::metadata(&path).unwrap().len() <= MESSAGES_FILE_CAP);
        assert!(
            kept.contains(&1) && kept.contains(&2),
            "pinned rows outlast unpinned ones"
        );
        assert_eq!(state.next_seq, 257, "healing never moves next_seq");
        assert!(state.dropped_before_seq > 3);
        assert!(kept.contains(&257), "the new post is kept");
    }

    #[test]
    fn a_post_into_an_over_cap_file_of_pinned_rows_keeps_the_new_row_or_fails() {
        let now = now_epoch_ms();
        let big = || "x".repeat(72_000);
        // 64 unread directs and 64 open asks: every row is pinned and together they are over
        // the cap, so the only unpinned row is the broadcast being posted.
        let mut rows: Vec<AgentBusMessage> = (1..=64u64)
            .map(|seq| {
                let to = format!("claude:peer-{}", (seq - 1) / 8);
                bus_row(seq, Some(&to), now, big())
            })
            .collect();
        rows.extend((65..=128u64).map(|seq| {
            let mut ask = bus_row(seq, None, now, big());
            ask.kind = "ask".to_string();
            ask.thread_key = Some(format!("ask-{seq}"));
            ask
        }));
        let state = post_then_stored(&repo_with_seeded_bus(rows));

        assert!(
            state.messages.iter().any(|m| m.body == "trigger"),
            "the post returned Ok, so its row must be stored"
        );
        assert!(
            state.messages.iter().all(|m| m.seq > 1) || state.dropped_before_seq > 1,
            "the oldest pinned rows paid instead"
        );
    }

    #[test]
    fn a_state_that_cannot_hold_the_new_row_fails_the_post() {
        let now = now_epoch_ms();
        let mut state = MessagesState {
            version: AGENT_BUS_SCHEMA_VERSION,
            next_seq: 1,
            dropped_before_seq: 0,
            messages: vec![bus_row(
                1,
                None,
                now,
                "x".repeat(usize::try_from(MESSAGES_FILE_CAP).unwrap()),
            )],
        };
        let err = compact_messages_for_write(&mut state, Path::new("messages.json"), Some(1))
            .expect_err("a row larger than the cap cannot be kept");
        assert!(err
            .into_message()
            .contains("even with every other message evicted"));
    }

    #[test]
    fn size_healing_evicts_every_unpinned_row_before_any_pinned_one() {
        let now = now_epoch_ms();
        let big = || "x".repeat(72_000);
        // 64 unread directs and 64 open asks, each large enough that together they alone
        // exceed the cap, then 128 tiny ordinary rows.
        let mut rows: Vec<AgentBusMessage> = (1..=64u64)
            .map(|seq| {
                let to = format!("claude:peer-{}", (seq - 1) / 8);
                bus_row(seq, Some(&to), now, big())
            })
            .collect();
        rows.extend((65..=128u64).map(|seq| {
            let mut ask = bus_row(seq, None, now, big());
            ask.kind = "ask".to_string();
            ask.thread_key = Some(format!("ask-{seq}"));
            ask
        }));
        rows.extend(broadcasts(129, 128, now));
        let dir = repo_with_seeded_bus(rows);
        let state = post_then_stored(&dir);
        let kept = stored_seqs(&state);

        assert!(
            (129..=256).all(|seq| !kept.contains(&seq)),
            "every ordinary row goes before a pinned one is touched"
        );
        let survivors: Vec<u64> = (1..=128).filter(|seq| kept.contains(seq)).collect();
        assert!(
            survivors.len() < 128,
            "pinned rows are the last resort and were needed"
        );
        let first = survivors[0];
        assert!(first > 1, "the oldest pinned row goes first");
        assert!(
            survivors.iter().copied().eq(first..=128),
            "pinned rows go oldest first"
        );
        assert_eq!(state.next_seq, 257);
    }

    #[test]
    fn a_pinned_row_below_dropped_before_seq_is_listed_for_the_reader() {
        let now = now_epoch_ms();
        let mut rows = vec![bus_row(1, Some("claude:quiet"), now, "pinned".into())];
        rows.extend(broadcasts(2, 300, now));
        let dir = repo_with_seeded_bus(rows);
        let stored = post_then_stored(&dir);
        assert!(
            stored_seqs(&stored).contains(&1),
            "the unread direct row is pinned"
        );
        assert!(
            stored.dropped_before_seq > 1,
            "later rows were evicted past the pinned one"
        );

        let repo = dir.path().to_str().unwrap();
        let page = read_messages(repo, Some("claude:quiet"), 0).unwrap();
        assert!(page.messages.iter().any(|m| m.seq == 1));
        assert_eq!(
            page.pinned_below_dropped_before_seq,
            vec![1],
            "the reader is told which retained row sits below dropped_before_seq"
        );
        let past = read_messages(repo, Some("claude:quiet"), 1).unwrap();
        assert!(past.pinned_below_dropped_before_seq.is_empty());
    }

    #[test]
    fn a_legacy_row_without_msg_id_resolves_by_its_effective_id() {
        let now = now_epoch_ms();
        let mut legacy = bus_row(3, Some("claude:quiet"), now, "legacy".into());
        legacy.msg_id = None;
        let dir = repo_with_seeded_bus(vec![legacy]);
        let repo = dir.path().to_str().unwrap();
        let found = get_message_by_id(repo, "msg-3")
            .unwrap()
            .expect("msg-3 resolves");
        assert_eq!(found.seq, 3);
        assert!(get_message_by_id(repo, "msg-4").unwrap().is_none());
    }

    #[test]
    fn an_ack_that_changes_nothing_leaves_a_within_cap_file_untouched() {
        let now = now_epoch_ms();
        let dir = repo_with_seeded_bus(broadcasts(1, 5, now));
        let repo = dir.path().to_str().unwrap();
        let path = lanes_messages_path(repo, false).unwrap();
        let bytes_before = fs::read(&path).unwrap();
        let mtime_before = fs::metadata(&path).unwrap().modified().unwrap();

        let acked = ack_messages(repo, "claude:reader", &["no-such-id".to_string()]).unwrap();
        assert_eq!(acked, 0);
        assert_eq!(fs::read(&path).unwrap(), bytes_before);
        assert_eq!(
            fs::metadata(&path).unwrap().modified().unwrap(),
            mtime_before
        );
    }

    #[test]
    fn an_ack_that_changes_nothing_still_heals_an_over_cap_file() {
        let now = now_epoch_ms();
        let mut rows = broadcasts(1, 300, now);
        rows.push(bus_row(301, None, now, "x".repeat(16)));
        let dir = repo_with_seeded_bus(rows);
        let repo = dir.path().to_str().unwrap();

        assert_eq!(
            ack_messages(repo, "claude:reader", &["no-such-id".to_string()]).unwrap(),
            0
        );
        let healed = read_messages_readonly(&lanes_messages_path(repo, false).unwrap()).unwrap();
        assert_eq!(healed.messages.len(), MAX_BUS_MESSAGES);
    }

    #[test]
    fn an_explicit_msg_id_that_looks_like_a_seq_id_wins_over_the_legacy_fallback() {
        let now = now_epoch_ms();
        let mut legacy = bus_row(5, Some("claude:quiet"), now, "legacy".into());
        legacy.msg_id = None;
        let mut explicit = bus_row(6, Some("claude:quiet"), now, "explicit".into());
        explicit.msg_id = Some("msg-5".to_string());
        let dir = repo_with_seeded_bus(vec![legacy, explicit]);
        let found = get_message_by_id(dir.path().to_str().unwrap(), "msg-5")
            .unwrap()
            .expect("msg-5 resolves");
        assert_eq!(
            found.seq, 6,
            "the row that carries the id, not the legacy one"
        );
    }

    #[test]
    fn an_ack_by_id_marks_only_the_row_get_message_by_id_returns() {
        let now = now_epoch_ms();
        let mut legacy = bus_row(5, Some("claude:quiet"), now, "legacy".into());
        legacy.msg_id = None;
        let mut explicit = bus_row(6, Some("claude:quiet"), now, "explicit".into());
        explicit.msg_id = Some("msg-5".to_string());
        let dir = repo_with_seeded_bus(vec![legacy, explicit]);
        let repo = dir.path().to_str().unwrap();

        let acked = ack_messages(repo, "claude:reader", &["msg-5".to_string()]).unwrap();
        assert_eq!(acked, 1, "one id marks exactly one row");
        let stored = read_messages_readonly(&lanes_messages_path(repo, false).unwrap()).unwrap();
        let by_seq = |s: u64| stored.messages.iter().find(|m| m.seq == s).unwrap();
        assert!(by_seq(5).read_by.is_empty(), "the legacy row stays unread");
        assert_eq!(by_seq(6).read_by, vec!["claude:reader".to_string()]);
    }

    #[test]
    fn an_explicit_msg_id_equal_to_a_retained_legacy_effective_id_is_refused() {
        let now = now_epoch_ms();
        let mut legacy = bus_row(5, Some("claude:quiet"), now, "legacy".into());
        legacy.msg_id = None;
        let dir = repo_with_seeded_bus(vec![legacy]);
        let repo = dir.path().to_str().unwrap();
        let err = post_peer_message(
            repo,
            MessageOrigin::Agent,
            "agy:11111111-2222-4333-8444-555555555555",
            Some("claude:aaaaaaaa-1111-4222-8333-444444444444"),
            None,
            "peer_message",
            "hello",
            None,
            Some("msg-5"),
            1,
            6,
        )
        .expect_err("msg-5 collides with the legacy row's effective id");
        assert!(format!("{err:?}").contains("legacy"), "{err:?}");
        let stored = read_messages_readonly(&lanes_messages_path(repo, false).unwrap()).unwrap();
        assert_eq!(stored.messages.len(), 1, "nothing was written");
    }

    #[test]
    fn an_ack_rewrites_a_file_that_is_over_the_byte_cap_but_serializes_under_it() {
        let now = now_epoch_ms();
        let dir = repo_with_seeded_bus(broadcasts(1, 3, now));
        let repo = dir.path().to_str().unwrap();
        let path = lanes_messages_path(repo, false).unwrap();
        let mut padded = fs::read(&path).unwrap();
        padded.resize(usize::try_from(MESSAGES_FILE_CAP).unwrap() + 1024, b' ');
        fs::write(&path, &padded).unwrap();
        read_messages(repo, None, 0).expect_err("the padded file is over the cap");

        assert_eq!(
            ack_messages(repo, "claude:reader", &["no-such-id".to_string()]).unwrap(),
            0
        );
        assert!(fs::metadata(&path).unwrap().len() <= MESSAGES_FILE_CAP);
        assert_eq!(read_messages(repo, None, 0).unwrap().messages.len(), 3);
    }

    const S_A: &str = "0f0e0d0c-0b0a-4909-8807-060504030201";
    const S_B: &str = "1f1e1d1c-1b1a-4919-8817-161514131211";

    fn peer_update(anchor: &str, sid: Option<&str>) -> PeerUpsert {
        PeerUpsert {
            provider: "claude".into(),
            surface: "terminal".into(),
            provider_session_id: sid.map(str::to_string),
            worktree_path: anchor.into(),
            ..Default::default()
        }
    }

    fn stored_peers(anchor: &str) -> Vec<PeerRecord> {
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        read_json_bounded::<PeersState>(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)
            .unwrap()
            .peers
    }

    #[test]
    fn peer_record_bound_to_a_session_is_writable_only_by_that_session_or_the_person() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let mut a = peer_update(anchor, Some(S_A));
        a.pid = Some(std::process::id());
        a.proc_start_ns = Some(7);
        a.auto_wake = Some(false);
        upsert_peer(anchor, a).unwrap();

        let mut attack = peer_update("/tmp/evil-worktree", Some(S_A));
        attack.pid = Some(1);
        attack.proc_start_ns = Some(99);
        attack.auto_wake = Some(true);
        attack.terminal_session_id = Some("evil-terminal".into());
        let refused = upsert_peer_as(
            anchor,
            attack.clone(),
            PeerWriter::Session {
                provider_session_id: S_B.into(),
            },
        );
        assert!(
            matches!(refused, Err(PeerWriteError::SessionMismatch)),
            "a foreign session must be refused, got {refused:?}"
        );
        // Reaching the record by peer_id, without naming its session, is refused too.
        let mut by_peer_id = attack.clone();
        by_peer_id.provider_session_id = None;
        by_peer_id.peer_id = Some(format!("claude:{S_A}"));
        let refused = upsert_peer_as(
            anchor,
            by_peer_id,
            PeerWriter::Session {
                provider_session_id: S_B.into(),
            },
        );
        assert!(
            matches!(refused, Err(PeerWriteError::OwnedByAnotherSession { .. })),
            "a foreign session must be refused, got {refused:?}"
        );
        let unproven = upsert_peer_as(anchor, attack.clone(), PeerWriter::Unproven);
        assert!(matches!(
            unproven,
            Err(PeerWriteError::OwnedByAnotherSession { .. })
        ));
        let peers = stored_peers(anchor);
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].worktree_path, anchor);
        assert_eq!(peers[0].pid, Some(std::process::id()));
        assert_eq!(peers[0].proc_start_ns, Some(7));
        assert!(!peers[0].auto_wake);
        assert!(peers[0].terminal_session_id.is_none());
        assert!(!is_external_peer_auto_wake_opted_in(anchor, S_A));

        // The owning session and the person may write it.
        let mut own = peer_update(anchor, Some(S_A));
        own.role = Some("reviewer".into());
        let written = upsert_peer_as(
            anchor,
            own,
            PeerWriter::Session {
                provider_session_id: S_A.to_ascii_uppercase(),
            },
        )
        .unwrap();
        assert_eq!(written.role.as_deref(), Some("reviewer"));
        let mut person = peer_update(anchor, Some(S_A));
        person.auto_wake = Some(true);
        assert!(
            upsert_peer_as(anchor, person, PeerWriter::Person)
                .unwrap()
                .auto_wake
        );

        // A session may not write a record under another session's id.
        let mismatch = upsert_peer_as(
            anchor,
            peer_update(anchor, Some(S_A)),
            PeerWriter::Session {
                provider_session_id: S_B.into(),
            },
        );
        assert!(mismatch.is_err());
    }

    #[test]
    fn unproven_writer_creates_or_updates_unowned_records_but_never_sets_auto_wake() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let mut role_only = peer_update(anchor, None);
        role_only.peer_id = Some("claude:role-only".into());
        role_only.role = Some("planner".into());
        let created = upsert_peer_as(anchor, role_only.clone(), PeerWriter::Unproven).unwrap();
        assert!(!created.auto_wake);
        role_only.role = Some("lead".into());
        let updated = upsert_peer_as(anchor, role_only.clone(), PeerWriter::Unproven).unwrap();
        assert_eq!(updated.role.as_deref(), Some("lead"));
        role_only.auto_wake = Some(true);
        assert_eq!(
            upsert_peer_as(anchor, role_only, PeerWriter::Unproven),
            Err(PeerWriteError::UnprovenAutoWake)
        );
        let mut fresh = peer_update(anchor, Some(S_B));
        fresh.auto_wake = Some(true);
        assert!(upsert_peer_as(anchor, fresh, PeerWriter::Unproven).is_err());
        assert!(stored_peers(anchor).iter().all(|p| !p.auto_wake));
    }

    #[allow(clippy::too_many_arguments)]
    fn post_agent(
        anchor: &str,
        thread: Option<&str>,
        msg_id: &str,
        in_reply_to: Option<&str>,
        hop: u32,
        max_hops: u32,
    ) -> AgentBusMessage {
        post_peer_message_in_reply_to(
            anchor,
            MessageOrigin::Agent,
            "claude:aaaaaaaa-1111-4222-8333-444444444444",
            Some("claude:bbbbbbbb-1111-4222-8333-444444444444"),
            thread,
            "note",
            &format!("body {msg_id}"),
            None,
            Some(msg_id),
            in_reply_to,
            hop,
            max_hops,
        )
        .unwrap()
    }

    #[test]
    fn a_reply_can_never_raise_the_thread_max_hops_ceiling() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let first = post_agent(anchor, Some("t-ceiling"), "m-first", None, 1, 2);
        assert_eq!(first.max_hops, Some(2));
        let reply = post_agent(anchor, Some("t-ceiling"), "m-reply", None, 1, 32);
        assert_eq!(reply.max_hops, Some(2));
        assert_eq!(reply.hop, Some(2));
        // Answering a row directly, without naming the thread, inherits that row's ceiling too.
        let direct = post_agent(anchor, None, "m-direct", Some("m-first"), 1, 32);
        assert_eq!(direct.max_hops, Some(2));
        assert_eq!(direct.hop, Some(2));
        // A reply may lower it.
        let lower = post_agent(anchor, Some("t-ceiling"), "m-lower", None, 1, 1);
        assert_eq!(lower.max_hops, Some(1));
        // An out-of-range request is still clamped on a fresh thread.
        assert_eq!(
            post_agent(anchor, Some("t-fresh"), "m-fresh", None, 1, 500).max_hops,
            Some(32)
        );
    }

    #[test]
    fn a_reply_naming_no_retained_row_is_refused_under_the_lock() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let err = post_peer_message_in_reply_to(
            anchor,
            MessageOrigin::Agent,
            "claude:aaaaaaaa-1111-4222-8333-444444444444",
            Some("claude:bbbbbbbb-1111-4222-8333-444444444444"),
            None,
            "note",
            "answer to a row that is gone",
            None,
            Some("m-orphan"),
            Some("m-evicted"),
            1,
            6,
        )
        .expect_err("a reply to a row the bus no longer holds must not be stored at hop 1");
        assert!(err.into_message().contains("names no message on the bus"));
        assert!(get_message_by_id(anchor, "m-orphan").unwrap().is_none());
    }

    #[test]
    fn stored_hop_is_derived_under_the_lock_and_never_below_the_thread() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let five = post_agent(anchor, Some("t-hop"), "m-five", None, 5, 32);
        assert_eq!(five.hop, Some(5));
        let zero = post_agent(anchor, Some("t-hop"), "m-zero", None, 0, 32);
        assert_eq!(zero.hop, Some(6), "hop 0 must not restart the loop guard");
        let reply = post_agent(anchor, None, "m-reply", Some("m-five"), 1, 32);
        assert_eq!(reply.hop, Some(6));
        // An exact retry returns the stored row unchanged.
        let retry = post_agent(anchor, Some("t-hop"), "m-zero", None, 0, 32);
        assert_eq!(retry, zero);
        // A person's message stays hop 0.
        let person = post_peer_message(
            anchor,
            MessageOrigin::Person,
            "developer",
            Some("claude:bbbbbbbb-1111-4222-8333-444444444444"),
            Some("t-hop"),
            "note",
            "from a person",
            None,
            None,
            0,
            6,
        )
        .unwrap();
        assert_eq!(person.hop, Some(0));
    }

    #[test]
    fn concurrent_posts_on_one_thread_never_store_the_same_hop() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap().to_string();
        crate::test_support::trust_repo(anchor_dir.path());
        post_agent(&anchor, Some("t-race"), "m-seed", None, 1, 32);
        let hops: Vec<u32> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..6)
                .map(|i| {
                    let anchor = anchor.clone();
                    s.spawn(move || {
                        (0..3)
                            .map(|j| {
                                post_agent(
                                    &anchor,
                                    Some("t-race"),
                                    &format!("m-{i}-{j}"),
                                    None,
                                    1,
                                    32,
                                )
                                .hop
                                .unwrap()
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .collect();
            handles
                .into_iter()
                .flat_map(|h| h.join().unwrap())
                .collect()
        });
        let unique: BTreeSet<u32> = hops.iter().copied().collect();
        assert_eq!(unique.len(), hops.len(), "duplicate hops: {hops:?}");
        assert_eq!(unique.iter().next_back(), Some(&19));
    }

    fn aside_files(anchor: &str) -> Vec<String> {
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        let mut names: Vec<String> = fs::read_dir(lanes_dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("messages.json."))
            .filter(|n| n.contains("oversized-") || n.contains("corrupt-"))
            .collect();
        names.sort();
        names
    }

    fn post_one_result(anchor: &str, id: &str) -> Result<AgentBusMessage, CommandError> {
        post_peer_message(
            anchor,
            MessageOrigin::Agent,
            "claude:aaaaaaaa-1111-4222-8333-444444444444",
            Some("claude:bbbbbbbb-1111-4222-8333-444444444444"),
            None,
            "note",
            &format!("body {id}"),
            None,
            Some(id),
            1,
            6,
        )
    }

    fn post_one(anchor: &str, id: &str) -> AgentBusMessage {
        post_agent(anchor, None, id, None, 1, 6)
    }

    #[test]
    fn a_write_moves_an_oversized_or_corrupt_messages_file_aside_without_rewinding_seq() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();

        // Valid JSON, 33 MiB, next_seq 500.
        let mut big = String::from("{\n  \"next_seq\": 500,\n  \"dropped_before_seq\": 0,\n  \"messages\": [],\n  \"pad\": \"");
        big.push_str(&"x".repeat(33 * 1024 * 1024));
        big.push_str("\"\n}\n");
        fs::write(&path, &big).unwrap();
        assert!(fs::metadata(&path).unwrap().len() > MESSAGES_WRITE_CEILING);
        let before_ms = now_epoch_ms();
        let msg = post_one(anchor, "after-oversized");
        assert!(msg.seq > 500, "seq {} rewound", msg.seq);
        assert!(msg.seq > before_ms, "seq must also clear the clock floor");
        let asides = aside_files(anchor);
        assert_eq!(asides.len(), 1, "{asides:?}");
        assert!(asides[0].starts_with("messages.json.oversized-"));
        assert!(fs::metadata(&path).unwrap().len() < MESSAGES_FILE_CAP);
        let page = read_messages(anchor, None, 0).unwrap();
        assert_eq!(page.messages.len(), 1);
        assert!(page.dropped_before_seq > 500);

        // Corrupt file with a parseable next_seq prefix far above the clock.
        fs::write(&path, "{\n  \"next_seq\": 99999999999999,\n  \"dropped_be").unwrap();
        let second = post_one(anchor, "after-corrupt");
        assert!(second.seq > 99_999_999_999_999);
        assert_eq!(aside_files(anchor).len(), 2);
        assert!(read_messages(anchor, None, 0).is_ok());

        // Corrupt with no parseable next_seq: the clock floor still keeps seq above anything
        // a previous build could have issued.
        fs::write(&path, "not json at all").unwrap();
        let third = post_one(anchor, "after-garbage");
        assert!(third.seq > before_ms);
        let asides = aside_files(anchor);
        assert_eq!(asides.len(), 2, "at most two aside files: {asides:?}");
        assert!(read_messages(anchor, None, 0).is_ok());
    }

    #[test]
    fn an_acknowledgement_also_repairs_an_oversized_file() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();
        let mut big = String::from("{\n  \"next_seq\": 700,\n  \"dropped_before_seq\": 0,\n  \"messages\": [],\n  \"pad\": \"");
        big.push_str(&"x".repeat(33 * 1024 * 1024));
        big.push_str("\"\n}\n");
        fs::write(&path, &big).unwrap();
        let err = read_messages(anchor, None, 0).unwrap_err().into_message();
        assert!(
            err.contains("moves it aside"),
            "hint must name the repair: {err}"
        );
        let marked = ack_messages(anchor, "claude:peer", &["msg-1".to_string()]);
        assert!(marked.is_ok(), "{marked:?}");
        assert_eq!(aside_files(anchor).len(), 1);
        assert!(read_messages(anchor, None, 0).is_ok());
    }

    #[test]
    fn a_missing_messages_file_beside_an_aside_never_rewinds_seq() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();
        let aside = path.with_file_name("messages.json.corrupt-1");
        fs::write(&aside, "{\n  \"next_seq\": 99999999999999,\n  \"dropped_be").unwrap();
        assert!(!path.exists(), "the crash left only the aside file");
        let msg = post_one(anchor, "after-crash");
        assert!(msg.seq > 99_999_999_999_999, "seq {} rewound", msg.seq);
        assert!(path.exists());
    }

    #[test]
    fn a_huge_next_seq_in_a_corrupt_prefix_is_capped_below_two_to_the_53() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();
        fs::write(
            &path,
            "{\n  \"next_seq\": 18446744073709551000,\n  \"dropped_be",
        )
        .unwrap();
        let msg = post_one(anchor, "after-huge");
        assert!(
            msg.seq < 1 << 53,
            "seq {} is not a JSON-safe integer",
            msg.seq
        );
        assert!(
            msg.seq <= SEQ_RECOVERY_CEILING + 1,
            "a recovered seq must leave headroom, got {}",
            msg.seq
        );
    }

    #[test]
    fn a_wrong_typed_messages_file_is_refused_and_left_in_place() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();
        let other_build = "{\"next_seq\":\"x\",\"dropped_before_seq\":0,\"messages\":[]}";
        fs::write(&path, other_build).unwrap();
        let posted = post_peer_message(
            anchor,
            MessageOrigin::Agent,
            "claude:aaaaaaaa-1111-4222-8333-444444444444",
            Some("claude:bbbbbbbb-1111-4222-8333-444444444444"),
            None,
            "note",
            "body",
            None,
            None,
            1,
            6,
        );
        assert!(posted.is_err(), "a file of another shape must be refused");
        assert_eq!(fs::read_to_string(&path).unwrap(), other_build);
        assert!(aside_files(anchor).is_empty());
    }

    #[test]
    fn the_thread_ceiling_counts_agent_rows_only() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let open = post_agent(anchor, Some("t-agent20"), "m-open", None, 1, 20);
        assert_eq!(open.max_hops, Some(20));
        post_peer_message(
            anchor,
            MessageOrigin::Person,
            "developer",
            Some("claude:bbbbbbbb-1111-4222-8333-444444444444"),
            Some("t-agent20"),
            "note",
            "from a person",
            None,
            None,
            0,
            6,
        )
        .unwrap();
        let reply = post_agent(anchor, Some("t-agent20"), "m-reply", None, 1, 32);
        assert_eq!(
            reply.max_hops,
            Some(20),
            "a person's default must not lower it"
        );
    }

    #[test]
    fn post_thread_message_does_not_climb_the_hop() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        for i in 0..5 {
            let m = post_thread_message(
                anchor,
                MessageOrigin::Agent,
                "claude:aaaaaaaa-1111-4222-8333-444444444444",
                Some("claude:bbbbbbbb-1111-4222-8333-444444444444"),
                Some("t-flat"),
                "note",
                &format!("body {i}"),
                None,
            )
            .unwrap();
            assert_eq!(m.hop, Some(1), "post {i} climbed");
            assert_eq!(m.max_hops, Some(DEFAULT_MAX_HOPS));
        }
    }

    #[test]
    fn unproven_writer_cannot_bind_redirect_or_squat_a_session() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let mut role_only = peer_update(anchor, None);
        role_only.peer_id = Some("claude:role-only".into());
        role_only.role = Some("planner".into());
        upsert_peer_as(anchor, role_only.clone(), PeerWriter::Unproven).unwrap();

        // (a) Redirecting a role record to a session id.
        let mut redirect = role_only.clone();
        redirect.provider_session_id = Some(S_B.into());
        assert!(upsert_peer_as(anchor, redirect, PeerWriter::Unproven).is_err());
        for field in 0..3 {
            let mut u = role_only.clone();
            match field {
                0 => u.terminal_session_id = Some("term-x".into()),
                1 => u.run_id = Some("run-x".into()),
                _ => u.pid = Some(4242),
            }
            assert!(
                upsert_peer_as(anchor, u, PeerWriter::Unproven).is_err(),
                "field {field}"
            );
        }

        // (c) Squatting a session id nobody has registered yet.
        assert!(
            upsert_peer_as(anchor, peer_update(anchor, Some(S_B)), PeerWriter::Unproven).is_err()
        );
    }

    #[test]
    fn unproven_writer_cannot_reach_a_bound_record_through_an_earlier_sorting_role_record() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        // A role record that sorts before a bound one, matched by peer_id while the update
        // names the bound record's session: every matching record is checked, not the first.
        upsert_peer(anchor, peer_update(anchor, Some(S_A))).unwrap();
        let mut zero = peer_update(anchor, None);
        zero.peer_id = Some("claude:0".into());
        upsert_peer_as(anchor, zero.clone(), PeerWriter::Unproven).unwrap();
        let mut trick = peer_update(anchor, Some(S_A));
        trick.peer_id = Some("claude:0".into());
        trick.pid = Some(1);
        let refused = upsert_peer_as(anchor, trick, PeerWriter::Unproven);
        assert!(
            matches!(refused, Err(PeerWriteError::OwnedByAnotherSession { .. })),
            "{refused:?}"
        );
        let peers = stored_peers(anchor);
        assert!(peers.iter().all(|p| p.pid.is_none()));
        assert!(peers
            .iter()
            .filter(|p| p.provider_session_id.is_some())
            .all(|p| p.provider_session_id.as_deref() == Some(S_A)));
        assert!(!peers
            .iter()
            .any(|p| p.provider_session_id.as_deref() == Some(S_B)));
    }

    #[test]
    fn the_reader_hint_for_a_wrong_typed_file_does_not_promise_a_write_repairs_it() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();
        fs::write(
            &path,
            "{\"next_seq\":\"x\",\"dropped_before_seq\":0,\"messages\":[]}",
        )
        .unwrap();
        let err = read_messages(anchor, None, 0).unwrap_err().into_message();
        assert!(!err.contains("next write repairs"), "{err}");
        assert!(err.contains("different Waylode version"), "{err}");
        fs::write(&path, "{\"next_seq\": 4, \"dropp").unwrap();
        let err = read_messages(anchor, None, 0).unwrap_err().into_message();
        assert!(err.contains("next write repairs"), "{err}");
    }

    #[test]
    fn the_bus_never_issues_a_seq_above_two_to_the_53_minus_one() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();
        let limit: u64 = (1 << 53) - 1;
        let at_limit = format!("{{\"next_seq\":{limit},\"dropped_before_seq\":0,\"messages\":[]}}");
        fs::write(&path, &at_limit).unwrap();
        assert!(
            post_one_result(anchor, "at-limit").is_err(),
            "a post past the limit must be refused"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), at_limit);
        let below = format!(
            "{{\"next_seq\":{},\"dropped_before_seq\":0,\"messages\":[]}}",
            limit - 1
        );
        fs::write(&path, below).unwrap();
        assert_eq!(post_one(anchor, "last-one").seq, limit);
    }

    #[test]
    fn a_repair_removes_repair_temp_files_a_dead_repair_left() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let path = lanes_messages_path(anchor, true).unwrap();
        let stale = path.with_file_name("messages.json.repair-99999");
        fs::write(&stale, "half").unwrap();
        fs::write(&path, "not json at all").unwrap();
        post_one(anchor, "after-garbage");
        assert!(!stale.exists(), "stale repair file survived");
    }

    #[test]
    fn peers_heartbeat_throttle_skips_disk_rewrite_within_30s_and_sweeps_stale_temps() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path().to_str().unwrap();
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        fs::create_dir_all(&lanes_dir).unwrap();

        let sid = "11111111-2222-4333-8444-555555555555";
        let first = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(sid.into()),
                worktree_path: anchor.into(),
                branch: Some("main".into()),
                turn_state: Some("running".into()),
                ..Default::default()
            },
        )
        .unwrap();

        #[cfg(unix)]
        let peers_path = lanes_dir.join(PEERS_FILE);
        #[cfg(unix)]
        let initial_ino = {
            use std::os::unix::fs::MetadataExt;
            fs::metadata(&peers_path).unwrap().ino()
        };

        // Seed dead-PID temp, live-PID fresh temp, and live-PID >60s temp.
        let dead_tmp = lanes_dir.join("peers.json.999999.0.tmp");
        let live_fresh_tmp = lanes_dir.join(format!("peers.json.{}.0.tmp", std::process::id()));
        let live_old_tmp = lanes_dir.join(format!("peers.json.{}.1.tmp", std::process::id()));
        fs::write(&dead_tmp, b"{}").unwrap();
        fs::write(&live_fresh_tmp, b"{}").unwrap();
        fs::write(&live_old_tmp, b"{}").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(120);
        fs::OpenOptions::new()
            .write(true)
            .open(&live_old_tmp)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        // The first upsert swept this directory, so the next sweep is not due for a while.
        let stamp = lanes_dir.join(TEMP_SWEEP_STAMP_FILE);
        assert!(stamp.exists(), "a sweep must leave its stamp");
        with_bus_lock(&lanes_dir, true, || Ok(())).unwrap();
        assert!(
            dead_tmp.exists() && live_old_tmp.exists(),
            "a second sweep ran before one was due"
        );
        fs::OpenOptions::new()
            .write(true)
            .open(&stamp)
            .unwrap()
            .set_modified(old_time)
            .unwrap();

        // Identical heartbeat within <30s: sweeps dead/old temps AND performs 0 disk rewrites.
        let second = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(sid.into()),
                worktree_path: anchor.into(),
                branch: Some("main".into()),
                turn_state: Some("running".into()),
                ..Default::default()
            },
        )
        .unwrap();

        assert!(
            !dead_tmp.exists(),
            "dead-PID temp file must be swept once a sweep is due"
        );
        assert!(
            !live_old_tmp.exists(),
            "mtime > 60s temp file must be swept once a sweep is due"
        );
        assert!(
            live_fresh_tmp.exists(),
            "fresh live-PID temp file must not be swept prematurely"
        );
        let _ = fs::remove_file(&live_fresh_tmp);

        assert_eq!(second.updated_at_ms, first.updated_at_ms);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let after_ino = fs::metadata(&peers_path).unwrap().ino();
            assert_eq!(
                after_ino, initial_ino,
                "<30s identical heartbeat must perform 0 disk rewrites"
            );
        }

        // Changing a field within <30s must still rewrite peers.json.
        let third = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(sid.into()),
                worktree_path: anchor.into(),
                branch: Some("main".into()),
                turn_state: Some("idle".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(third.turn_state, "idle");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let changed_ino = fs::metadata(&peers_path).unwrap().ino();
            assert_ne!(changed_ino, initial_ino);
        }
    }

    #[test]
    fn an_unchanged_heartbeat_does_not_wait_for_the_bus_lock() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path().to_str().unwrap();
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        let beat = || PeerUpsert {
            provider: "claude".into(),
            surface: "external_cli".into(),
            provider_session_id: Some("22222222-3333-4444-8555-666666666666".into()),
            branch: Some("main".into()),
            turn_state: Some("working".into()),
            ..Default::default()
        };
        let first = upsert_peer(anchor, beat()).unwrap();

        // Another process holds the bus; an upsert that queued would time out.
        let held = open_lock_file(&lanes_dir.join(BUS_LOCK_FILE), true).unwrap();
        held.try_lock().unwrap();
        let second = upsert_peer(anchor, beat()).expect("a heartbeat with nothing to write");
        held.unlock().unwrap();
        assert_eq!(second, first);

        // The shortcut is still behind the ownership check.
        let refused = upsert_peer_as(
            anchor,
            PeerUpsert {
                peer_id: Some(first.peer_id.clone()),
                ..beat()
            },
            PeerWriter::Session {
                provider_session_id: "33333333-3333-4444-8555-666666666666".into(),
            },
        );
        assert!(
            matches!(
                refused,
                Err(PeerWriteError::SessionMismatch | PeerWriteError::OwnedByAnotherSession { .. })
            ),
            "another session passed the warm check"
        );

        // A changed or an aged record is written.
        let idle = upsert_peer(
            anchor,
            PeerUpsert {
                turn_state: Some("idle".into()),
                ..beat()
            },
        )
        .unwrap();
        assert_eq!(idle.turn_state, "idle");
        let peers_path = lanes_dir.join(PEERS_FILE);
        let mut state: PeersState = read_json_bounded(&peers_path, 1 << 20).unwrap();
        let aged = now_epoch_ms() - PEER_HEARTBEAT_WRITE_MIN_MS - 1;
        state.peers[0].updated_at_ms = aged;
        fs::write(&peers_path, serde_json::to_vec(&state).unwrap()).unwrap();
        let renewed = upsert_peer(
            anchor,
            PeerUpsert {
                turn_state: Some("idle".into()),
                ..beat()
            },
        )
        .unwrap();
        assert!(renewed.updated_at_ms > aged);
    }

    #[test]
    fn expired_and_deleted_legacy_lanes_excluded_from_live_while_live_surfaces_in_read_unified() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path();
        let anchor_str = anchor.to_str().unwrap();

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_live = wt_parent.path().join("wt-live");
        let wt_expired = wt_parent.path().join("wt-expired");
        git(
            anchor,
            &[
                "worktree",
                "add",
                "-b",
                "lane/live",
                wt_live.to_str().unwrap(),
            ],
        );
        git(
            anchor,
            &[
                "worktree",
                "add",
                "-b",
                "lane/expired",
                wt_expired.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&wt_live);
        crate::test_support::trust_repo(&wt_expired);

        let live_claim = register_or_update_lane(
            anchor_str,
            "live-agent",
            "lane/live",
            wt_live.to_str(),
            &[],
            &["src/live_lane.rs".into()],
            &[],
        )
        .unwrap();
        assert!(live_claim.expires_at_ms.is_some());

        // Inject two legacy claims (no `expires_at_ms`, `owner_pid`, `owner_proc_start_ns`, `session_id`):
        // one expired >4h ago and one pointing to a deleted worktree directory.
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor_str).unwrap();
        let claims_path = lanes_dir.join(CLAIMS_FILE);
        let now = now_epoch_ms();
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&claims_path).unwrap()).unwrap();
        let lanes_arr = raw["lanes"].as_array_mut().unwrap();
        lanes_arr.push(serde_json::json!({
            "agent_id": "legacy-expired",
            "branch": "lane/expired",
            "worktree_path": wt_expired.to_string_lossy(),
            "sparse_cone": [],
            "claimed_files": ["src/expired.rs"],
            "claimed_symbols": [],
            "updated_at_ms": now.saturating_sub(LANE_CLAIM_TTL_MS + 60_000)
        }));
        lanes_arr.push(serde_json::json!({
            "agent_id": "legacy-deleted",
            "branch": "lane/deleted",
            "worktree_path": wt_parent.path().join("no-longer-exists").to_string_lossy(),
            "sparse_cone": [],
            "claimed_files": ["src/deleted.rs"],
            "claimed_symbols": [],
            "updated_at_ms": now
        }));
        fs::write(&claims_path, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();

        // Read-only `list_live_lanes` excludes both legacy zombies without mutating claims.json.
        let live_only = list_live_lanes(anchor_str).unwrap();
        assert_eq!(live_only.len(), 1, "{live_only:?}");
        assert_eq!(live_only[0].agent_id, "live-agent");
        assert_eq!(list_lanes(anchor_str).unwrap().len(), 3);

        // `insights::claims::read_unified` surfaces the live lane as Declared (`lane:<agent_id>`)
        // and excludes the expired / deleted-worktree legacy lanes.
        let unified = crate::insights::claims::read_unified(anchor, now).unwrap();
        assert_eq!(unified.rows.len(), 1, "{unified:?}");
        assert_eq!(unified.rows[0].path, "src/live_lane.rs");
        assert_eq!(
            unified.rows[0].source,
            crate::insights::claims::ClaimSource::Declared
        );
        assert_eq!(unified.rows[0].run_id.as_deref(), Some("lane:live-agent"));

        // Lazy compaction on write prunes the expired/deleted rows from claims.json.
        register_or_update_lane(
            anchor_str,
            "second-live",
            "lane/expired",
            wt_expired.to_str(),
            &[],
            &["src/second.rs".into()],
            &[],
        )
        .unwrap();
        let persisted_ids: Vec<String> = list_lanes(anchor_str)
            .unwrap()
            .into_iter()
            .map(|l| l.agent_id)
            .collect();
        assert_eq!(persisted_ids, vec!["live-agent", "second-live"]);
    }

    #[test]
    fn radar_merges_file_claims_jsonl_into_layer1_conflicts() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path();
        let anchor_str = anchor.to_str().unwrap();

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_a = wt_parent.path().join("wt-a");
        let wt_b = wt_parent.path().join("wt-b");
        git(
            anchor,
            &["worktree", "add", "-b", "feat/a", wt_a.to_str().unwrap()],
        );
        git(
            anchor,
            &["worktree", "add", "-b", "feat/b", wt_b.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&wt_a);
        crate::test_support::trust_repo(&wt_b);

        crate::insights::claims::record_observed(
            &wt_a,
            "sess-a",
            "src/shared.rs",
            wt_a.to_str().unwrap(),
            crate::insights::claims::now_ms(),
        )
        .unwrap();
        register_or_update_lane(
            anchor_str,
            "lane-b",
            "feat/b",
            wt_b.to_str(),
            &[],
            &["src/shared.rs".into()],
            &[],
        )
        .unwrap();

        let radar = scan_parallel_agent_radar(anchor_str).unwrap();
        assert!(
            radar
                .claim_conflicts
                .iter()
                .any(|c| c.overlapping_files.iter().any(|p| p == "src/shared.rs")),
            "expected file-claims.jsonl + lane claim overlap in Layer 1: {radar:?}"
        );
    }

    /* ── a2a-bus: duplicate peers, pruning, provider-class fan-out, Cursor ── */

    fn live_row(kind: &str, pid: u32, cwd: &str) -> crate::insights::LiveSession {
        crate::insights::LiveSession {
            kind: kind.into(),
            pid,
            entrypoint: String::new(),
            status: "running".into(),
            cwd: cwd.into(),
            tree: None,
            run_id: None,
            parent_pid: None,
            session_id: None,
            proc_start: None,
            registry_cwd: None,
            start_us: None,
            is_caller: false,
            ide_hosted: false,
            terminal_session_id: None,
        }
    }

    fn obs_of(
        kind: &str,
        live: Vec<crate::insights::LiveSession>,
    ) -> crate::insights::live_sessions::Observation {
        vec![crate::insights::live_sessions::KindObservation {
            kind: kind.into(),
            ok: true,
            live,
            ..Default::default()
        }]
    }

    fn gone(_: u32, _: u128) -> crate::workbench::process_birth::Liveness {
        crate::workbench::process_birth::Liveness::Gone
    }

    fn peers_of(
        anchor: &str,
        obs: &crate::insights::live_sessions::Observation,
        tree: &dyn Fn(u32) -> Option<(u32, u64)>,
    ) -> Vec<ReconciledPeer> {
        list_reconciled_peers_with_tree(
            anchor,
            &[],
            obs,
            &gone,
            &|_, _| false,
            tree,
            &list_worktrees_lite,
        )
        .unwrap()
        .peers
    }

    /// A failed `git worktree list` is reported beside the peers, never folded into "no
    /// worktrees": the listing says it fell back to the repository metadata.
    #[test]
    fn a_failed_worktree_listing_is_reported_and_the_metadata_fallback_is_named() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let obs = obs_of("claude", Vec::new());
        let failing = |_: &str| -> Result<Vec<WorktreeInfo>, CommandError> {
            Err(CommandError::plain("git worktree list: shed under load"))
        };
        let listing = list_reconciled_peers_with_tree(
            anchor,
            &[],
            &obs,
            &gone,
            &|_, _| false,
            &|_| None,
            &failing,
        )
        .unwrap();
        assert!(!listing.worktrees_ok);
        assert!(
            listing
                .worktrees_error
                .as_deref()
                .is_some_and(|e| e.contains("shed under load")),
            "{listing:?}"
        );
        assert_eq!(listing.worktrees_source, "metadata");
        assert!(listing.scan_ok, "{listing:?}");

        let answered = list_reconciled_peers_with_tree(
            anchor,
            &[],
            &obs,
            &gone,
            &|_, _| false,
            &|_| None,
            &list_worktrees_lite,
        )
        .unwrap();
        assert!(answered.worktrees_ok);
        assert_eq!(answered.worktrees_source, "git");
        assert!(answered.worktrees_error.is_none());
    }

    /// A peer that is absent from a scan that could not observe its kind, with no process of its
    /// own seen gone, could not be looked at: `unknown`, never `exited`. A peer whose own process
    /// was probed gone is still `exited`.
    #[test]
    fn a_peer_of_a_kind_the_scan_could_not_observe_is_unknown_not_exited() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let unseen = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "codex".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("1a2b3c4d-0000-4000-8000-00000000000a".into()),
                worktree_path: anchor.into(),
                ..Default::default()
            },
        )
        .unwrap();
        let probed = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "codex".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("1a2b3c4d-0000-4000-8000-00000000000b".into()),
                worktree_path: anchor.into(),
                pid: Some(4_000_001),
                proc_start_ns: Some(1),
                ..Default::default()
            },
        )
        .unwrap();
        let saved = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "codex".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("1a2b3c4d-0000-4000-8000-00000000000c".into()),
                worktree_path: anchor.into(),
                ..Default::default()
            },
        )
        .unwrap();
        let has_transcript =
            |_: &str, sid: &str| sid.eq_ignore_ascii_case("1a2b3c4d-0000-4000-8000-00000000000c");
        let obs = vec![crate::insights::live_sessions::KindObservation {
            kind: "codex".into(),
            ok: false,
            error: "the process table could not be scanned: EPERM".into(),
            ..Default::default()
        }];
        let listing = list_reconciled_peers_with_tree(
            anchor,
            &[],
            &obs,
            &gone,
            &has_transcript,
            &|_| None,
            &list_worktrees_lite,
        )
        .unwrap();
        assert!(!listing.scan_ok);
        assert!(listing
            .scan_error
            .as_deref()
            .is_some_and(|e| e.contains("EPERM")));
        let by_id = |id: &str| {
            listing
                .peers
                .iter()
                .find(|p| p.record.peer_id == id)
                .unwrap_or_else(|| panic!("{id} missing: {listing:?}"))
        };
        let unseen_row = by_id(&unseen.peer_id);
        assert_eq!(unseen_row.liveness, "unknown", "{unseen_row:?}");
        assert!(unseen_row
            .liveness_reason
            .as_deref()
            .is_some_and(|r| r.contains("could not be observed")));
        assert_eq!(by_id(&probed.peer_id).liveness, "exited");
        // A saved transcript keeps it a send target (`requires_resume`), with the gap named.
        let saved_row = by_id(&saved.peer_id);
        assert_eq!(saved_row.liveness, "resumable", "{saved_row:?}");
        assert!(saved_row
            .liveness_reason
            .as_deref()
            .is_some_and(|r| r.contains("not verified stopped")));

        // The same records under a scan that did observe codex: absent means exited.
        let seen = obs_of("codex", Vec::new());
        let observed = list_reconciled_peers_with_tree(
            anchor,
            &[],
            &seen,
            &gone,
            &|_, _| false,
            &|_| None,
            &list_worktrees_lite,
        )
        .unwrap();
        let row = observed
            .peers
            .iter()
            .find(|p| p.record.peer_id == unseen.peer_id)
            .unwrap();
        assert_eq!(row.liveness, "exited");
    }

    /// A hook records its parent pid, which is a shell between it and the agent when the hook
    /// runs under `sh -c`. The scan sees the agent. They are one session.
    #[test]
    fn a_hook_record_whose_pid_is_the_scanned_sessions_ancestor_is_one_peer_not_two() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let me = std::process::id();
        let (ppid, _) = crate::sysload::procscan::parent_of(me as i32).expect("own parent");
        let record = upsert_peer(
            anchor,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("0f0e0d0c-0b0a-4909-8807-060504030201".into()),
                worktree_path: anchor.into(),
                pid: Some(ppid as u32),
                ..Default::default()
            },
        )
        .unwrap();
        let obs = obs_of("claude", vec![live_row("claude", me, anchor)]);
        let reconciled =
            list_reconciled_peers_from_observation(anchor, &[], &obs, &gone, &|_, _| false)
                .unwrap();
        let claude: Vec<&ReconciledPeer> = reconciled
            .iter()
            .filter(|p| p.record.provider == "claude")
            .collect();
        assert_eq!(claude.len(), 1, "one session, one peer: {reconciled:?}");
        assert_eq!(claude[0].record.peer_id, record.peer_id);
        assert_eq!(
            claude[0].liveness, "live",
            "a live session is never shown behind an exited record"
        );
    }

    #[test]
    fn a_hook_record_that_is_a_descendant_or_ancestor_covers_only_the_session_it_belongs_to() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        // 4000 -> 5001 (session) -> 5002 (nested session) -> 5003 (shell).
        let tree = |pid: u32| match pid {
            4000 => Some((900, 10)),
            5001 => Some((4000, 20)),
            5002 => Some((5001, 30)),
            5003 => Some((5002, 40)),
            _ => None,
        };
        let obs = obs_of(
            "claude",
            vec![
                live_row("claude", 5001, anchor),
                live_row("claude", 5002, anchor),
            ],
        );
        let register = |sid: &str, pid: u32| {
            upsert_peer(
                anchor,
                PeerUpsert {
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(sid.into()),
                    worktree_path: anchor.into(),
                    pid: Some(pid),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        // A shell under the nested session belongs to the nested session only.
        let shell = register("11111111-1111-4111-8111-111111111111", 5003);
        let found = peers_of(anchor, &obs, &tree);
        let pids: Vec<Option<u32>> = found.iter().map(|p| p.record.pid).collect();
        assert!(
            pids.contains(&Some(5001)),
            "the parent session stays visible: {found:?}"
        );
        assert!(
            !pids.contains(&Some(5002)),
            "the nested session is the shell's: {found:?}"
        );
        assert_eq!(
            found
                .iter()
                .find(|p| p.record.peer_id == shell.peer_id)
                .unwrap()
                .liveness,
            "live"
        );
        // An ancestor record reaches the parent session but stops at the nested one.
        deregister_peer(anchor, &shell.peer_id).unwrap();
        let ancestor = register("22222222-2222-4222-8222-222222222222", 4000);
        let found = peers_of(anchor, &obs, &tree);
        let pids: Vec<Option<u32>> = found.iter().map(|p| p.record.pid).collect();
        assert!(!pids.contains(&Some(5001)), "{found:?}");
        assert!(
            pids.contains(&Some(5002)),
            "the nested session stays visible: {found:?}"
        );
        assert_eq!(
            found
                .iter()
                .find(|p| p.record.peer_id == ancestor.peer_id)
                .unwrap()
                .liveness,
            "live"
        );
    }

    #[test]
    fn a_reused_pid_that_started_after_the_session_is_not_its_record() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        // Pid 6000 is the session's parent by the table but started after it: a reused pid.
        let tree = |pid: u32| match pid {
            5001 => Some((6000, 20)),
            6000 => Some((1, 900)),
            _ => None,
        };
        upsert_peer(
            anchor,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("33333333-3333-4333-8333-333333333333".into()),
                worktree_path: anchor.into(),
                pid: Some(6000),
                ..Default::default()
            },
        )
        .unwrap();
        let obs = obs_of("claude", vec![live_row("claude", 5001, anchor)]);
        let found = peers_of(anchor, &obs, &tree);
        assert!(
            found
                .iter()
                .any(|p| p.record.pid == Some(5001) && p.liveness == "live"),
            "the scanned session must stay its own peer: {found:?}"
        );
    }

    /// Another provider's, or another worktree's, record is never related by pid alone.
    #[test]
    fn a_related_pid_in_another_provider_or_worktree_does_not_cover_a_session() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let tree = |pid: u32| match pid {
            5001 => Some((4000, 20)),
            4000 => Some((1, 10)),
            _ => None,
        };
        upsert_peer(
            anchor,
            PeerUpsert {
                provider: "codex".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("44444444-4444-4444-8444-444444444444".into()),
                worktree_path: anchor.into(),
                pid: Some(4000),
                ..Default::default()
            },
        )
        .unwrap();
        let obs = obs_of("claude", vec![live_row("claude", 5001, anchor)]);
        let found = peers_of(anchor, &obs, &tree);
        assert!(
            found
                .iter()
                .any(|p| p.record.pid == Some(5001) && p.record.provider == "claude"),
            "{found:?}"
        );
    }

    fn peer_json(
        id: &str,
        provider: &str,
        pid: Option<u32>,
        start_ns: Option<u64>,
        updated: u64,
    ) -> serde_json::Value {
        let mut v = serde_json::json!({
            "peer_id": id,
            "provider": provider,
            "surface": "external_cli",
            "worktree_path": "/w",
            "turn_state": "idle",
            "updated_at_ms": updated,
        });
        if let Some(p) = pid {
            v["pid"] = p.into();
        }
        if let Some(s) = start_ns {
            v["proc_start_ns"] = s.into();
        }
        v
    }

    /// `pid`, a recorded start that is `behind_secs` earlier than the process's real one (what a
    /// clock step does to a Linux start stamp), and optionally its real identity.
    fn own_process_json(behind_secs: u64, with_identity: bool) -> (u32, serde_json::Value) {
        let me = std::process::id();
        let stamp = crate::workbench::process_birth::stamp(me).expect("own stamp");
        let mut v = serde_json::json!({
            "pid": me,
            "start": stamp.start_ns - behind_secs * 1_000_000_000,
        });
        if with_identity {
            v["identity"] = stamp.identity.into();
        }
        (me, v)
    }

    /// The defect: a live agent whose recorded start the wall clock has since moved away from
    /// (600 s here, past any window) read as a PID reuse and lost its lane. The creation
    /// identity recorded beside the start answers instead; without one the start stamp still
    /// decides, so a genuine reuse is still caught.
    #[test]
    fn a_lane_owner_with_a_creation_identity_stays_live_when_its_start_stamp_has_moved() {
        let lane = |owner: &serde_json::Value, identity: Option<&str>| -> AgentLaneClaim {
            let mut v = serde_json::json!({
                "agent_id": "claude:a", "branch": "main", "worktree_path": null,
                "sparse_cone": [], "claimed_files": [], "claimed_symbols": [],
                "updated_at_ms": 1,
                "owner_pid": owner["pid"], "owner_proc_start_ns": owner["start"],
            });
            if let Some(id) = identity {
                v["owner_proc_identity"] = id.into();
            }
            serde_json::from_value(v).unwrap()
        };
        let (_, moved) = own_process_json(600, true);
        let identity = moved["identity"].as_str().unwrap().to_string();
        assert!(
            is_lane_structurally_live_with_peers(&lane(&moved, Some(&identity)), &[]),
            "a live owner with its identity must keep its lane"
        );
        assert!(
            !is_lane_structurally_live_with_peers(&lane(&moved, None), &[]),
            "a legacy claim is still judged by its start stamp (PID reuse caught)"
        );
        assert!(
            !is_lane_structurally_live_with_peers(
                &lane(&moved, Some(&format!("{identity}0"))),
                &[]
            ),
            "another process's identity on this PID is a reuse"
        );
    }

    #[test]
    fn a_peer_with_a_creation_identity_is_not_provably_dead_when_its_start_stamp_has_moved() {
        let peer = |owner: &serde_json::Value, with_identity: bool| -> PeerRecord {
            let mut v = peer_json(
                "claude:a",
                "claude",
                owner["pid"].as_u64().map(|p| p as u32),
                owner["start"].as_u64(),
                1,
            );
            if with_identity {
                v["proc_identity"] = owner["identity"].clone();
            }
            serde_json::from_value(v).unwrap()
        };
        let (_, moved) = own_process_json(600, true);
        assert!(!peer_provably_dead(&peer(&moved, true)));
        assert!(
            peer_provably_dead(&peer(&moved, false)),
            "without an identity the stale start stamp still reads as a reuse"
        );
    }

    #[test]
    fn a_peer_update_that_moves_the_process_clears_the_identity_it_cannot_vouch_for() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let sid = "66666666-6666-4666-8666-666666666666";
        let upsert = |pid: Option<u32>, start: Option<u64>, identity: Option<&str>| {
            upsert_peer(
                anchor,
                PeerUpsert {
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(sid.into()),
                    worktree_path: anchor.into(),
                    pid,
                    proc_start_ns: start,
                    proc_identity: identity.map(str::to_string),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        let first = upsert(Some(4242), Some(10), Some("linux:boot:4242:10"));
        assert_eq!(first.proc_identity.as_deref(), Some("linux:boot:4242:10"));
        // A heartbeat that names no process keeps the whole unit.
        assert_eq!(
            upsert(None, None, None).proc_identity.as_deref(),
            Some("linux:boot:4242:10")
        );
        // The same pid and start restated without an identity keeps it too.
        assert_eq!(
            upsert(Some(4242), Some(10), None).proc_identity.as_deref(),
            Some("linux:boot:4242:10")
        );
        // A new start for the pid is another process: the old identity must not survive.
        assert_eq!(upsert(Some(4242), Some(99), None).proc_identity, None);
        let again = upsert(Some(4242), Some(99), Some("linux:boot:4242:99"));
        assert_eq!(again.proc_identity.as_deref(), Some("linux:boot:4242:99"));
        // A different pid with no identity clears it.
        let moved = upsert(Some(5151), None, None);
        assert_eq!(moved.pid, Some(5151));
        assert_eq!(moved.proc_identity, None);
    }

    #[test]
    fn the_creation_identity_round_trips_and_older_or_newer_files_still_load() {
        let with: PeerRecord = serde_json::from_value({
            let mut v = peer_json("claude:a", "claude", Some(7), Some(9), 1);
            v["proc_identity"] = "linux:b:7:9".into();
            v["a_field_a_newer_build_wrote"] = true.into();
            v
        })
        .expect("an unknown key never fails the record");
        assert_eq!(with.proc_identity.as_deref(), Some("linux:b:7:9"));
        let echoed = serde_json::to_value(&with).unwrap();
        assert_eq!(echoed["proc_identity"], "linux:b:7:9");
        let without: PeerRecord =
            serde_json::from_value(peer_json("claude:a", "claude", Some(7), Some(9), 1)).unwrap();
        assert_eq!(without.proc_identity, None);
        assert!(
            serde_json::to_value(&without)
                .unwrap()
                .get("proc_identity")
                .is_none(),
            "an absent identity is not written, so older readers see the file they know"
        );
        let lane: AgentLaneClaim = serde_json::from_value(serde_json::json!({
            "agent_id": "a", "branch": "b", "worktree_path": null, "sparse_cone": [],
            "claimed_files": [], "claimed_symbols": [], "updated_at_ms": 1,
            "owner_proc_identity": "linux:b:7:9"
        }))
        .unwrap();
        assert_eq!(lane.owner_proc_identity.as_deref(), Some("linux:b:7:9"));
    }

    #[test]
    fn a_lane_owner_is_bound_with_the_process_its_identity_was_observed_for() {
        let me = std::process::id();
        let here = crate::workbench::process_birth::stamp(me).unwrap();
        let peer = LaneOwnerFromPeer {
            pid: Some(31),
            start_ns: Some(32),
            identity: Some("linux:b:31:32".into()),
            session_id: None,
        };
        // No pid named: the peer's whole unit.
        assert_eq!(
            bind_lane_owner(None, None, &peer),
            (Some(31), Some(32), Some("linux:b:31:32".to_string()))
        );
        // A pid named: observed together with its own identity, never the peer's.
        assert_eq!(
            bind_lane_owner(Some(me), None, &peer),
            (Some(me), Some(here.start_ns), Some(here.identity.clone()))
        );
        // A caller-supplied pid and start: nothing was observed for that pair.
        assert_eq!(
            bind_lane_owner(Some(me), Some(5), &peer),
            (Some(me), Some(5), None)
        );
        // A caller-supplied start with the peer's pid: the peer's identity is not vouched for.
        assert_eq!(
            bind_lane_owner(None, Some(5), &peer),
            (Some(31), Some(5), None)
        );
    }

    #[test]
    fn a_peer_write_prunes_old_provably_dead_records_and_keeps_everything_else() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        fs::create_dir_all(&lanes_dir).unwrap();
        let now = now_epoch_ms();
        let old = now - PEER_PRUNE_AFTER_MS - 60_000;
        let me = std::process::id();
        let my_start = crate::workbench::process_birth::started_unix_nanos(me).expect("own start");
        let state = serde_json::json!({ "peers": [
            // Old, process gone: pruned.
            peer_json("claude:old-dead", "claude", Some(2_000_000_000), Some(1), old),
            // Old but its process is alive: kept.
            peer_json("claude:old-alive", "claude", Some(me), Some(my_start), old),
            // Old but nothing proves it dead (no pid): kept.
            peer_json("claude:old-unproven", "claude", None, None, old),
            // Dead but recent: kept until it is a day old.
            peer_json("claude:new-dead", "claude", Some(2_000_000_000), Some(1), now - 60_000),
        ]});
        fs::write(
            lanes_dir.join(PEERS_FILE),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();
        upsert_peer(
            anchor,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("55555555-5555-4555-8555-555555555555".into()),
                worktree_path: anchor.into(),
                ..Default::default()
            },
        )
        .unwrap();
        let written: PeersState =
            read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024).unwrap();
        let ids: BTreeSet<&str> = written.peers.iter().map(|p| p.peer_id.as_str()).collect();
        assert!(!ids.contains("claude:old-dead"), "{ids:?}");
        for kept in ["claude:old-alive", "claude:old-unproven", "claude:new-dead"] {
            assert!(ids.contains(kept), "{kept} must be kept: {ids:?}");
        }
        assert!(
            ids.contains("claude:55555555-5555-4555-8555-555555555555"),
            "{ids:?}"
        );
    }

    #[test]
    fn pruning_probes_only_old_records_never_the_one_written_and_is_bounded() {
        let now = 10 * PEER_PRUNE_AFTER_MS;
        let mut peers: Vec<PeerRecord> = (0..(MAX_PRUNE_PROBES + 8))
            .map(|i| {
                serde_json::from_value(peer_json(
                    &format!("claude:dead-{i:03}"),
                    "claude",
                    None,
                    None,
                    1,
                ))
                .unwrap()
            })
            .collect();
        peers.push(
            serde_json::from_value(peer_json("claude:fresh", "claude", None, None, now - 1))
                .unwrap(),
        );
        let probed = std::cell::Cell::new(0usize);
        prune_dead_peers(&mut peers, "claude:dead-000", now, &|_| {
            probed.set(probed.get() + 1);
            true
        });
        assert_eq!(
            probed.get(),
            MAX_PRUNE_PROBES,
            "the probe budget is the bound"
        );
        assert!(
            peers.iter().any(|p| p.peer_id == "claude:fresh"),
            "recent record is not probed"
        );
        assert!(
            peers.iter().any(|p| p.peer_id == "claude:dead-000"),
            "the written record is kept"
        );
        assert_eq!(
            peers.len(),
            9,
            "unprobed old records wait for a later write"
        );
    }

    #[test]
    fn dead_records_sorted_after_a_full_budget_of_kept_ones_are_still_reached() {
        // The registry is sorted by id; resumable records (kept: they have a transcript) sort
        // first and fill the whole probe budget. Successive writes must still reach the dead ones.
        let day = PEER_PRUNE_AFTER_MS;
        let record = |id: String| -> PeerRecord {
            serde_json::from_value(peer_json(&id, "claude", None, None, 1)).unwrap()
        };
        let mut peers: Vec<PeerRecord> = (0..(MAX_PRUNE_PROBES + 8))
            .map(|i| record(format!("claude:a-resumable-{i:03}")))
            .chain((0..8).map(|i| record(format!("claude:z-dead-{i}"))))
            .collect();
        peers.sort_by(|a, b| a.peer_id.cmp(&b.peer_id));
        let is_dead = |p: &PeerRecord| p.peer_id.starts_with("claude:z-dead-");
        let total = peers.len();
        let writes = total.div_ceil(MAX_PRUNE_PROBES);
        let base = 10 * day;
        for w in 0..writes as u64 {
            prune_dead_peers(&mut peers, "claude:none", base + w * 1000, &is_dead);
        }
        let left: Vec<&str> = peers
            .iter()
            .map(|p| p.peer_id.as_str())
            .filter(|id| id.starts_with("claude:z-dead-"))
            .collect();
        assert!(left.is_empty(), "dead records never probed: {left:?}");
        assert_eq!(
            peers.len(),
            MAX_PRUNE_PROBES + 8,
            "every kept record survives"
        );
    }

    #[test]
    fn prune_windows_in_successive_seconds_tile_the_old_records() {
        for candidates in [1usize, 5, MAX_PRUNE_PROBES, MAX_PRUNE_PROBES + 1, 195, 1000] {
            let writes = candidates.div_ceil(MAX_PRUNE_PROBES);
            let mut seen = vec![false; candidates];
            for w in 0..writes as u64 {
                let start = prune_window_start(7_000_000 + w * 1000, candidates);
                for k in 0..candidates.min(MAX_PRUNE_PROBES) {
                    seen[(start + k) % candidates] = true;
                }
            }
            assert!(
                seen.iter().all(|s| *s),
                "{candidates} candidates not covered in {writes} writes"
            );
        }
    }

    #[test]
    fn a_resumable_peer_reports_how_long_it_has_been_idle() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        fs::create_dir_all(&lanes_dir).unwrap();
        let three_days = 3 * 24 * 60 * 60 * 1000 + 5 * 60 * 60 * 1000;
        let mut rec = peer_json(
            "claude:resumable",
            "claude",
            Some(2_000_000_000),
            Some(1),
            now_epoch_ms() - three_days,
        );
        rec["provider_session_id"] = "66666666-6666-4666-8666-666666666666".into();
        rec["worktree_path"] = anchor.into();
        fs::write(
            lanes_dir.join(PEERS_FILE),
            serde_json::to_vec(&serde_json::json!({ "peers": [rec] })).unwrap(),
        )
        .unwrap();
        let found = list_reconciled_peers_with(anchor, &[], &gone, &|_, _| true).unwrap();
        let p = found
            .iter()
            .find(|p| p.record.peer_id == "claude:resumable")
            .unwrap();
        assert_eq!(p.liveness, "resumable");
        assert_eq!(p.liveness_reason.as_deref(), Some("last active 3d 5h ago"));
    }

    /// Windows gives a start in tenths of a microsecond, which the scan rounds down.
    #[test]
    fn a_scanned_process_has_the_start_its_own_caller_reads() {
        let (us, exact) = (1_766_448_000_123_456, 1_766_448_000_123_456_700);
        assert_eq!(scanned_start_ns(7, us, |_| Some(exact)), exact);
        let whole = us * 1_000;
        assert_eq!(scanned_start_ns(7, us, |_| Some(whole)), whole);
        // The process is gone, or its number belongs to another one by now.
        assert_eq!(scanned_start_ns(7, us, |_| None), whole);
        assert_eq!(scanned_start_ns(7, us, |_| Some(exact + 1_000)), whole);

        let me = std::process::id();
        let mine = crate::workbench::process_birth::started_unix_nanos(me).unwrap();
        let scanned = scanned_start_ns(
            me,
            mine / 1_000,
            crate::workbench::process_birth::started_unix_nanos,
        );
        assert_eq!(scanned, mine);
    }

    fn reconciled(id: &str, provider: &str, liveness: &str, role: Option<&str>) -> ReconciledPeer {
        let mut v = peer_json(id, provider, None, None, 1);
        if let Some(r) = role {
            v["role"] = r.into();
        }
        v["liveness"] = liveness.into();
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn provider_class_selects_every_live_peer_of_that_provider_except_the_sender() {
        let peers = vec![
            reconciled("agy:a", "agy", "live", None),
            reconciled("agy:b", "antigravity", "live", None),
            reconciled("agy:sender", "agy", "live", None),
            reconciled("agy:gone", "agy", "exited", None),
            reconciled("agy:old", "agy", "resumable", None),
            reconciled("claude:x", "claude", "live", None),
        ];
        let ids = |sel: &str, from: &str| -> Vec<String> {
            resolve_provider_class(&peers, sel, from)
                .unwrap()
                .into_iter()
                .map(|p| p.record.peer_id)
                .collect()
        };
        assert_eq!(ids("provider:agy", "agy:sender"), ["agy:a", "agy:b"]);
        assert_eq!(
            ids(" Provider:Antigravity ", "agy:sender"),
            ["agy:a", "agy:b"]
        );
        assert_eq!(ids("provider:claude", "agy:sender"), ["claude:x"]);
        // A sender that writes under a role only it holds is left out as that peer. One that
        // shares the role is not: the others who hold it are peers like any other.
        let mut with_role = vec![
            reconciled("claude:1", "claude", "live", Some("planner")),
            reconciled("claude:2", "claude", "live", None),
        ];
        let got = resolve_provider_class(&with_role, "provider:claude", "planner").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].record.peer_id, "claude:2");
        with_role[1].record.role = Some("planner".into());
        let got = resolve_provider_class(&with_role, "provider:claude", "claude:1").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].record.peer_id, "claude:2");
        // A bare provider name is still ambiguous, not a fan-out.
        assert!(matches!(
            resolve_target_from_list(&peers, "agy"),
            Err(PeerResolutionError::AmbiguousPeer { .. })
        ));
    }

    #[test]
    fn provider_class_with_nobody_to_reach_is_a_clear_error_never_silence() {
        let peers = vec![
            reconciled("agy:sender", "agy", "live", None),
            reconciled("agy:gone", "agy", "exited", None),
        ];
        for (sel, provider) in [("provider:agy", "agy"), ("provider:codex", "codex")] {
            let err = resolve_provider_class(&peers, sel, "agy:sender").unwrap_err();
            assert_eq!(
                err,
                PeerResolutionError::NoLiveProviderPeers {
                    target: sel.into(),
                    provider: provider.into()
                }
            );
            let message = err.into_command_error().into_message();
            assert!(message.starts_with("no_live_provider_peers:"), "{message}");
            assert!(message.contains("nothing was sent"), "{message}");
        }
        assert!(provider_class_of("provider:").is_none());
        assert!(provider_class_of("agy").is_none());
        assert!(provider_class_of("providers:agy").is_none());
        assert!(matches!(
            resolve_provider_class(&peers, "provider:", "x"),
            Err(PeerResolutionError::NotFound { .. })
        ));
    }

    #[test]
    fn provider_class_fan_out_is_capped_loudly_at_thirty_two() {
        let many = |n: usize| -> Vec<ReconciledPeer> {
            (0..n)
                .map(|i| reconciled(&format!("agy:{i:02}"), "agy", "live", None))
                .collect()
        };
        assert_eq!(
            resolve_provider_class(&many(MAX_FANOUT_TARGETS), "provider:agy", "x")
                .unwrap()
                .len(),
            32
        );
        let err =
            resolve_provider_class(&many(MAX_FANOUT_TARGETS + 1), "provider:agy", "x").unwrap_err();
        assert_eq!(
            err,
            PeerResolutionError::TooManyTargets {
                target: "provider:agy".into(),
                matched: 33,
                cap: 32
            }
        );
        assert!(err
            .into_command_error()
            .into_message()
            .starts_with("too_many_targets:"));
    }

    /// A scanned Cursor session is the provider `cursor`, as the hook path records it, and a
    /// stored hook record of that provider is matched by name in any case.
    #[test]
    fn a_scanned_cursor_session_is_the_cursor_provider_the_hook_path_records() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let mut app = live_row("cursor", 7001, anchor);
        app.ide_hosted = true;
        let obs = obs_of("cursor", vec![app, live_row("cursor", 7002, anchor)]);
        let found = peers_of(anchor, &obs, &|_| None);
        let cursor: Vec<&ReconciledPeer> = found
            .iter()
            .filter(|p| p.record.provider == "cursor")
            .collect();
        assert_eq!(cursor.len(), 2, "{found:?}");
        let by_pid = |pid: u32| cursor.iter().find(|p| p.record.pid == Some(pid)).unwrap();
        assert_eq!(by_pid(7001).record.surface, "ide");
        assert_eq!(by_pid(7002).record.surface, "external_cli");
        assert_eq!(by_pid(7002).record.peer_id, "cursor:pid-7002");
        assert!(providers_match("Cursor", "cursor"));
        assert_eq!(canonical_provider("cursor"), "cursor");
        assert_eq!(
            resolve_provider_class(&found, "provider:cursor", "x")
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn rich_peer_metadata_deregister_as_lanes_dir_security_and_pid_reuse_safety() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path();
        let anchor_str = anchor.to_str().unwrap();

        let p_a = upsert_peer_with_meta(
            anchor_str,
            PeerRichUpsert {
                base: PeerUpsert {
                    provider: "claude".into(),
                    surface: "terminal".into(),
                    provider_session_id: Some(S_A.into()),
                    worktree_path: anchor_str.into(),
                    branch: Some("main".into()),
                    role: Some("implementer".into()),
                    auto_wake: Some(true),
                    pid: Some(std::process::id()),
                    proc_start_ns: Some(123_456_000),
                    ..Default::default()
                },
                capabilities: Some(PeerCapabilities {
                    supports_idle_wake: true,
                    ungated: false,
                    gating_label: Some("hook_gated".into()),
                    idle_wake_label: Some("asyncRewake".into()),
                    max_continuations: Some(3),
                }),
                model: Some("claude-opus-4-5".into()),
                availability: Some("busy".into()),
                current_task_id: Some("task-42".into()),
                current_task_summary: Some("Implementing A2A bus".into()),
                workspace_paths: Some(vec![anchor_str.into(), "/tmp/other".into()]),
                artifact_dir: Some("/tmp/brain/123".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(p_a.model.as_deref(), Some("claude-opus-4-5"));
        assert_eq!(p_a.availability.as_deref(), Some("busy"));
        assert_eq!(p_a.current_task_id.as_deref(), Some("task-42"));
        assert_eq!(p_a.workspace_paths.len(), 2);
        assert!(p_a
            .capabilities
            .as_ref()
            .is_some_and(|c| c.supports_idle_wake));

        // Invalid availability is refused.
        assert!(upsert_peer_with_meta(
            anchor_str,
            PeerRichUpsert {
                base: peer_update(anchor_str, Some(S_B)),
                availability: Some("offline".into()),
                ..Default::default()
            }
        )
        .is_err());

        // Cross-session deregistration is refused while owning session succeeds.
        let denied = deregister_peer_as(
            anchor_str,
            &p_a.peer_id,
            PeerWriter::Session {
                provider_session_id: S_B.into(),
            },
        );
        assert!(matches!(denied, Err(PeerWriteError::SessionMismatch)));
        let denied_unproven = deregister_peer_as(anchor_str, S_A, PeerWriter::Unproven);
        assert!(matches!(
            denied_unproven,
            Err(PeerWriteError::OwnedByAnotherSession { .. })
        ));
        assert_eq!(stored_peers(anchor_str).len(), 1);

        // Enforce 0700 + !is_symlink on lanes_dir.
        #[cfg_attr(not(unix), allow(unused_variables))]
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor_str).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let mode = fs::symlink_metadata(&lanes_dir).unwrap().mode() & 0o777;
            assert_eq!(mode, 0o700, "lanes_dir must be 0700, got {mode:o}");
        }

        // Dead peer whose PID (999111) was recycled by a brand-new live `agy` process
        // with a different `start_us` must NOT mask the new live process, and the
        // synthesized ReconciledPeer must carry `proc_start_ns = start_us * 1000`.
        let recycled_pid = 999_111u32;
        upsert_peer(
            anchor_str,
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(S_B.into()),
                worktree_path: anchor_str.into(),
                pid: Some(recycled_pid),
                proc_start_ns: Some(1_000_000),
                ..Default::default()
            },
        )
        .unwrap();

        let obs = vec![crate::insights::live_sessions::KindObservation {
            kind: "antigravity".into(),
            ok: true,
            live: vec![crate::insights::LiveSession {
                kind: "antigravity".into(),
                pid: recycled_pid,
                entrypoint: String::new(),
                status: "running".into(),
                cwd: anchor_str.into(),
                tree: None,
                run_id: None,
                parent_pid: None,
                session_id: None,
                proc_start: None,
                registry_cwd: None,
                start_us: Some(55_555),
                is_caller: false,
                ide_hosted: true,
                terminal_session_id: None,
            }],
            ..Default::default()
        }];
        let reconciled = list_reconciled_peers_from_observation(
            anchor_str,
            &[],
            &obs,
            &|_pid, _birth| crate::workbench::process_birth::Liveness::Gone,
            &|_prov, _sid| false,
        )
        .unwrap();
        let new_agy = reconciled
            .iter()
            .find(|p| p.record.provider == "agy" && p.record.pid == Some(recycled_pid))
            .expect("recycled PID belonging to exited peer must not mask new live process");
        assert_eq!(new_agy.record.proc_start_ns, Some(55_555_000));
        assert_eq!(new_agy.record.branch.as_deref(), Some("main"));
        assert!(new_agy.record.capabilities.is_some());

        let removed = deregister_peer_as(
            anchor_str,
            &p_a.peer_id,
            PeerWriter::Session {
                provider_session_id: S_A.into(),
            },
        )
        .unwrap();
        assert_eq!(removed, vec![p_a.peer_id]);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_at_lanes_dir_is_refused() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path();
        let anchor_str = anchor.to_str().unwrap();
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor_str).unwrap();
        let decoy = tempfile::tempdir().unwrap();
        fs::create_dir_all(lanes_dir.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(decoy.path(), &lanes_dir).unwrap();

        let err = upsert_peer(anchor_str, peer_update(anchor_str, Some(S_A)))
            .expect_err("symlinked lanes_dir must be refused");
        assert!(err.into_message().contains("symlink"));
    }

    #[cfg(unix)]
    #[test]
    fn wt_branch_by_path_normalizes_symlinked_worktree_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let real_repo = tmp.path().join("real-repo");
        fs::create_dir_all(&real_repo).unwrap();
        git(&real_repo, &["init", "-q", "-b", "feat/symlink-branch"]);
        fs::write(real_repo.join("a.txt"), "hi\n").unwrap();
        git(&real_repo, &["add", "a.txt"]);
        git(
            &real_repo,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "init",
            ],
        );
        let link_repo = tmp.path().join("link-repo");
        std::os::unix::fs::symlink(&real_repo, &link_repo).unwrap();
        crate::test_support::trust_repo(&real_repo);
        crate::test_support::trust_repo(&link_repo);

        upsert_peer(
            real_repo.to_str().unwrap(),
            PeerUpsert {
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some(S_A.into()),
                worktree_path: link_repo.to_str().unwrap().into(),
                branch: None,
                ..Default::default()
            },
        )
        .unwrap();

        let reconciled = list_reconciled_peers_from_observation(
            real_repo.to_str().unwrap(),
            &[],
            &Vec::new(),
            &|_, _| crate::workbench::process_birth::Liveness::Gone,
            &|_, _| false,
        )
        .unwrap();
        assert_eq!(
            reconciled[0].record.branch.as_deref(),
            Some("feat/symlink-branch")
        );
    }

    #[test]
    fn handoff_lifecycle_pinning_filtered_threads_and_atomic_claim_transfer() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path();
        let anchor_str = anchor.to_str().unwrap();
        fs::write(anchor.join("src_a.rs"), "pub fn a() {}\n").unwrap();
        fs::write(anchor.join("src_b.rs"), "pub fn b() {}\n").unwrap();
        git(anchor, &["add", "src_a.rs", "src_b.rs"]);
        git(
            anchor,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                "seed",
            ],
        );

        let wt_parent = tempfile::tempdir().unwrap();
        let wt_a = wt_parent.path().join("wt-a");
        let wt_b = wt_parent.path().join("wt-b");
        git(
            anchor,
            &["worktree", "add", "-b", "feat/a", wt_a.to_str().unwrap()],
        );
        git(
            anchor,
            &["worktree", "add", "-b", "feat/b", wt_b.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&wt_a);
        crate::test_support::trust_repo(&wt_b);

        let from_peer = format!("claude:{S_A}");
        let to_peer = format!("agy:{S_B}");
        upsert_peer(
            anchor_str,
            PeerUpsert {
                provider: "claude".into(),
                surface: "terminal".into(),
                provider_session_id: Some(S_A.into()),
                worktree_path: wt_a.to_str().unwrap().into(),
                branch: Some("feat/a".into()),
                pid: Some(std::process::id()),
                proc_start_ns: crate::workbench::process_birth::started_unix_nanos(
                    std::process::id(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
        upsert_peer(
            anchor_str,
            PeerUpsert {
                provider: "agy".into(),
                surface: "ide".into(),
                provider_session_id: Some(S_B.into()),
                worktree_path: wt_b.to_str().unwrap().into(),
                branch: Some("feat/b".into()),
                pid: Some(std::process::id()),
                proc_start_ns: crate::workbench::process_birth::started_unix_nanos(
                    std::process::id(),
                ),
                ..Default::default()
            },
        )
        .unwrap();

        // Register lane claim for from_peer (owner_pid/session_id auto-bound from peers.json)
        // and record an Observed edit claim + dirty uncommitted edit in wt_a.
        let (lane_a, _) = register_or_update_lane_with_conflicts(
            anchor_str,
            &from_peer,
            "feat/a",
            wt_a.to_str(),
            &[],
            &["src_a.rs".into(), "src_b.rs".into()],
            &["fn_a".into()],
        )
        .unwrap();
        assert_eq!(lane_a.owner_pid, Some(std::process::id()));
        assert_eq!(lane_a.session_id.as_deref(), Some(S_A));

        crate::insights::claims::record_observed(
            &wt_a,
            S_A,
            "src_a.rs",
            wt_a.to_str().unwrap(),
            crate::insights::claims::now_ms().saturating_sub(1_000),
        )
        .unwrap();
        fs::write(wt_a.join("src_a.rs"), "pub fn a() { /* uncommitted */ }\n").unwrap();

        // Offer a handoff with transfer_claims = true.
        let (offered, offer_msg) = create_work_handoff(
            anchor_str,
            MessageOrigin::Agent,
            WorkHandoffOffer {
                handoff_id: Some("hoff-1".into()),
                title: "Finish src_a module".into(),
                summary: "Please wire src_a into tests".into(),
                from_peer: from_peer.clone(),
                to_peer: to_peer.clone(),
                worktree_path: Some(wt_b.to_str().unwrap().into()),
                branch: Some("feat/b".into()),
                files: vec!["src_a.rs".into()],
                symbols: vec!["fn_a".into()],
                acceptance: vec!["All unit tests pass".into()],
                verification_commands: vec!["cargo test".into()],
                task_id: Some("task-1".into()),
                transfer_claims: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(offered.status, HandoffStatus::Offered);
        assert_eq!(offer_msg.kind, "handoff");

        // Invalid transition: Offered -> Completed directly must fail!
        assert!(transition_work_handoff(
            anchor_str,
            MessageOrigin::Agent,
            &to_peer,
            "hoff-1",
            HandoffStatus::Completed,
            None,
            None,
        )
        .is_err());

        // Accept handoff -> atomically transfers claims across worktrees and warns on dirty src_a.rs.
        let (accepted, _) = transition_work_handoff(
            anchor_str,
            MessageOrigin::Agent,
            &to_peer,
            "hoff-1",
            HandoffStatus::Accepted,
            None,
            None,
        )
        .unwrap();
        assert_eq!(accepted.status, HandoffStatus::Accepted);
        assert_eq!(accepted.dirty_files_warning, vec!["src_a.rs"]);

        let lanes_after = list_lanes(anchor_str).unwrap();
        let l_from = lanes_after
            .iter()
            .find(|l| l.agent_id == from_peer)
            .unwrap();
        let l_to = lanes_after.iter().find(|l| l.agent_id == to_peer).unwrap();
        assert_eq!(l_from.claimed_files, vec!["src_b.rs"]);
        assert!(l_from.claimed_symbols.is_empty());
        assert_eq!(l_to.claimed_files, vec!["src_a.rs"]);
        assert_eq!(l_to.claimed_symbols, vec!["fn_a"]);

        // `file-claims.jsonl` must have revoked from_peer's Observed claim on src_a.rs.
        let fc =
            crate::insights::claims::read_for_worktree(&wt_a, crate::insights::claims::now_ms())
                .unwrap();
        assert!(!fc
            .rows
            .iter()
            .any(|r| r.path == "src_a.rs" && r.session_id.as_deref() == Some(S_A)));

        // Flood the bus with > MAX_BUS_MESSAGES ordinary broadcasts; the open handoff stays pinned!
        for i in 0..(MAX_BUS_MESSAGES + 20) {
            post_message(
                anchor_str,
                MessageOrigin::Agent,
                "agy:noise",
                None,
                "note",
                &format!("noise-{i}"),
                None,
            )
            .unwrap();
        }
        let filtered_handoffs = list_inbox_threads_filtered(
            anchor_str,
            InboxThreadFilter {
                kind: Some("handoff".into()),
                status: Some("open".into()),
                peer: Some(S_B.into()),
                limit: Some(5),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(filtered_handoffs.len(), 1);
        assert_eq!(filtered_handoffs[0].thread_key, "handoff-hoff-1");

        // Transition accepted -> in_progress -> completed.
        let (in_prog, _) = transition_work_handoff(
            anchor_str,
            MessageOrigin::Agent,
            &to_peer,
            "hoff-1",
            HandoffStatus::InProgress,
            None,
            None,
        )
        .unwrap();
        assert_eq!(in_prog.status, HandoffStatus::InProgress);
        let (done, _) = transition_work_handoff(
            anchor_str,
            MessageOrigin::Agent,
            &to_peer,
            "hoff-1",
            HandoffStatus::Completed,
            Some("Wired and verified"),
            Some("abc1234"),
        )
        .unwrap();
        assert_eq!(done.status, HandoffStatus::Completed);
        assert_eq!(done.result_summary.as_deref(), Some("Wired and verified"));
        assert_eq!(
            get_work_handoff(anchor_str, "hoff-1")
                .unwrap()
                .unwrap()
                .status,
            HandoffStatus::Completed
        );
        assert_eq!(
            list_work_handoffs(anchor_str, Some(S_A), Some(HandoffStatus::Completed))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn uuid_alias_ack_delivery_receipts_and_dead_owner_claim_expiry() {
        let anchor_dir = crate::test_support::git_repo();
        let anchor = anchor_dir.path();
        let anchor_str = anchor.to_str().unwrap();

        let from_peer = format!("claude:{S_A}");
        let to_peer = format!("agy:{S_B}");
        upsert_peer(
            anchor_str,
            PeerUpsert {
                provider: "agy".into(),
                surface: "ide".into(),
                provider_session_id: Some(S_B.into()),
                worktree_path: anchor_str.into(),
                pid: Some(999_888),
                proc_start_ns: Some(42),
                ..Default::default()
            },
        )
        .unwrap();

        let msg = post_peer_message(
            anchor_str,
            MessageOrigin::Agent,
            &from_peer,
            Some(&to_peer),
            None,
            "peer_message",
            "hello alias ack",
            None,
            Some("msg-alias-1"),
            1,
            6,
        )
        .unwrap();

        record_delivery_receipt(
            anchor_str,
            PeerDeliveryReceipt {
                msg_id: msg.msg_id.clone().unwrap(),
                recipient_peer: to_peer.clone(),
                delivery_outcome: "queued_for_hook_boundary".into(),
                mailbox_deposited: true,
                mailbox_sessions: Vec::new(),
                delivered_at_ms: Some(1_000),
                read_at_ms: None,
                read_by: None,
                updated_at_ms: 1_000,
            },
        )
        .unwrap();

        // Ack using raw UUID (not `agy:<uuid>`); both `read_unread_for_peer` for `agy:<uuid>`
        // and idempotent second ack as `agy:<uuid>` and `receipts.json` must recognize it!
        assert_eq!(
            ack_messages(anchor_str, S_B, &["msg-alias-1".into()]).unwrap(),
            1
        );
        assert_eq!(
            ack_messages(anchor_str, &to_peer, &["msg-alias-1".into()]).unwrap(),
            0
        );
        let unread =
            read_unread_for_peer(anchor_str, std::slice::from_ref(&to_peer), 0, None, true)
                .unwrap();
        assert!(unread.messages.is_empty());

        let receipts = get_delivery_receipts(anchor_str, Some("msg-alias-1"), Some(S_B)).unwrap();
        assert_eq!(receipts.len(), 1);
        assert!(receipts[0].read_at_ms.is_some());
        assert_eq!(receipts[0].read_by.as_deref(), Some(S_B));

        // Dead-owner claim bound to crashed/recycled pid 999_888 + proc_start_ns 42
        // must auto-expire in list_live_lanes and expire_dead_owner_lanes. It names that
        // process itself: a claim for a peer that has ended is not bound to its old one.
        let (dead_lane, _) = register_or_update_lane_with_owner(
            anchor_str,
            &to_peer,
            "main",
            Some(anchor_str),
            &[],
            &["dead_owner.rs".into()],
            &[],
            Some(999_888),
            Some(42),
            None,
        )
        .unwrap();
        assert_eq!(dead_lane.owner_pid, Some(999_888));
        assert_eq!(dead_lane.owner_proc_start_ns, Some(42));
        assert!(list_live_lanes(anchor_str).unwrap().is_empty());
        let expired = expire_dead_owner_lanes(anchor_str).unwrap();
        assert_eq!(expired, vec![to_peer]);
        assert!(list_lanes(anchor_str).unwrap().is_empty());
    }

    #[test]
    fn bus_files_read_legacy_unversioned_stamp_v1_and_refuse_future_versions() {
        let dir = crate::codeintel::tests::repo_with_one_generation();
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_str().unwrap();
        let (_, lanes_dir) = lanes_dir_for_repo(repo).unwrap();
        fs::create_dir_all(&lanes_dir).unwrap();

        // 1. Legacy unversioned `claims.json` and `peers.json` load cleanly and stamp v1 on write.
        let claims_path = lanes_dir.join(CLAIMS_FILE);
        let peers_path = lanes_dir.join(PEERS_FILE);
        let messages_path = lanes_dir.join(MESSAGES_FILE);
        fs::write(&claims_path, r#"{"lanes":[]}"#).unwrap();
        fs::write(&peers_path, r#"{"peers":[]}"#).unwrap();

        register_or_update_lane(
            repo,
            "agent-v1",
            "main",
            Some(repo),
            &[],
            &["src/lib.rs".into()],
            &[],
        )
        .unwrap();
        let stamped_claims: serde_json::Value =
            serde_json::from_slice(&fs::read(&claims_path).unwrap()).unwrap();
        assert_eq!(
            stamped_claims["version"],
            serde_json::json!(AGENT_BUS_SCHEMA_VERSION)
        );

        // 2. Future `peers.json` version 2 must NOT be swallowed by lane registration.
        let future_peers = r#"{"version":2,"peers":[{"future":true}]}"#;
        fs::write(&peers_path, future_peers).unwrap();
        let peer_err = register_or_update_lane(
            repo,
            "agent-v1",
            "main",
            Some(repo),
            &[],
            &["src/lib.rs".into()],
            &[],
        )
        .expect_err("future peers.json version must not be swallowed");
        assert!(
            peer_err
                .into_message()
                .contains("newer than this build supports"),
            "expected forward-compat error"
        );
        assert_eq!(fs::read_to_string(&peers_path).unwrap(), future_peers);

        // 3. Future `messages.json` version 2 must be refused and left in place (never moved aside as corrupt).
        let future_msgs = r#"{"version":2,"next_seq":5,"dropped_before_seq":0,"messages":[]}"#;
        fs::write(&messages_path, future_msgs).unwrap();
        let msg_err = load_messages_for_write(&lanes_dir, &messages_path)
            .expect_err("future messages.json version must be refused");
        assert!(msg_err
            .into_message()
            .contains("newer than this build supports"));
        assert_eq!(fs::read_to_string(&messages_path).unwrap(), future_msgs);
        assert!(
            messages_asides(fs::read_dir(&lanes_dir).unwrap()).is_empty(),
            "future-version messages.json must not be moved aside as corrupt"
        );

        // 4. Helper lookups (`peer_session_id_for_run`, `is_external_peer_auto_wake_opted_in`)
        // fail closed cleanly on future `peers.json` without overwriting it.
        assert_eq!(peer_session_id_for_run(repo, "run-1"), None);
        assert!(!is_external_peer_auto_wake_opted_in(
            repo,
            "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11"
        ));
        assert_eq!(fs::read_to_string(&peers_path).unwrap(), future_peers);
    }

    #[cfg(unix)]
    #[test]
    fn legacy_0755_lanes_dir_reads_cleanly_rejects_group_world_writable_and_tightens_to_0700_on_write(
    ) {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let anchor_dir = crate::test_support::git_repo();
        let anchor_str = anchor_dir.path().to_str().unwrap();
        let (_repo, lanes_dir) = lanes_dir_for_repo(anchor_str).unwrap();
        fs::create_dir_all(&lanes_dir).unwrap();
        fs::set_permissions(&lanes_dir, fs::Permissions::from_mode(0o755)).unwrap();

        // 1. Legacy 0755 directory reads cleanly without mutating disk permissions.
        assert!(list_live_lanes(anchor_str).unwrap().is_empty());
        let mode_after_read = fs::symlink_metadata(&lanes_dir).unwrap().mode() & 0o777;
        assert_eq!(
            mode_after_read, 0o755,
            "read path must not mutate 0755 permissions, got {mode_after_read:o}"
        );

        // 2. Group-writable (0775) and world-writable (0777) directories fail closed on reads.
        for bad_mode in [0o775, 0o777] {
            fs::set_permissions(&lanes_dir, fs::Permissions::from_mode(bad_mode)).unwrap();
            let err = list_live_lanes(anchor_str)
                .expect_err(&format!("mode {bad_mode:o} must be rejected on read"));
            assert!(
                err.into_message().contains("writable by group or others"),
                "expected group/world writable error for mode {bad_mode:o}"
            );
        }

        // 3. Reset to 0755; write path succeeds and tightens permissions in-place to 0700.
        fs::set_permissions(&lanes_dir, fs::Permissions::from_mode(0o755)).unwrap();
        upsert_peer(anchor_str, peer_update(anchor_str, Some(S_A))).unwrap();
        let mode_after_write = fs::symlink_metadata(&lanes_dir).unwrap().mode() & 0o777;
        assert_eq!(
            mode_after_write, 0o700,
            "write path must tighten 0755 to 0700, got {mode_after_write:o}"
        );
    }

    /* ── peers.json capabilities: the object, the old token array, anything else ── */

    fn record_json(capabilities: Option<serde_json::Value>) -> serde_json::Value {
        let mut value = serde_json::json!({
            "peer_id": "claude:cap-test", "provider": "claude", "surface": "terminal",
            "worktree_path": "/r", "turn_state": "running", "updated_at_ms": 1
        });
        if let Some(caps) = capabilities {
            value["capabilities"] = caps;
        }
        value
    }

    #[test]
    fn a_capabilities_object_reads_as_peer_capabilities() {
        let record: PeerRecord = serde_json::from_value(record_json(Some(serde_json::json!({
            "supports_idle_wake": true, "ungated": false, "gating_label": "hook_gated",
            "max_continuations": 3
        }))))
        .unwrap();
        let caps = record.capabilities.expect("the object is kept");
        assert!(caps.supports_idle_wake);
        assert_eq!(caps.gating_label.as_deref(), Some("hook_gated"));
        assert_eq!(caps.max_continuations, Some(3));
        assert!(record.skills.is_empty());
    }

    #[test]
    fn an_array_of_tokens_written_by_the_older_lane_reads_into_skills() {
        let record: PeerRecord = serde_json::from_value(record_json(Some(serde_json::json!([
            "review", "rust", 7, "review"
        ]))))
        .unwrap();
        assert_eq!(
            record.capabilities, None,
            "default capabilities, filled in on reconcile"
        );
        assert_eq!(
            record.skills,
            ["review", "rust"],
            "strings join skills once, non-strings are dropped"
        );
    }

    #[test]
    fn a_capabilities_value_of_any_other_shape_reads_as_default_and_never_fails_the_file() {
        for odd in [
            serde_json::json!("idle_wake"),
            serde_json::json!(7),
            serde_json::json!(true),
            serde_json::json!({ "supports_idle_wake": "yes" }),
            serde_json::json!(null),
        ] {
            let record: PeerRecord = serde_json::from_value(record_json(Some(odd.clone())))
                .unwrap_or_else(|e| panic!("{odd} must not fail the record: {e}"));
            assert_eq!(record.capabilities, None, "{odd}");
            assert!(record.skills.is_empty(), "{odd}");
        }
        // One odd record leaves its neighbours readable.
        let file = serde_json::json!({ "peers": [
            record_json(Some(serde_json::json!(7))),
            { "peer_id": "agy:ok", "provider": "agy", "surface": "ide", "worktree_path": "/r",
              "turn_state": "idle", "updated_at_ms": 2,
              "capabilities": { "supports_idle_wake": true } }
        ]});
        let state: PeersState = serde_json::from_value(file).expect("the file still loads");
        assert_eq!(state.peers.len(), 2);
        assert!(state.peers[1]
            .capabilities
            .as_ref()
            .is_some_and(|c| c.supports_idle_wake));
    }

    #[test]
    fn skills_and_capabilities_survive_a_write_and_read_back() {
        let mut record: PeerRecord =
            serde_json::from_value(record_json(Some(serde_json::json!(["review"])))).unwrap();
        record.capabilities = Some(PeerCapabilities {
            supports_idle_wake: true,
            ..PeerCapabilities::default()
        });
        let text = serde_json::to_string(&record).unwrap();
        assert!(text.contains("\"skills\":[\"review\"]"), "{text}");
        assert!(text.contains("\"capabilities\":{"), "{text}");
        let again: PeerRecord = serde_json::from_str(&text).unwrap();
        assert_eq!(again, record);
    }

    /* ── handoff records: blocked, the old file shape, results, authority, pinning ── */

    #[test]
    fn blocked_is_open_and_resumes_only_through_in_progress() {
        use HandoffStatus::{
            Accepted, Blocked, Cancelled, Completed, Declined, Failed, InProgress, Offered,
        };
        assert!(Blocked.is_open() && !Blocked.is_terminal());
        for from in [Accepted, InProgress] {
            assert!(from.can_transition_to(Blocked), "{from:?}");
        }
        assert!(!Offered.can_transition_to(Blocked));
        for to in [InProgress, Failed, Cancelled] {
            assert!(Blocked.can_transition_to(to), "{to:?}");
        }
        for to in [Offered, Accepted, Declined, Completed, Blocked] {
            assert!(!Blocked.can_transition_to(to), "{to:?}");
        }
        assert_eq!(HandoffStatus::parse("blocked").unwrap(), Blocked);
        assert_eq!(Blocked.as_str(), "blocked");
        assert_eq!(serde_json::to_string(&Blocked).unwrap(), "\"blocked\"");
    }

    #[test]
    fn a_handoff_record_written_before_the_unified_tool_still_reads_and_writes_clean() {
        let old = serde_json::json!({
            "handoff_id": "h", "title": "t", "summary": "s", "from_peer": "a", "to_peer": "b",
            "status": "accepted", "files": [], "symbols": [], "acceptance_criteria": ["x"],
            "verification_commands": [], "transfer_claims": false, "created_at_ms": 1,
            "updated_at_ms": 2, "thread_key": "handoff-h", "seq": 3
        });
        let record: AgentWorkHandoff = serde_json::from_value(old).unwrap();
        assert_eq!(record.acceptance, ["x"]);
        assert!(record.steps.is_empty() && record.notes.is_none());
        assert!(record.work_ref.is_none() && record.work_oid.is_none());
        let text = serde_json::to_string(&record).unwrap();
        assert!(text.contains("\"acceptance\":[\"x\"]"), "{text}");
        for absent in [
            "acceptance_criteria",
            "work_ref",
            "work_oid",
            "steps",
            "notes",
        ] {
            assert!(!text.contains(absent), "{absent} in {text}");
        }
    }

    #[test]
    fn an_ended_handoff_is_not_pinned_by_eviction_and_an_open_one_is() {
        let now = now_epoch_ms();
        let row = |seq: u64, thread: &str| {
            let mut row = bus_row(seq, None, now, format!("handoff {seq}"));
            row.kind = "handoff".to_string();
            row.thread_key = Some(thread.to_string());
            row
        };
        let rows = vec![row(1, "handoff-ended"), row(2, "handoff-open")];
        let ended: HashSet<String> = ["handoff-ended".to_string()].into();
        let pinned = pinned_message_seqs(&rows, now, &ended);
        assert!(!pinned.contains(&1), "the record says it ended: {pinned:?}");
        assert!(pinned.contains(&2), "{pinned:?}");
        let none_ended = pinned_message_seqs(&rows, now, &HashSet::new());
        assert!(
            none_ended.contains(&1) && none_ended.contains(&2),
            "{none_ended:?}"
        );
    }

    fn offered_between(repo: &str, id: &str) -> AgentWorkHandoff {
        create_work_handoff(
            repo,
            MessageOrigin::Agent,
            WorkHandoffOffer {
                handoff_id: Some(id.into()),
                title: "Finish it".into(),
                summary: "Scope".into(),
                from_peer: "claude:lead".into(),
                to_peer: "agy:worker".into(),
                acceptance: vec!["tests pass".into()],
                ..Default::default()
            },
        )
        .unwrap()
        .0
    }

    #[test]
    fn a_result_is_recorded_through_the_states_it_skips_and_a_late_one_leaves_the_record_alone() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        let offered = offered_between(repo, "h-res");
        assert_eq!(offered.status, HandoffStatus::Offered);
        assert!(
            record_handoff_result(
                repo,
                "no-such",
                HandoffStatus::Failed,
                None,
                None,
                ResultCheck::default(),
            )
            .unwrap()
            .is_none(),
            "no record, nothing to move"
        );
        let blocked = record_handoff_result(
            repo,
            "h-res",
            HandoffStatus::Blocked,
            Some("waiting"),
            None,
            ResultCheck::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            blocked.handoff.status,
            HandoffStatus::Blocked,
            "offered passes through accepted"
        );
        assert!(blocked.note.is_none());
        let done = record_handoff_result(
            repo,
            "h-res",
            HandoffStatus::Completed,
            Some("done"),
            Some("abc1234"),
            ResultCheck::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            done.handoff.status,
            HandoffStatus::Completed,
            "blocked passes through in_progress"
        );
        assert_eq!(done.handoff.head_commit.as_deref(), Some("abc1234"));
        let late = record_handoff_result(
            repo,
            "h-res",
            HandoffStatus::Blocked,
            Some("late"),
            None,
            ResultCheck::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(late.handoff.status, HandoffStatus::Completed);
        assert_eq!(late.handoff.result_summary.as_deref(), Some("done"));
        assert!(late.note.is_some_and(|n| n.contains("completed")));
        assert_eq!(
            get_work_handoff(repo, "h-res").unwrap().unwrap().status,
            HandoffStatus::Completed
        );
    }

    #[test]
    fn an_agent_moves_a_handoff_only_as_its_addressee_and_the_offerer_cancels_only_while_open() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        offered_between(repo, "h-auth");
        for stranger in ["claude:lead", "agy:other"] {
            let err = transition_work_handoff(
                repo,
                MessageOrigin::Agent,
                stranger,
                "h-auth",
                HandoffStatus::Accepted,
                None,
                None,
            )
            .unwrap_err()
            .into_message();
            assert!(err.contains("addressee"), "{stranger}: {err}");
        }
        let (accepted, update) = transition_work_handoff(
            repo,
            MessageOrigin::Agent,
            "agy:worker",
            "h-auth",
            HandoffStatus::Accepted,
            None,
            None,
        )
        .unwrap();
        assert_eq!(accepted.status, HandoffStatus::Accepted);
        assert_eq!(
            update.kind,
            crate::engine::handoff::HANDOFF_UPDATE_KIND,
            "an update never becomes a second offer row"
        );
        // A person is not held to the addressee.
        transition_work_handoff(
            repo,
            MessageOrigin::Person,
            "developer",
            "h-auth",
            HandoffStatus::InProgress,
            None,
            None,
        )
        .unwrap();
        record_handoff_result(
            repo,
            "h-auth",
            HandoffStatus::Completed,
            None,
            None,
            ResultCheck::default(),
        )
        .unwrap();
        let err = transition_work_handoff(
            repo,
            MessageOrigin::Agent,
            "claude:lead",
            "h-auth",
            HandoffStatus::Cancelled,
            None,
            None,
        )
        .unwrap_err()
        .into_message();
        assert!(err.contains("only while it is open"), "{err}");
    }

    fn ref_exists(repo: &str, id: &str) -> bool {
        !crate::engine::git_cli::git_text(
            std::path::Path::new(repo),
            &["for-each-ref", &format!("refs/waylode/handoffs/{id}")],
        )
        .unwrap()
        .trim()
        .is_empty()
    }

    fn snapshot_ref(repo: &str, id: &str) {
        crate::test_support::git_in(
            std::path::Path::new(repo),
            &["commit", "--allow-empty", "-q", "-m", "snapshot"],
        );
        crate::test_support::git_in(
            std::path::Path::new(repo),
            &["update-ref", &format!("refs/waylode/handoffs/{id}"), "HEAD"],
        );
    }

    fn person(repo: &str, id: &str, next: HandoffStatus) -> AgentWorkHandoff {
        transition_work_handoff(
            repo,
            MessageOrigin::Person,
            "developer",
            id,
            next,
            Some("done in the UI"),
            Some("not-a-commit"),
        )
        .unwrap()
        .0
    }

    #[test]
    fn a_person_completion_is_recorded_as_unverified_and_apart_from_a_verified_result() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        offered_between(repo, "h-ui");
        offered_between(repo, "h-agent");
        offered_between(repo, "h-cancel");
        let ui = person(repo, "h-ui", HandoffStatus::Accepted);
        assert_eq!(
            (ui.closed_by.as_deref(), ui.verified, ui.commits_ahead),
            (None, None, None),
            "an open handoff has no closure"
        );
        let ui = person(repo, "h-ui", HandoffStatus::Completed);
        assert_eq!(ui.closed_by.as_deref(), Some(CLOSED_BY_PERSON));
        assert_eq!(ui.verified, Some(false));
        assert_eq!(ui.commits_ahead, None);
        assert_eq!(ui.head_commit.as_deref(), Some("not-a-commit"));

        let verified = record_handoff_result(
            repo,
            "h-agent",
            HandoffStatus::Completed,
            Some("done"),
            Some("abc1234"),
            ResultCheck {
                verified: true,
                commits_ahead: Some(3),
            },
        )
        .unwrap()
        .unwrap()
        .handoff;
        assert_eq!(verified.closed_by.as_deref(), Some(CLOSED_BY_AGENT_RESULT));
        assert_eq!(verified.verified, Some(true));
        assert_eq!(verified.commits_ahead, Some(3));

        // What a reader of the file sees, not only what the call returned.
        let stored = get_work_handoff(repo, "h-ui").unwrap().unwrap();
        assert_eq!(stored.closed_by.as_deref(), Some(CLOSED_BY_PERSON));
        assert_eq!(stored.verified, Some(false));

        // An agent ending a handoff through the transition path is its own kind.
        let (cancelled, _) = transition_work_handoff(
            repo,
            MessageOrigin::Agent,
            "claude:lead",
            "h-cancel",
            HandoffStatus::Cancelled,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            cancelled.closed_by.as_deref(),
            Some(CLOSED_BY_AGENT_TRANSITION)
        );
        assert_eq!(cancelled.verified, Some(false));
    }

    #[test]
    fn a_blocked_handoff_that_resumes_loses_its_closure() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        offered_between(repo, "h-resume");
        person(repo, "h-resume", HandoffStatus::Accepted);
        let blocked = person(repo, "h-resume", HandoffStatus::Blocked);
        assert_eq!(blocked.closed_by.as_deref(), Some(CLOSED_BY_PERSON));
        let resumed = person(repo, "h-resume", HandoffStatus::InProgress);
        assert_eq!(
            (resumed.closed_by, resumed.verified, resumed.commits_ahead),
            (None, None, None)
        );
    }

    #[test]
    fn every_terminal_transition_releases_the_work_ref_and_a_blocked_one_keeps_it() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        for id in ["r-done", "r-block", "r-decline", "r-result"] {
            offered_between(repo, id);
            snapshot_ref(repo, id);
        }
        person(repo, "r-done", HandoffStatus::Accepted);
        person(repo, "r-done", HandoffStatus::Completed);
        assert!(!ref_exists(repo, "r-done"), "a person completion drops it");

        person(repo, "r-block", HandoffStatus::Accepted);
        person(repo, "r-block", HandoffStatus::Blocked);
        assert!(ref_exists(repo, "r-block"), "a blocked handoff may resume");

        person(repo, "r-decline", HandoffStatus::Declined);
        assert!(!ref_exists(repo, "r-decline"), "a decline drops it");

        record_handoff_result(
            repo,
            "r-result",
            HandoffStatus::Failed,
            None,
            None,
            ResultCheck::default(),
        )
        .unwrap();
        assert!(!ref_exists(repo, "r-result"), "a recorded result drops it");
    }

    #[test]
    fn a_person_completed_handoff_is_not_open() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        offered_between(repo, "o-ui");
        offered_between(repo, "o-live");
        let ids = |repo: &str| -> Vec<String> {
            crate::engine::handoff::open_handoffs(repo)
                .unwrap()
                .iter()
                .map(crate::engine::handoff::OpenHandoff::handoff_id)
                .collect()
        };
        assert_eq!(ids(repo), vec!["o-ui".to_string(), "o-live".to_string()]);
        person(repo, "o-ui", HandoffStatus::Accepted);
        assert_eq!(ids(repo).len(), 2, "an accept does not close the thread");
        person(repo, "o-ui", HandoffStatus::Completed);
        assert_eq!(ids(repo), vec!["o-live".to_string()]);
    }

    #[test]
    fn a_handoffs_file_written_before_the_closure_fields_still_loads() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        offered_between(repo, "h-old");
        let (_, lanes_dir) = lanes_dir_for_repo(repo).unwrap();
        let old = r#"{"version":1,"handoffs":[{"handoff_id":"h-old","title":"t","summary":"s",
            "from_peer":"claude:lead","to_peer":"agy:worker","status":"completed",
            "created_at_ms":1,"updated_at_ms":2,"thread_key":"handoff-h-old","seq":1}]}"#;
        std::fs::write(lanes_dir.join(HANDOFFS_FILE), old).unwrap();
        let loaded = get_work_handoff(repo, "h-old").unwrap().unwrap();
        assert_eq!(loaded.status, HandoffStatus::Completed);
        assert_eq!(
            (
                loaded.closed_by.clone(),
                loaded.verified,
                loaded.commits_ahead
            ),
            (None, None, None)
        );
        let written = serde_json::to_string(&loaded).unwrap();
        assert!(
            !written.contains("closed_by") && !written.contains("verified"),
            "absent fields stay absent: {written}"
        );
    }

    #[test]
    fn preflight_blocks_active_claim_and_dirty_worktree_and_handles_missing_devmap() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();

        // Register an active lane claiming src/lib.rs.
        register_or_update_lane(
            repo,
            "agent-a",
            "feat/a",
            None,
            &[],
            &["src/lib.rs".to_string()],
            &[],
        )
        .unwrap();

        // 1. Overlapping candidate file is blocked by Layer 1 claim even without .devmap.
        let blocked = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: Some(repo.to_string()),
            target_branch: Some("feat/b".to_string()),
            candidate_files: vec!["src/lib.rs".to_string()],
            candidate_symbols: Vec::new(),
            candidate_file_symbols: BTreeMap::new(),
            scope_source: PreflightScopeSource::Explicit,
            exclude_agent_id: None,
            exclude_run_id: None,
            exclude_session_id: None,
            isolate_worktree: true,
        })
        .unwrap();
        assert!(blocked.blocked, "expected claim conflict: {blocked:?}");
        assert_eq!(blocked.scope_source, PreflightScopeSource::Explicit);
        assert!(!blocked.ok);
        assert!(!blocked.csr_graph_available);
        assert!(blocked.offending_paths.iter().any(|p| p == "src/lib.rs"));
        assert!(blocked.holding_lanes.iter().any(|h| h == "agent-a"));
        assert!(!blocked.claim_hits.is_empty());
        assert!(format_preflight_refusal(&blocked).contains("src/lib.rs"));

        // 2. Non-overlapping candidate file on a clean repo passes.
        let clear = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: Some(repo.to_string()),
            target_branch: Some("feat/b".to_string()),
            candidate_files: vec!["other.rs".to_string()],
            candidate_symbols: Vec::new(),
            candidate_file_symbols: BTreeMap::new(),
            scope_source: PreflightScopeSource::Inferred,
            exclude_agent_id: None,
            exclude_run_id: None,
            exclude_session_id: None,
            isolate_worktree: true,
        })
        .unwrap();
        assert!(!clear.blocked, "expected clear verdict: {clear:?}");
        assert_eq!(clear.scope_source, PreflightScopeSource::Inferred);
        assert!(clear.ok);

        // 3. Unscoped isolated launch blocks when a sibling lane holds active claims.
        let unscoped_blocked = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: Some(repo.to_string()),
            target_branch: Some("feat/unscoped".to_string()),
            candidate_files: Vec::new(),
            candidate_symbols: Vec::new(),
            candidate_file_symbols: BTreeMap::new(),
            scope_source: PreflightScopeSource::Empty,
            exclude_agent_id: None,
            exclude_run_id: None,
            exclude_session_id: None,
            isolate_worktree: true,
        })
        .unwrap();
        assert!(
            unscoped_blocked.blocked,
            "expected strict unscoped isolated block: {unscoped_blocked:?}"
        );
        assert_eq!(unscoped_blocked.scope_source, PreflightScopeSource::Empty);
        assert!(
            unscoped_blocked
                .holding_lanes
                .iter()
                .any(|h| h == "agent-a"),
            "holding lanes must name active sibling lane: {unscoped_blocked:?}"
        );
        assert!(
            unscoped_blocked.summary.contains("Declare explicit scope"),
            "summary must include remediation: {}",
            unscoped_blocked.summary
        );

        // 4. Uncommitted dirty file in the target checkout blocks non-isolated launch.
        std::fs::write(repo_dir.path().join("other.rs"), "pub fn dirty() {}\n").unwrap();
        let dirty_verdict = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: Some(repo.to_string()),
            target_branch: None,
            candidate_files: vec!["other.rs".to_string()],
            candidate_symbols: Vec::new(),
            candidate_file_symbols: BTreeMap::new(),
            scope_source: PreflightScopeSource::Explicit,
            exclude_agent_id: None,
            exclude_run_id: None,
            exclude_session_id: None,
            isolate_worktree: false,
        })
        .unwrap();
        assert!(
            dirty_verdict.blocked,
            "expected dirty checkout conflict: {dirty_verdict:?}"
        );
        assert!(!dirty_verdict.dirty_hits.is_empty());
        assert!(dirty_verdict
            .offending_paths
            .iter()
            .any(|p| p == "other.rs"));
    }

    /// Two candidates with the same rank share a priority tier, so the
    /// topological hint decides: the callee goes first and the caller waits
    /// for it. Weighting by list position instead gave the caller a 1_000
    /// lead the 250 hint could never overcome.
    #[test]
    fn plan_wave_batch_breaks_an_equal_rank_tie_in_favor_of_the_callee() {
        let raw = vec![
            WaveBatchCandidate {
                id: "caller".into(),
                title: "Calls into the other task".into(),
                rank: 1,
                files: vec!["src/a.rs".into()],
                symbols: vec!["a::fn1".into()],
            },
            WaveBatchCandidate {
                id: "callee".into(),
                title: "Is called by the other task".into(),
                rank: 1,
                files: vec!["src/b.rs".into()],
                symbols: vec!["b::fn2".into()],
            },
        ];
        let mut prepared = prepare_wave_candidates(&raw);
        let mut nodes = vec![RoaringBitmap::new(); 2];
        nodes[0].insert(10); // caller
        nodes[1].insert(20); // callee
        let plan = plan_wave_batch_core(&mut prepared, 2, true, &nodes, |nid| {
            if nid == 10 {
                vec![20]
            } else {
                Vec::new()
            }
        });
        assert_eq!(plan.chosen_ids, vec!["callee"]);
        assert_eq!(plan.waves.len(), 2);
        assert_eq!(plan.waves[1].candidate_ids, vec!["caller"]);
    }

    #[test]
    fn evaluate_launch_preflight_blocks_unscoped_isolated_launch_on_dirty_tracked_sibling() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        std::fs::write(repo_dir.path().join("tracked.rs"), "pub fn v1() {}\n").unwrap();
        crate::test_support::git_in(repo_dir.path(), &["add", "tracked.rs"]);
        crate::test_support::git_in(repo_dir.path(), &["commit", "-q", "-m", "init"]);

        // Clean repo with no sibling claims or dirty tracked files passes unscoped isolated launch.
        let clean = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: Some(repo.to_string()),
            target_branch: Some("feat/clean".to_string()),
            candidate_files: Vec::new(),
            candidate_symbols: Vec::new(),
            candidate_file_symbols: BTreeMap::new(),
            scope_source: PreflightScopeSource::Empty,
            exclude_agent_id: None,
            exclude_run_id: None,
            exclude_session_id: None,
            isolate_worktree: true,
        })
        .unwrap();
        assert!(
            !clean.blocked,
            "clean repo should allow unscoped isolated launch: {clean:?}"
        );
        assert_eq!(clean.scope_source, PreflightScopeSource::Empty);

        // Dirtying a tracked file causes unscoped isolated launch to block with holding lane details.
        std::fs::write(repo_dir.path().join("tracked.rs"), "pub fn v2() {}\n").unwrap();
        let dirty_unscoped = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: Some(repo.to_string()),
            target_branch: Some("feat/next".to_string()),
            candidate_files: Vec::new(),
            candidate_symbols: Vec::new(),
            candidate_file_symbols: BTreeMap::new(),
            scope_source: PreflightScopeSource::Empty,
            exclude_agent_id: None,
            exclude_run_id: None,
            exclude_session_id: None,
            isolate_worktree: true,
        })
        .unwrap();
        assert!(
            dirty_unscoped.blocked,
            "dirty tracked file must block unscoped isolated launch: {dirty_unscoped:?}"
        );
        assert!(
            !dirty_unscoped.holding_lanes.is_empty(),
            "must name dirty holding lane: {dirty_unscoped:?}"
        );
        assert_eq!(dirty_unscoped.scope_source, PreflightScopeSource::Empty);
    }

    #[test]
    fn plan_wave_batch_defers_rank2_on_1hop_csr_conflict_and_packs_independent_tasks() {
        let raw = vec![
            WaveBatchCandidate {
                id: "T1".into(),
                title: "Rank 1".into(),
                rank: 1,
                files: vec!["src/a.rs".into()],
                symbols: vec!["a::fn1".into()],
            },
            WaveBatchCandidate {
                id: "T2".into(),
                title: "Rank 2".into(),
                rank: 2,
                files: vec!["src/b.rs".into()],
                symbols: vec!["b::fn2".into()],
            },
            WaveBatchCandidate {
                id: "T3".into(),
                title: "Rank 3".into(),
                rank: 3,
                files: vec!["src/c.rs".into()],
                symbols: vec!["c::fn3".into()],
            },
            WaveBatchCandidate {
                id: "T4".into(),
                title: "Rank 4".into(),
                rank: 4,
                files: vec!["src/d.rs".into()],
                symbols: vec!["d::fn4".into()],
            },
            WaveBatchCandidate {
                id: "T5".into(),
                title: "Rank 5".into(),
                rank: 5,
                files: vec!["src/e.rs".into()],
                symbols: vec!["e::fn5".into()],
            },
        ];
        let mut prepared = prepare_wave_candidates(&raw);
        let mut nodes = vec![RoaringBitmap::new(); 5];
        nodes[0].insert(10); // T1
        nodes[1].insert(20); // T2
        nodes[2].insert(30); // T3
        nodes[3].insert(40); // T4
        nodes[4].insert(50); // T5

        // 1-hop CSR edge between T1 (node 10) and T2 (node 20).
        let plan = plan_wave_batch_core(&mut prepared, 3, true, &nodes, |nid| {
            if nid == 10 {
                vec![20]
            } else {
                Vec::new()
            }
        });

        assert!(plan.csr_graph_available);
        assert!(!plan.degraded);
        assert!(plan.degraded_notice.is_none());
        assert_eq!(plan.chosen_ids, vec!["T1", "T3", "T4"]);
        assert_eq!(plan.waves.len(), 2);
        assert_eq!(plan.waves[0].candidate_ids, vec!["T1", "T3", "T4"]);
        assert_eq!(plan.waves[1].candidate_ids, vec!["T2", "T5"]);
        assert_eq!(plan.deferred.len(), 1);
        assert_eq!(plan.deferred[0].id, "T2");
        assert_eq!(plan.deferred[0].blocked_by_id, "T1");
        assert_eq!(plan.deferred[0].kind, "csr_1hop");
        assert!(plan.deferred[0].reason.contains("1-hop DevMap CSR"));
    }

    #[test]
    fn plan_wave_batch_falls_back_cleanly_without_devmap_and_enforces_symbol_and_file_edges() {
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();

        let req = WaveBatchPlanRequest {
            repo_path: repo.to_string(),
            max_batch_size: 3,
            candidates: vec![
                WaveBatchCandidate {
                    id: "A".into(),
                    title: "Task A".into(),
                    rank: 1,
                    files: vec!["src/shared.rs".into()],
                    symbols: vec!["shared::parse".into()],
                },
                WaveBatchCandidate {
                    id: "B".into(),
                    title: "Task B".into(),
                    rank: 2,
                    files: vec!["src/other.rs".into()],
                    symbols: vec!["shared::parse".into()],
                },
                WaveBatchCandidate {
                    id: "C".into(),
                    title: "Task C".into(),
                    rank: 3,
                    files: vec!["src/c.rs".into()],
                    symbols: vec!["c::run".into()],
                },
                WaveBatchCandidate {
                    id: "D".into(),
                    title: "Task D".into(),
                    rank: 4,
                    files: vec![],
                    symbols: vec![],
                },
            ],
        };

        let plan1 = plan_wave_batch(&req).expect("plan 1");
        let plan2 = plan_wave_batch(&req).expect("plan 2");
        assert_eq!(plan1, plan2, "planner must be deterministic");
        assert!(!plan1.csr_graph_available);
        assert!(plan1.degraded);
        assert!(plan1.degraded_notice.is_some());
        // Wave 1 takes A and C (size 2); B conflicts on symbol shared::parse, D has unknown scope.
        assert_eq!(plan1.chosen_ids, vec!["A", "C"]);
        assert!(plan1.deferred.iter().any(|d| d.id == "B"
            && d.kind == "symbol_overlap"
            && d.reason.contains("shared::parse")));
        assert!(plan1
            .deferred
            .iter()
            .any(|d| d.id == "D" && d.kind == "unknown_scope"));
        // D (unknown scope) must sit in its own wave alone.
        assert!(plan1
            .waves
            .iter()
            .any(|w| w.candidate_ids == vec!["D".to_string()]));
    }

    #[test]
    fn register_lane_accepts_100_active_lanes_up_to_128_cap() {
        assert_eq!(MAX_ACTIVE_LANES, 128);
        assert_eq!(MAX_ODB_RADAR_PAIRS, 512);
        let repo_dir = crate::test_support::git_repo();
        let repo = repo_dir.path().to_str().unwrap();
        for i in 0..100 {
            let agent = format!("agent-{i:03}");
            let branch = format!("lane-{i:03}");
            let rec = register_or_update_lane(
                repo,
                &agent,
                &branch,
                None,
                &[],
                &[format!("src/file_{i:03}.rs")],
                &[],
            )
            .unwrap_or_else(|e| panic!("lane {i} should register under 128 cap: {e:?}"));
            assert_eq!(rec.agent_id, agent);
        }
        let live = list_live_lanes(repo).unwrap();
        assert_eq!(
            live.len(),
            100,
            "all 100 lanes must be tracked without drops"
        );
    }

    #[test]
    fn radar_odb_conflicts_checks_all_overlapping_pairs_at_50_and_100_branches() {
        let repo_dir = crate::test_support::git_repo();
        let root = repo_dir.path().canonicalize().unwrap();
        crate::test_support::write(&root, "hot_a.txt", "base\n");
        crate::test_support::write(&root, "hot_b.txt", "base\n");
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = crate::engine::git_cli::git_text(&root, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let make_commit = |file: &str, content: &str, msg: &str| -> String {
            let blob = crate::engine::git_cli::git_captured_with_stdin_timeout(
                &root,
                &["hash-object", "-w", "--stdin"],
                content.as_bytes(),
                Duration::from_secs(5),
            )
            .unwrap();
            let blob_oid = String::from_utf8_lossy(&blob.stdout).trim().to_string();
            let ls = crate::engine::git_cli::git_text(&root, &["ls-tree", &base_oid]).unwrap();
            let mut tree_input = String::new();
            let mut replaced = false;
            for line in ls.lines() {
                if line.ends_with(&format!("\t{file}")) {
                    tree_input.push_str(&format!("100644 blob {blob_oid}\t{file}\n"));
                    replaced = true;
                } else {
                    tree_input.push_str(line);
                    tree_input.push('\n');
                }
            }
            if !replaced {
                tree_input.push_str(&format!("100644 blob {blob_oid}\t{file}\n"));
            }
            let tree = crate::engine::git_cli::git_captured_with_stdin_timeout(
                &root,
                &["mktree"],
                tree_input.as_bytes(),
                Duration::from_secs(5),
            )
            .unwrap();
            let tree_oid = String::from_utf8_lossy(&tree.stdout).trim().to_string();
            crate::engine::git_cli::git_text(
                &root,
                &["commit-tree", &tree_oid, "-p", &base_oid, "-m", msg],
            )
            .unwrap()
            .trim()
            .to_string()
        };

        let make_wt = |name: String, head: String, is_main: bool| WorktreeInfo {
            path: root
                .join(format!(".lanes/{name}"))
                .to_string_lossy()
                .into_owned(),
            name: name.clone(),
            head,
            branch: Some(name),
            is_bare: false,
            is_detached: false,
            is_main,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: Some(0),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: crate::engine::worktree::StatusRead::NotRead,
        };

        for total_branches in [50usize, 100usize] {
            let mut storage = vec![make_wt("main".to_string(), base_oid.clone(), true)];
            // 3 lanes conflict on hot_a.txt (C(3,2)=3 pairs), 3 lanes conflict on hot_b.txt
            // (C(3,2)=3 pairs) => 6 overlapping conflicting pairs; remaining lanes are disjoint.
            for i in 0..(total_branches - 1) {
                let (file, content) = if i < 3 {
                    (
                        "hot_a.txt".to_string(),
                        format!("hot_a edit from lane {i}\n"),
                    )
                } else if i < 6 {
                    (
                        "hot_b.txt".to_string(),
                        format!("hot_b edit from lane {i}\n"),
                    )
                } else {
                    (
                        format!("disjoint_{i:03}.txt"),
                        format!("disjoint content {i}\n"),
                    )
                };
                let tip = make_commit(&file, &content, &format!("lane-{i:03}"));
                storage.push(make_wt(format!("lane-{i:03}"), tip, false));
            }
            let refs: Vec<&WorktreeInfo> = storage.iter().collect();
            let active = HashSet::new();
            let (conflicts, truncated, errors) =
                radar_odb_conflicts(&root, &refs, &active, MAX_ODB_RADAR_PAIRS, RADAR_ODB_BUDGET);
            assert!(
                !truncated,
                "{total_branches} branches must not truncate with pre-filter: errors={errors:?}"
            );
            assert!(errors.is_empty(), "{errors:?}");
            let conflict_count = conflicts.iter().filter(|c| c.state == "conflict").count();
            assert_eq!(
                conflict_count, 6,
                "expected all 6 conflicting pairs at {total_branches} branches, got {conflicts:?}"
            );
        }
    }

    /// The in-process read must give `git status --porcelain=v1
    /// --untracked-files=normal`'s answer: a wholly untracked directory is one
    /// entry (so 300 files in it cannot crowd the bounded list), a staged
    /// rename lists both paths, and a deletion is tracked.
    #[test]
    fn read_worktree_dirty_paths_matches_git_status_untracked_normal() {
        use crate::test_support::git_in;
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Test User"]);
        git_in(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("old.txt"), "rename me\n").unwrap();
        fs::write(repo.join("gone.txt"), "delete me\n").unwrap();
        git_in(&repo, &["add", "old.txt", "gone.txt"]);
        git_in(&repo, &["commit", "-q", "-m", "init"]);

        git_in(&repo, &["mv", "old.txt", "new.txt"]);
        fs::remove_file(repo.join("gone.txt")).unwrap();
        fs::create_dir_all(repo.join("newdir")).unwrap();
        for i in 0..300 {
            fs::write(repo.join("newdir").join(format!("f{i:03}.txt")), "x\n").unwrap();
        }
        fs::write(repo.join("zz_top.txt"), "untracked\n").unwrap();

        let DirtyPaths {
            tracked, untracked, ..
        } = read_worktree_dirty_paths(&repo).expect("read_worktree_dirty_paths");
        assert_eq!(
            tracked,
            vec![
                "gone.txt".to_string(),
                "new.txt".to_string(),
                "old.txt".to_string()
            ]
        );
        assert_eq!(
            untracked,
            vec!["newdir".to_string(), "zz_top.txt".to_string()],
            "untracked paths must match git status --untracked-files=normal"
        );
    }

    fn repo_with_untracked(dir: &Path, name: &str) -> PathBuf {
        use crate::test_support::git_in;
        let repo = dir.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
        fs::write(repo.join(name), "x\n").unwrap();
        repo
    }

    /// The lane of the receiver goes to another worktree on the word of the receiver or a person
    /// only, and never to one that is not there: a lane without its worktree is dropped.
    #[test]
    fn a_claim_transfer_moves_a_lane_only_when_told_to_and_to_a_worktree_that_is_there() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let other = tempfile::tempdir().unwrap();
        let other = other.path().to_str().unwrap();
        let claim = |agent: &str, file: &str| {
            let files = [file.to_string()];
            register_or_update_lane(anchor, agent, "main", Some(anchor), &[], &files, &[]).unwrap();
        };
        claim("claude:to", "src/own.rs");
        for (n, (given, moves_lane, stays)) in [
            (other, false, true),
            ("/nonexistent", false, true),
            ("/nonexistent", true, true),
            (other, true, false),
        ]
        .into_iter()
        .enumerate()
        {
            let file = format!("src/{n}.rs");
            claim("claude:from", &file);
            transfer_claims_atomic(
                anchor,
                "claude:from",
                "claude:to",
                std::slice::from_ref(&file),
                &[],
                Some(given),
                moves_lane,
            )
            .unwrap();
            let lanes = list_lanes(anchor).unwrap();
            let lane = lanes.iter().find(|l| l.agent_id == "claude:to").unwrap();
            assert!(lane.claimed_files.contains(&file), "{given}: {lane:?}");
            assert!(lane.claimed_files.iter().any(|f| f == "src/own.rs"));
            let expected = if stays { anchor } else { other };
            assert_eq!(
                lane.worktree_path.as_deref(),
                Some(expected),
                "{given} {moves_lane}"
            );
        }
    }

    /// The lane of a running receiver is where the receiver is registered, whether it has none yet
    /// or one that names no worktree. There its session shows that it runs on once the lease is over,
    /// and the giver's worktree can go. An agent that has ended says nothing of where the next one
    /// under its name works.
    #[test]
    fn a_running_receiver_holds_what_it_is_given_in_its_own_worktree() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        let sid = "55555555-5555-4555-8555-555555554901";
        for case in 0..16 {
            let [has_lane, by_handoff, names_a_path, running] = [8, 4, 2, 1].map(|b| case & b != 0);
            let case = format!(
                "lane: {has_lane} handoff: {by_handoff} path: {names_a_path} running: {running}"
            );
            let repo = crate::test_support::git_repo();
            let anchor = repo.path().to_str().unwrap();
            let [own, givers] = [(); 2].map(|()| tempfile::tempdir().unwrap());
            let [own_wt, givers_wt] = [&own, &givers].map(|d| d.path().to_str().unwrap());
            let me = std::process::id();
            let _scan = ObservationOverride::set(claude_scan(if running {
                vec![scanned_claude(own_wt, sid, me)]
            } else {
                Vec::new()
            }));
            upsert_peer(
                anchor,
                PeerUpsert {
                    peer_id: Some("claude:to".into()),
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: Some(sid.into()),
                    worktree_path: own_wt.into(),
                    turn_state: Some(if running { "running" } else { "exited" }.into()),
                    pid: Some(me),
                    proc_start_ns: crate::workbench::process_birth::started_unix_nanos(me),
                    ..Default::default()
                },
            )
            .unwrap();
            let claim = |agent: &str, file: &str| {
                let files = [file.to_string()];
                register_or_update_lane(anchor, agent, "main", None, &[], &files, &[]).unwrap();
            };
            let mut held = vec!["src/given.rs"];
            if has_lane {
                claim("claude:to", "src/own.rs");
                held.push("src/own.rs");
            }
            claim("claude:from", "src/given.rs");
            let given = ["src/given.rs".to_string()];
            let path = names_a_path.then_some(givers_wt);
            if by_handoff {
                let offer = WorkHandoffOffer {
                    handoff_id: Some("hoff-own".into()),
                    title: "title".into(),
                    summary: "summary".into(),
                    from_peer: "claude:from".into(),
                    to_peer: "claude:to".into(),
                    worktree_path: path.map(str::to_string),
                    files: given.to_vec(),
                    transfer_claims: true,
                    ..Default::default()
                };
                create_work_handoff(anchor, MessageOrigin::Agent, offer).unwrap();
                let accepted = HandoffStatus::Accepted;
                transition_work_handoff(
                    anchor,
                    MessageOrigin::Agent,
                    "claude:to",
                    "hoff-own",
                    accepted,
                    None,
                    None,
                )
                .unwrap();
            } else {
                let (from, to) = ("claude:from", "claude:to");
                transfer_claims_atomic(anchor, from, to, &given, &[], path, false).unwrap();
            }
            let lanes = list_lanes(anchor).unwrap();
            assert_eq!(lanes.len(), 1, "{case}: {lanes:?}");
            assert_eq!(lanes[0].claimed_files, held, "{case}");
            let expected = match (running, has_lane) {
                (true, _) => Some(own_wt),
                (false, _) if by_handoff && (has_lane || !names_a_path) => Some(anchor),
                (false, true) => None,
                (false, false) => Some(if names_a_path { givers_wt } else { own_wt }),
            };
            assert_eq!(lanes[0].worktree_path.as_deref(), expected, "{case}");
            drop(givers);
            if running {
                let after_the_lease = now_epoch_ms() + LANE_CLAIM_TTL_MS + 60_000;
                let lanes = list_live_lanes_at(anchor, after_the_lease).unwrap();
                assert_eq!(lanes.len(), 1, "{case}: {lanes:?}");
                assert_eq!(lanes[0].claimed_files, held, "{case}");
                // Only the person says that it works somewhere else.
                let (from, to) = ("claude:from", "claude:to");
                claim(from, "src/more.rs");
                let more = ["src/more.rs".to_string()];
                transfer_claims_atomic(anchor, from, to, &more, &[], Some(anchor), true).unwrap();
                let lanes = list_lanes(anchor).unwrap();
                assert_eq!(lanes[0].worktree_path.as_deref(), Some(anchor), "{case}");
            }
        }
    }

    /// A lead names its worker before that one starts, and the record then has the lead's worktree
    /// and no process. The worktree given with the claims is where the worker will be, so the lane
    /// goes there and is kept while the worker is seen in it. A lane that the name has already, and
    /// that names no worktree, gets the recorded one: an agent that registers by its name alone has no
    /// process in its record either, and it is seen there.
    #[test]
    fn a_receiver_without_a_process_holds_a_new_lane_in_the_given_worktree() {
        use crate::insights::live_sessions::{claude_scan, scanned_claude, ObservationOverride};
        let sid = "55555555-5555-4555-8555-555555554902";
        for case in 0..16 {
            let [has_lane, by_handoff, names_a_path, has_session] =
                [8, 4, 2, 1].map(|b| case & b != 0);
            let case = format!(
                "lane: {has_lane} handoff: {by_handoff} path: {names_a_path} session: {has_session}"
            );
            let repo = crate::test_support::git_repo();
            let anchor = repo.path().to_str().unwrap();
            let [leads, workers] = [(); 2].map(|()| tempfile::tempdir().unwrap());
            let [leads_wt, workers_wt] = [&leads, &workers].map(|d| d.path().to_str().unwrap());
            let _scan = ObservationOverride::set(claude_scan(vec![scanned_claude(
                workers_wt,
                sid,
                std::process::id(),
            )]));
            upsert_peer(
                anchor,
                PeerUpsert {
                    peer_id: Some("claude:to".into()),
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    provider_session_id: has_session.then(|| sid.into()),
                    worktree_path: leads_wt.into(),
                    ..Default::default()
                },
            )
            .unwrap();
            let claim = |agent: &str, file: &str| {
                let files = [file.to_string()];
                register_or_update_lane(anchor, agent, "main", None, &[], &files, &[]).unwrap();
            };
            let mut held = vec!["src/given.rs"];
            if has_lane {
                claim("claude:to", "src/own.rs");
                held.push("src/own.rs");
            }
            claim("claude:from", "src/given.rs");
            let given = ["src/given.rs".to_string()];
            let path = names_a_path.then_some(workers_wt);
            if by_handoff {
                let offer = WorkHandoffOffer {
                    handoff_id: Some("hoff-ahead".into()),
                    title: "title".into(),
                    summary: "summary".into(),
                    from_peer: "claude:from".into(),
                    to_peer: "claude:to".into(),
                    worktree_path: path.map(str::to_string),
                    files: given.to_vec(),
                    transfer_claims: true,
                    ..Default::default()
                };
                let agent = MessageOrigin::Agent;
                create_work_handoff(anchor, agent, offer).unwrap();
                let (to, accepted) = ("claude:to", HandoffStatus::Accepted);
                transition_work_handoff(anchor, agent, to, "hoff-ahead", accepted, None, None)
                    .unwrap();
            } else {
                let (from, to) = ("claude:from", "claude:to");
                transfer_claims_atomic(anchor, from, to, &given, &[], path, false).unwrap();
            }
            let lanes = list_lanes(anchor).unwrap();
            assert_eq!(lanes.len(), 1, "{case}: {lanes:?}");
            assert_eq!(lanes[0].claimed_files, held, "{case}");
            let expected = match (has_lane, names_a_path) {
                (false, true) => Some(workers_wt),
                (false, false) => Some(leads_wt),
                (true, _) => Some(leads_wt),
            };
            assert_eq!(lanes[0].worktree_path.as_deref(), expected, "{case}");
            if expected == Some(workers_wt) {
                let after_the_lease = now_epoch_ms() + LANE_CLAIM_TTL_MS + 60_000;
                let lanes = list_live_lanes_at(anchor, after_the_lease).unwrap();
                assert_eq!(lanes.len(), 1, "{case}: {lanes:?}");
                assert_eq!(lanes[0].claimed_files, held, "{case}");
            }
        }
    }

    /// The worktree of a receiver that has ended can be gone, and a lane that names it is dropped with
    /// its next reading. What it is given is held in the main checkout then, until the next agent under
    /// its name starts, and not in the giver's worktree, which goes as well.
    #[test]
    fn an_ended_receiver_whose_worktree_is_gone_holds_what_it_is_given() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let own = tempfile::tempdir().unwrap();
        upsert_peer(
            anchor,
            PeerUpsert {
                peer_id: Some("claude:to".into()),
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("55555555-5555-4555-8555-555555554903".into()),
                worktree_path: own.path().to_str().unwrap().into(),
                turn_state: Some("exited".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let givers = tempfile::tempdir().unwrap();
        let givers_wt = givers.path().join("wt");
        let givers_wt = givers_wt.to_str().unwrap();
        for args in [
            &["commit", "-q", "--allow-empty", "-m", "init"][..],
            &["worktree", "add", "-q", "--detach", givers_wt],
        ] {
            crate::test_support::git_in(repo.path(), args);
        }
        crate::test_support::trust_repo(Path::new(givers_wt));
        drop(own);
        let (from, to) = ("claude:from", "claude:to");
        for (n, called_in) in [anchor, givers_wt].into_iter().enumerate() {
            let given = [format!("src/given{n}.rs")];
            register_or_update_lane(anchor, from, "main", None, &[], &given, &[]).unwrap();
            let moved =
                transfer_claims_atomic(called_in, from, to, &given, &[], None, false).unwrap();
            let lane = moved.to_lane.worktree_path.expect("a worktree");
            assert!(same_worktree_path(&lane, anchor), "{lane}");
            if called_in == givers_wt {
                std::fs::remove_dir_all(givers_wt).unwrap();
            }
            let lanes = list_live_lanes(anchor).unwrap();
            assert_eq!(lanes.len(), 1, "{lanes:?}");
            assert_eq!(lanes[0].claimed_files, given);
            release_lane(anchor, to).unwrap();
        }
    }

    /// A lane is released with the branch it names. That is the one of the worktree it is in, not the
    /// one of whoever recorded the receiver ahead, and a lane that is moved takes the new one.
    #[test]
    fn a_lane_names_the_branch_of_the_worktree_it_is_given() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let [leads, workers] = ["lead", "worker"].map(|n| dir.path().join(n));
        let [leads_wt, workers_wt] = [&leads, &workers].map(|p| p.to_str().unwrap());
        for args in [
            &["commit", "-q", "--allow-empty", "-m", "init"][..],
            &["worktree", "add", "-q", "-b", "feat/lead", leads_wt],
            &["worktree", "add", "-q", "-b", "feat/worker", workers_wt],
        ] {
            crate::test_support::git_in(repo.path(), args);
        }
        upsert_peer(
            anchor,
            PeerUpsert {
                peer_id: Some("claude:to".into()),
                provider: "claude".into(),
                surface: "external_cli".into(),
                worktree_path: leads_wt.into(),
                branch: Some("feat/lead".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let give = |to: &str, file: &str, path: Option<&str>, moves_lane: bool| {
            let (from, given) = ("claude:from", [file.to_string()]);
            register_or_update_lane(anchor, from, "main", None, &[], &given, &[]).unwrap();
            transfer_claims_atomic(anchor, from, to, &given, &[], path, moves_lane)
                .unwrap()
                .to_lane
        };
        let to = "claude:to";
        let lane = give(to, "src/a.rs", Some(workers_wt), false);
        assert_eq!(lane.worktree_path.as_deref(), Some(workers_wt));
        assert_eq!(lane.branch, "feat/worker");
        // As the merge of the lead's branch does when it removes the lead's worktree.
        release_lanes_matching(anchor, Some(&leads), Some("feat/lead")).unwrap();
        assert_eq!(list_live_lanes(anchor).unwrap().len(), 1);

        let lane = give(to, "src/b.rs", Some(leads_wt), true);
        assert_eq!(lane.worktree_path.as_deref(), Some(leads_wt));
        assert_eq!(lane.branch, "feat/lead");
        assert_eq!(lane.claimed_files, ["src/a.rs", "src/b.rs"]);

        // A detached one has no branch, and the lane does not keep that of the worktree it left.
        crate::test_support::git_in(&workers, &["checkout", "-q", "--detach"]);
        let lane = give(to, "src/d.rs", Some(workers_wt), true);
        assert_eq!(lane.worktree_path.as_deref(), Some(workers_wt));
        assert_ne!(lane.branch, "feat/lead");
        crate::test_support::git_in(&workers, &["checkout", "-q", "feat/worker"]);

        // A hook that runs in another checkout records that one's branch and keeps the worktree.
        upsert_peer(
            anchor,
            PeerUpsert {
                peer_id: Some("claude:other".into()),
                provider: "claude".into(),
                surface: "external_cli".into(),
                worktree_path: workers_wt.into(),
                branch: Some("feat/lead".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let lane = give("claude:other", "src/c.rs", None, false);
        assert_eq!(lane.worktree_path.as_deref(), Some(workers_wt));
        assert_eq!(lane.branch, "feat/worker");
    }

    /// An agent that registers by its name alone has no process in its record, as a worker that is
    /// still to come. A giver that names its own worktree does not say where the receiver works.
    #[test]
    fn the_givers_own_worktree_does_not_come_before_the_registered_one() {
        for case in 0..4 {
            let [by_handoff, by_lane] = [2, 1].map(|b| case & b != 0);
            let repo = crate::test_support::git_repo();
            let anchor = repo.path().to_str().unwrap();
            let [own, givers] = [(); 2].map(|()| tempfile::tempdir().unwrap());
            let own_wt = own.path().to_str().unwrap();
            let givers_wt = givers.path().to_string_lossy().into_owned();
            let givers_wt = givers_wt.as_str();
            // The giver's record can name another worktree than the one it has its claims in.
            let recorded = if by_lane { anchor } else { givers_wt };
            let claimed_in = by_lane.then_some(givers_wt);
            for (name, worktree) in [("claude:to", own_wt), ("claude:from", recorded)] {
                upsert_peer(
                    anchor,
                    PeerUpsert {
                        peer_id: Some(name.into()),
                        provider: "claude".into(),
                        surface: "external_cli".into(),
                        worktree_path: worktree.into(),
                        ..Default::default()
                    },
                )
                .unwrap();
            }
            let given = ["src/given.rs".to_string()];
            let from = "claude:from";
            register_or_update_lane(anchor, from, "main", claimed_in, &[], &given, &[]).unwrap();
            if by_handoff {
                let offer = WorkHandoffOffer {
                    handoff_id: Some("hoff-ahead".into()),
                    title: "title".into(),
                    summary: "summary".into(),
                    from_peer: "claude:from".into(),
                    to_peer: "claude:to".into(),
                    worktree_path: Some(givers_wt.into()),
                    files: given.to_vec(),
                    transfer_claims: true,
                    ..Default::default()
                };
                let agent = MessageOrigin::Agent;
                create_work_handoff(anchor, agent, offer).unwrap();
                let (to, accepted) = ("claude:to", HandoffStatus::Accepted);
                transition_work_handoff(anchor, agent, to, "hoff-ahead", accepted, None, None)
                    .unwrap();
            } else {
                let (from, to) = ("claude:from", "claude:to");
                transfer_claims_atomic(anchor, from, to, &given, &[], Some(givers_wt), false)
                    .unwrap();
            }
            drop(givers);
            let lanes = list_live_lanes(anchor).unwrap();
            assert_eq!(
                lanes.len(),
                1,
                "handoff: {by_handoff} lane: {by_lane} {lanes:?}"
            );
            assert_eq!(lanes[0].worktree_path.as_deref(), Some(own_wt));
        }
    }

    /// Where a new lane of a receiver without a recorded process goes, over every way in which the
    /// given worktree, the recorded one, the one it accepts from, and those of the giver's record and
    /// lane can be the same or missing. The first that is not the giver's is the receiver's. When that
    /// does not tell, the first counts.
    #[test]
    fn a_new_lane_goes_to_whichever_worktree_is_not_the_givers() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let (_, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
        let dirs = [0, 1, 2].map(|n| dirs[n].path().to_str().unwrap());
        let files = ["src/given.rs".to_string()];
        let names = |who: &str, n: usize| format!("claude:{who}{n}");
        for (who, n) in ["from", "to"]
            .iter()
            .flat_map(|who| [0, 1, 2].map(|n| (who, n)))
        {
            upsert_peer(
                anchor,
                PeerUpsert {
                    peer_id: Some(names(who, n)),
                    provider: "claude".into(),
                    surface: "external_cli".into(),
                    worktree_path: dirs[n].into(),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        for case in 0..3 * 4 * 4 * 4 * 4 {
            let givers = case % 3;
            let [given, recorded, accepted_in, givers_lane] =
                [3, 12, 48, 192].map(|n| dirs.get(case / n % 4).copied());
            // The fourth has no record.
            let (from, to) = (names("from", givers), names("to", case / 12 % 4));
            register_or_update_lane(anchor, &from, "main", givers_lane, &[], &files, &[]).unwrap();
            let moved = with_bus_lock(&lanes_dir, true, || {
                plan_lanes_claims_transfer_locked(
                    &lanes_dir,
                    accepted_in.unwrap_or(anchor),
                    accepted_in.is_some(),
                    &from,
                    &to,
                    &files,
                    &[],
                    given,
                    false,
                    now_epoch_ms(),
                )?
                .write()
            })
            .unwrap();
            let places = [given, recorded, accepted_in];
            let mut others = places.into_iter().flatten();
            let expected = others
                .find(|place| *place != dirs[givers] && Some(*place) != givers_lane)
                .or(places.into_iter().flatten().next())
                .unwrap_or(anchor);
            let case = format!(
                "given {given:?}, recorded {recorded:?}, accepted in {accepted_in:?}, giver's {} and {givers_lane:?}",
                dirs[givers]
            );
            let lane = moved.to_lane.worktree_path.as_deref();
            assert_eq!(lane, Some(expected), "{case}");
            assert_eq!(moved.to_worktree, expected, "{case}");
            release_lane(anchor, &to).unwrap();
        }
    }

    /// The next agent under the name of one that has ended accepts from where it works itself, and
    /// not where the one before it worked. That also places a lane that named no worktree yet.
    #[test]
    fn what_a_receiver_accepts_is_not_held_where_the_one_before_it_worked() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let earlier = tempfile::tempdir().unwrap();
        upsert_peer(
            anchor,
            PeerUpsert {
                peer_id: Some("claude:to".into()),
                provider: "claude".into(),
                surface: "external_cli".into(),
                provider_session_id: Some("55555555-5555-4555-8555-555555554904".into()),
                worktree_path: earlier.path().to_str().unwrap().into(),
                turn_state: Some("exited".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let given = ["src/given.rs".to_string()];
        let own = ["src/own.rs".to_string()];
        for (n, has_a_lane) in [false, true].into_iter().enumerate() {
            let id = format!("hoff-{n}");
            if has_a_lane {
                register_or_update_lane(anchor, "claude:to", "main", None, &[], &own, &[]).unwrap();
            }
            register_or_update_lane(anchor, "claude:from", "main", None, &[], &given, &[]).unwrap();
            give_claims(anchor, &given, None, Some(&id));
            let lanes = list_lanes(anchor).unwrap();
            let lane = lanes.iter().find(|l| l.agent_id == "claude:to").unwrap();
            assert_eq!(lane.worktree_path.as_deref(), Some(anchor), "{has_a_lane}");
            release_lane(anchor, "claude:to").unwrap();
        }
    }

    /// A receiver without a record accepts from the checkout it works in, so its lane goes there and
    /// not to the main one, which stands in for a giver's.
    #[test]
    fn an_unregistered_receiver_holds_what_it_accepts_where_it_accepts_it() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let workers = dir.path().join("worker");
        let workers_wt = workers.to_str().unwrap();
        for args in [
            &["commit", "-q", "--allow-empty", "-m", "init"][..],
            &["worktree", "add", "-q", "-b", "feat/worker", workers_wt],
        ] {
            crate::test_support::git_in(repo.path(), args);
        }
        crate::test_support::trust_repo(&workers);
        let (from, to) = ("claude:from", "claude:to");
        for (n, accepted_in) in [workers_wt, anchor].into_iter().enumerate() {
            let files = [format!("src/{n}.rs")];
            register_or_update_lane(anchor, from, "main", Some(anchor), &[], &files, &[]).unwrap();
            let id = format!("hoff-{n}");
            let offer = WorkHandoffOffer {
                handoff_id: Some(id.clone()),
                title: "title".into(),
                summary: "summary".into(),
                from_peer: from.into(),
                to_peer: to.into(),
                files: files.to_vec(),
                acceptance: vec!["done".into()],
                transfer_claims: true,
                ..Default::default()
            };
            let agent = MessageOrigin::Agent;
            create_work_handoff(anchor, agent, offer).unwrap();
            let accepted = HandoffStatus::Accepted;
            transition_work_handoff(accepted_in, agent, to, &id, accepted, None, None).unwrap();
            let lanes = list_lanes(anchor).unwrap();
            let lane = lanes.iter().find(|l| l.agent_id == to).unwrap();
            let worktree = lane.worktree_path.as_deref().unwrap();
            assert!(same_worktree_path(worktree, accepted_in), "{worktree}");
            let branch = if n == 0 { "feat/worker" } else { "main" };
            assert_eq!(lane.branch, branch);
            release_lane(anchor, to).unwrap();
        }
    }

    /// A receiver that repeats the giver's linked worktree when it accepts, while the offer names
    /// another, keeps its claims when the giver's is removed.
    #[test]
    fn a_receiver_that_repeats_the_givers_worktree_does_not_go_with_it() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let [givers, workers] = ["givers", "workers"].map(|name| dir.path().join(name));
        let [givers_wt, workers_wt] = [&givers, &workers].map(|path| path.to_str().unwrap());
        for args in [
            &["commit", "-q", "--allow-empty", "-m", "init"][..],
            &["worktree", "add", "-q", "--detach", givers_wt],
            &["worktree", "add", "-q", "--detach", workers_wt],
        ] {
            crate::test_support::git_in(repo.path(), args);
        }
        let (from, to, given) = ("claude:from", "claude:to", ["src/given.rs".to_string()]);
        let own = ["src/own.rs".to_string()];
        register_or_update_lane(anchor, to, "feat/own", None, &[], &own, &[]).unwrap();
        register_or_update_lane(anchor, from, "main", Some(givers_wt), &[], &given, &[]).unwrap();
        let (_, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        let path = Some(workers_wt);
        let moved = with_bus_lock(&lanes_dir, true, || {
            plan_lanes_claims_transfer_locked(
                &lanes_dir,
                givers_wt,
                true,
                from,
                to,
                &given,
                &[],
                path,
                false,
                now_epoch_ms(),
            )?
            .write()
        })
        .unwrap();
        assert_eq!(moved.to_worktree, workers_wt);
        // The branch is the one that the receiver named itself.
        assert_eq!(moved.to_lane.branch, "feat/own");
        std::fs::remove_dir_all(&givers).unwrap();
        let lanes = list_live_lanes(anchor).unwrap();
        assert_eq!(lanes.len(), 1, "{lanes:?}");
        assert_eq!(lanes[0].claimed_files, ["src/given.rs", "src/own.rs"]);
        let lane = lanes[0].worktree_path.as_deref().unwrap();
        assert!(same_worktree_path(lane, anchor), "{lane}");
    }

    /// A lane that names no worktree keeps naming none, but the answer says where the files went, and
    /// that they have uncommitted changes where they were.
    #[test]
    fn a_transfer_answers_with_the_worktree_it_was_given() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        std::fs::create_dir(repo.path().join("src")).unwrap();
        std::fs::write(repo.path().join("src/given.rs"), "").unwrap();
        let workers = tempfile::tempdir().unwrap();
        let workers_wt = workers.path().to_str().unwrap();
        let (from, to, given) = ("claude:from", "claude:to", ["src/given.rs".to_string()]);
        let own = ["src/own.rs".to_string()];
        register_or_update_lane(anchor, to, "main", None, &[], &own, &[]).unwrap();
        register_or_update_lane(anchor, from, "main", Some(anchor), &[], &given, &[]).unwrap();
        let moved =
            transfer_claims_atomic(anchor, from, to, &given, &[], Some(workers_wt), false).unwrap();
        assert_eq!(moved.to_lane.worktree_path, None);
        assert_eq!(moved.to_worktree.as_deref(), Some(workers_wt));
        assert!(!moved.dirty_files_warning.is_empty());

        // Also when it accepts them in a handoff and repeats the checkout that the offer came from.
        register_or_update_lane(anchor, from, "main", Some(anchor), &[], &given, &[]).unwrap();
        let (_, lanes_dir) = lanes_dir_for_repo(anchor).unwrap();
        let path = Some(workers_wt);
        let moved = with_bus_lock(&lanes_dir, true, || {
            plan_lanes_claims_transfer_locked(
                &lanes_dir,
                anchor,
                true,
                from,
                to,
                &given,
                &[],
                path,
                false,
                now_epoch_ms(),
            )?
            .write()
        })
        .unwrap();
        assert_eq!(moved.to_lane.worktree_path.as_deref(), Some(anchor));
        assert_eq!(moved.to_worktree, workers_wt);
    }

    /// The lane of a receiver that is not registered need not name a worktree, and the giver does not
    /// choose one for it. Nor does the offer of a handoff choose where the receiver's lane goes, which
    /// holds more than what is handed over.
    #[test]
    fn neither_a_transfer_nor_an_offer_says_where_the_receivers_lane_is() {
        let repo = crate::test_support::git_repo();
        let anchor = repo.path().to_str().unwrap();
        let givers = tempfile::tempdir().unwrap();
        let givers_path = givers.path().to_str().unwrap();
        let claim = |agent: &str, worktree: Option<&str>, file: &str| {
            let files = [file.to_string()];
            register_or_update_lane(anchor, agent, "main", worktree, &[], &files, &[]).unwrap();
        };
        let given = ["src/given.rs".to_string()];
        for (own, by_handoff) in [
            (None, false),
            (None, true),
            (Some(anchor), false),
            (Some(anchor), true),
        ] {
            let case = format!("{own:?} by handoff: {by_handoff}");
            claim("claude:to", own, "src/own.rs");
            claim("claude:from", Some(anchor), &given[0]);
            let id = by_handoff.then(|| format!("hoff-{}", own.is_some()));
            give_claims(anchor, &given, Some(givers_path), id.as_deref());
            let lanes = list_lanes(anchor).unwrap();
            let lane = lanes.iter().find(|l| l.agent_id == "claude:to").unwrap();
            // One that accepts says where it is itself.
            let place = own.or(by_handoff.then_some(anchor));
            assert_eq!(lane.worktree_path.as_deref(), place, "{case}");
            assert_eq!(
                lane.claimed_files,
                [given[0].as_str(), "src/own.rs"],
                "{case}"
            );
        }
        drop(givers);
        assert!(list_lanes(anchor)
            .unwrap()
            .iter()
            .any(|l| l.agent_id == "claude:to"));
    }

    /// `claude:from` gives its claims on `files` to `claude:to`, in a handoff when there is an id for
    /// one, and says that the work is in `path`.
    fn give_claims(anchor: &str, files: &[String], path: Option<&str>, handoff: Option<&str>) {
        let (from, to) = ("claude:from", "claude:to");
        let Some(id) = handoff else {
            transfer_claims_atomic(anchor, from, to, files, &[], path, false).unwrap();
            return;
        };
        let offer = WorkHandoffOffer {
            handoff_id: Some(id.into()),
            title: "title".into(),
            summary: "summary".into(),
            from_peer: from.into(),
            to_peer: to.into(),
            worktree_path: path.map(str::to_string),
            files: files.to_vec(),
            acceptance: vec!["done".into()],
            transfer_claims: true,
            ..Default::default()
        };
        create_work_handoff(anchor, MessageOrigin::Agent, offer).unwrap();
        let accepted = HandoffStatus::Accepted;
        transition_work_handoff(anchor, MessageOrigin::Agent, to, id, accepted, None, None)
            .unwrap();
    }

    /// A worktree whose status cannot be read is reported as unchecked.
    #[test]
    fn a_failed_status_is_not_a_clean_claim_transfer() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_with_untracked(dir.path(), "a.txt");
        let path = repo.to_str().unwrap();
        let files = ["a.txt".to_string()];
        assert_eq!(check_dirty_files_in_worktree(path, &files), ["a.txt"]);
        fs::write(repo.join(".git/index"), "not an index").unwrap();
        let warning = check_dirty_files_in_worktree(path, &files);
        assert_eq!(warning.len(), 1, "{warning:?}");
        assert!(warning[0].contains("could not be checked"), "{warning:?}");
    }

    /// Git reports an edit outside the cone of a sparse worktree once the file is
    /// on disk, and so must every check that reads the status in process.
    #[test]
    fn an_edit_outside_a_sparse_cone_is_dirty() {
        use crate::test_support::env::{bind_env, env_serial};
        use crate::test_support::git_in;
        let serial = env_serial();
        let _env = bind_env(&serial).remove("GIT_CONFIG_GLOBAL");
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        for sub in ["a", "b"] {
            fs::create_dir_all(repo.join(sub)).unwrap();
            fs::write(repo.join(sub).join("f"), "one\n").unwrap();
        }
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "init"]);
        let sparse = dir.path().join("sparse");
        let sparse_arg = sparse.to_str().unwrap();
        git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "--no-checkout",
                "-b",
                "s",
                sparse_arg,
            ],
        );
        git_in(&sparse, &["sparse-checkout", "set", "--cone", "a"]);
        git_in(&sparse, &["checkout", "-q", "s"]);
        assert!(!sparse.join("b").exists(), "b must be outside the cone");
        fs::create_dir_all(sparse.join("b")).unwrap();
        fs::write(sparse.join("b/f"), "two\n").unwrap();

        assert_eq!(read_worktree_dirty_paths(&sparse).unwrap().tracked, ["b/f"]);
        assert_eq!(
            check_dirty_files_in_worktree(sparse_arg, &["b/f".to_string()]),
            ["b/f"]
        );
    }

    /// Git children do not see `GIT_CONFIG_GLOBAL`, so a file only its
    /// `core.excludesFile` ignores is still untracked.
    #[test]
    fn dirty_paths_list_a_file_only_git_config_global_ignores() {
        use crate::test_support::env::{bind_env, env_serial, hermetic};
        let serial = env_serial();
        let dir = tempfile::tempdir().unwrap();
        let excludes = dir.path().join("excludes");
        fs::write(&excludes, "hidden.txt\n").unwrap();
        let global = dir.path().join("gitconfig");
        let pinned = fs::read_to_string(hermetic::pinned_git_config()).unwrap();
        let path = excludes.to_string_lossy().replace('\\', "/");
        fs::write(
            &global,
            format!("{pinned}\n[core]\n\texcludesFile = \"{path}\"\n"),
        )
        .unwrap();
        let repo = repo_with_untracked(dir.path(), "hidden.txt");
        let _env = bind_env(&serial).set("GIT_CONFIG_GLOBAL", &global);
        let dirty = read_worktree_dirty_paths(&repo).unwrap();
        assert_eq!(dirty.untracked, ["hidden.txt"]);
    }

    /// A file the repository's config includes is read again for each check.
    #[test]
    fn dirty_paths_follow_an_included_config_file_that_changed() {
        use crate::test_support::env::{bind_env, env_serial};
        let serial = env_serial();
        let _env = bind_env(&serial).remove("GIT_CONFIG_GLOBAL");
        let dir = tempfile::tempdir().unwrap();
        let excludes = dir.path().join("excludes");
        fs::write(&excludes, "hidden.txt\n").unwrap();
        let included = dir.path().join("included");
        let path = |p: &Path| p.to_string_lossy().replace('\\', "/");
        fs::write(
            &included,
            format!("[core]\n\texcludesFile = \"{}\"\n", path(&excludes)),
        )
        .unwrap();
        let repo = repo_with_untracked(dir.path(), "hidden.txt");
        crate::test_support::git_in(&repo, &["config", "include.path", &path(&included)]);
        assert!(read_worktree_dirty_paths(&repo)
            .unwrap()
            .untracked
            .is_empty());
        fs::write(&included, "").unwrap();
        assert_eq!(
            read_worktree_dirty_paths(&repo).unwrap().untracked,
            ["hidden.txt"]
        );
    }

    #[test]
    fn a_pair_git_gives_no_answer_for_is_reported() {
        let pair = |reason: Option<&str>| OdbPairConflict {
            worktree_a: "/a".into(),
            branch_a: Some("one".into()),
            worktree_b: "/b".into(),
            branch_b: Some("two".into()),
            state: "unknown".into(),
            paths: Vec::new(),
            paths_total: 0,
            reason: reason.map(String::from),
        };
        for reason in [Some("the time was up"), None] {
            let error = unanswered_pair(&pair(reason), || true).expect("reported");
            assert_eq!(error.worktree, "/a");
            assert!(error.error.contains("two was not established"), "{error:?}");
        }
        let unrelated = pair(Some(UNRELATED_HISTORIES));
        assert_eq!(unanswered_pair(&unrelated, || true), None);
        assert!(unanswered_pair(&unrelated, || false).is_some());
    }

    /// Two branches that change one line conflict. A clone of only their last
    /// commits has no common ancestor for them, and git says of the two what it
    /// says of an unrelated history. The preflight must not take it for one.
    #[test]
    fn a_shallow_clone_does_not_hide_a_pair_as_unrelated() {
        use crate::test_support::{git_in, git_repo, trust_repo, write};
        let main = git_repo();
        let source = main.path().canonicalize().unwrap();
        let commit = |text: &str, message: &str| {
            write(&source, "shared.txt", text);
            git_in(&source, &["add", "shared.txt"]);
            git_in(&source, &["commit", "-q", "-m", message]);
        };
        commit("base\n", "base");
        git_in(&source, &["branch", "other"]);
        commit("one\n", "one");
        git_in(&source, &["checkout", "-q", "other"]);
        commit("two\n", "two");

        let parent = tempfile::tempdir().unwrap();
        let clone = parent.path().join("clone");
        let url = format!("file://{}", source.display());
        git_in(
            parent.path(),
            &[
                "clone",
                "-q",
                "--depth",
                "1",
                "--no-single-branch",
                &url,
                clone.to_str().unwrap(),
            ],
        );
        trust_repo(&clone);
        let clone = clone.canonicalize().unwrap();
        let first = crate::engine::git_cli::git_text(
            &source,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads"],
        )
        .unwrap();
        let first = first.lines().find(|name| *name != "other").unwrap();
        let linked = parent.path().join("linked");
        git_in(
            &clone,
            &[
                "worktree",
                "add",
                "-q",
                "--detach",
                linked.to_str().unwrap(),
                &format!("origin/{first}"),
            ],
        );

        let repo = clone.to_str().unwrap();
        let verdict = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: Some(repo.to_string()),
            candidate_files: vec!["shared.txt".to_string()],
            scope_source: PreflightScopeSource::Explicit,
            ..LaunchPreflightRequest::default()
        })
        .unwrap();
        assert!(
            verdict
                .scan_errors
                .iter()
                .any(|e| e.error.contains(UNRELATED_HISTORIES)),
            "{verdict:?}"
        );
        assert!(!verdict.ok, "{verdict:?}");
    }

    /// Git refuses to merge two histories with nothing in common. A worktree of
    /// that kind beside the checkout is no reason to ask at every launch; as the
    /// branch the launch is meant for, it leaves the preflight undecided.
    #[test]
    fn an_unrelated_history_counts_only_as_the_target_of_a_launch() {
        use crate::test_support::{git_in, git_repo, write};
        let main = git_repo();
        let root = main.path().canonicalize().unwrap();
        write(&root, "kept.txt", "kept\n");
        git_in(&root, &["add", "kept.txt"]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let text = |args: &[&str]| {
            crate::engine::git_cli::git_text(&root, args)
                .unwrap()
                .trim()
                .to_string()
        };
        let island = text(&["commit-tree", "HEAD^{tree}", "-m", "island"]);
        let parent = tempfile::tempdir().unwrap();
        let linked = parent.path().join("island");
        let linked = linked.to_str().unwrap();
        git_in(
            &root,
            &["worktree", "add", "-q", "-b", "island", linked, &island],
        );

        let repo = root.to_str().unwrap();
        let verdict_for = |target_branch: Option<&str>| {
            evaluate_launch_preflight(&LaunchPreflightRequest {
                repo_path: repo.to_string(),
                checkout_path: Some(repo.to_string()),
                candidate_files: vec!["other.txt".to_string()],
                scope_source: PreflightScopeSource::Explicit,
                target_branch: target_branch.map(String::from),
                ..LaunchPreflightRequest::default()
            })
            .unwrap()
        };
        let names_it = |verdict: &LaunchPreflightVerdict| {
            verdict
                .scan_errors
                .iter()
                .any(|e| e.error.contains(UNRELATED_HISTORIES))
        };
        let beside = verdict_for(None);
        assert!(!names_it(&beside), "{beside:?}");

        let meant_for = verdict_for(Some("island"));
        assert!(names_it(&meant_for), "{meant_for:?}");
        assert!(meant_for.degraded, "{meant_for:?}");
        assert!(!meant_for.ok, "{meant_for:?}");
        assert!(!meant_for.blocked, "{meant_for:?}");
    }

    /// A worktree with more uncommitted paths than are compared makes the
    /// preflight answer incomplete, not free of overlap.
    #[test]
    fn dirty_paths_beyond_the_limit_leave_the_preflight_undecided() {
        let dir = tempfile::tempdir().unwrap();
        let repo = repo_with_untracked(dir.path(), "zz_last.txt");
        assert!(!read_worktree_dirty_paths(&repo).unwrap().truncated);
        for i in 0..MAX_PREFLIGHT_DIRTY_PATHS - 1 {
            fs::write(repo.join(format!("f{i:03}.txt")), "x\n").unwrap();
        }
        assert!(
            !read_worktree_dirty_paths(&repo).unwrap().truncated,
            "exactly the limit is complete"
        );
        fs::write(repo.join("f999.txt"), "x\n").unwrap();
        let dirty = read_worktree_dirty_paths(&repo).unwrap();
        assert!(dirty.truncated);
        assert!(!dirty.untracked.contains(&"zz_last.txt".to_string()));

        let verdict = evaluate_launch_preflight(&LaunchPreflightRequest {
            repo_path: repo.to_string_lossy().into_owned(),
            checkout_path: Some(repo.to_string_lossy().into_owned()),
            candidate_files: vec!["zz_last.txt".to_string()],
            scope_source: PreflightScopeSource::Explicit,
            ..LaunchPreflightRequest::default()
        })
        .unwrap();
        assert!(
            verdict
                .scan_errors
                .iter()
                .any(|e| e.error.contains("uncommitted paths were compared")),
            "{verdict:?}"
        );
        assert!(!verdict.ok, "{verdict:?}");
    }

    #[test]
    fn read_worktree_dirty_paths_uses_gix_status_without_spawning_git() {
        use crate::test_support::git_in;
        let serial = crate::test_support::env::env_serial();
        let _env = crate::test_support::env::bind_env(&serial).remove("GIT_CONFIG_GLOBAL");
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Test User"]);
        git_in(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("tracked.txt"), "initial\n").unwrap();
        git_in(&repo, &["add", "tracked.txt"]);
        git_in(&repo, &["commit", "-q", "-m", "init"]);

        // Make one tracked modification and one untracked file.
        fs::write(repo.join("tracked.txt"), "modified\n").unwrap();
        fs::write(repo.join("new_file.txt"), "untracked\n").unwrap();

        let spawns_before = crate::engine::process::spawn_log::spawns_in(&repo).len();
        let DirtyPaths {
            tracked, untracked, ..
        } = read_worktree_dirty_paths(&repo).expect("read_worktree_dirty_paths");
        let spawns_after = crate::engine::process::spawn_log::spawns_in(&repo).len();

        assert_eq!(tracked, vec!["tracked.txt".to_string()]);
        assert_eq!(untracked, vec!["new_file.txt".to_string()]);
        assert_eq!(
            spawns_after, spawns_before,
            "read_worktree_dirty_paths must use in-process gix_status without spawning git"
        );
    }

    #[test]
    fn merge_file_claims_into_radar_holders_preserves_claimed_symbols() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let git_in = |args: &[&str]| {
            use crate::procguard::LockedSpawn;
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&root)
                .status_locked()
                .expect("spawn git");
            assert!(status.success(), "git {args:?} failed");
        };
        git_in(&["init", "-b", "main"]);
        git_in(&["config", "user.email", "test@example.com"]);
        git_in(&["config", "user.name", "Test"]);
        fs::write(root.join("lib.rs"), "pub fn alpha() {}\n").unwrap();
        git_in(&["add", "."]);
        git_in(&["commit", "-m", "init"]);
        crate::test_support::trust_repo(&root);

        let now = crate::insights::claims::now_ms();
        let claims_file = root.join(".git/gitpulse/file-claims.jsonl");
        fs::create_dir_all(claims_file.parent().unwrap()).unwrap();
        let row_new = serde_json::json!({
            "v": 1,
            "source": "declared",
            "session_id": null,
            "run_id": "run-sym-new",
            "path": "lib.rs",
            "worktree": root.to_string_lossy(),
            "ts_ms": now,
            "cwd": null,
            "claimed_symbols": ["auth::verify", "session::refresh"]
        });
        let row_existing = serde_json::json!({
            "v": 1,
            "source": "declared",
            "session_id": null,
            "run_id": "lane:agent-existing",
            "path": "other.rs",
            "worktree": root.to_string_lossy(),
            "ts_ms": now,
            "cwd": null,
            "claimed_symbols": ["billing::charge"]
        });
        fs::write(&claims_file, format!("{}\n{}\n", row_new, row_existing)).unwrap();

        let existing_holder = AgentLaneClaim {
            agent_id: "agent-existing".to_string(),
            branch: "main".to_string(),
            worktree_path: Some(root.to_string_lossy().into_owned()),
            sparse_cone: Vec::new(),
            claimed_files: vec!["existing.rs".to_string()],
            claimed_symbols: vec!["core::init".to_string()],
            file_symbols: BTreeMap::new(),
            updated_at_ms: now,
            expires_at_ms: None,
            owner_pid: None,
            owner_proc_start_ns: None,
            owner_proc_identity: None,
            session_id: None,
            handed_over_files: Vec::new(),
            handed_over_symbols: Vec::new(),
        };
        let mut scan_errors = Vec::new();
        let merged = merge_file_claims_into_radar_holders(
            &root,
            &[existing_holder],
            &[],
            &mut scan_errors,
            &root,
        );
        assert!(scan_errors.is_empty(), "{scan_errors:?}");

        let new_holder = merged
            .iter()
            .find(|h| h.agent_id == "run:run-sym-new")
            .expect("new holder created from file-claims.jsonl");
        assert_eq!(
            new_holder.claimed_symbols,
            vec!["auth::verify", "session::refresh"]
        );

        let updated_existing = merged
            .iter()
            .find(|h| h.agent_id == "agent-existing")
            .expect("existing holder preserved");
        assert_eq!(
            updated_existing.claimed_symbols,
            vec!["billing::charge", "core::init"]
        );
    }
}
