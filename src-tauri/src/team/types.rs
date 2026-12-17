//! Wire payloads for Team Space lifecycle, roster management, kill switch, and
//! Git-native Space backlogs (`cmd_team_*`).
//!
//! Every IPC return struct here is mirrored 1-to-1 in `src/lib/team/types.ts`
//! and checked by `scripts/check-coverage-types.mjs`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Granular Team Space role assigned via signed space manifests.
///
/// Ordered from highest to lowest privilege: `owner` > `admin` > `approver` >
/// `developer` > `auditor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpaceRole {
    Owner,
    Admin,
    Approver,
    Developer,
    Auditor,
}

impl SpaceRole {
    /// All five canonical role names supported in signed space manifests.
    pub const ALL: [&'static str; 5] = ["owner", "admin", "approver", "developer", "auditor"];

    /// Parses a role name from a signed manifest or wire payload.
    /// Maps legacy `"member"` to `Developer`; returns `None` for unrecognized strings.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "approver" => Some(Self::Approver),
            "developer" | "member" => Some(Self::Developer),
            "auditor" => Some(Self::Auditor),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Approver => "approver",
            Self::Developer => "developer",
            Self::Auditor => "auditor",
        }
    }

    /// Whether this role has administrative authority (kill switch, roster
    /// management, and signing Space roster manifests).
    pub const fn can_admin(self) -> bool {
        matches!(self, Self::Owner | Self::Admin)
    }

    /// Whether this role can mutate Space backlog tasks.
    pub const fn can_edit_backlog(self) -> bool {
        !matches!(self, Self::Auditor)
    }
}

impl std::fmt::Display for SpaceRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Where Team Space and the kill switch stand on this machine, from local state
/// only: asking is never an error and never touches the network.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamStatus {
    /// `"present"` when this build compiled the team code, else `"absent"`.
    pub build: &'static str,
    /// Whether the opt-in Team Space gate is enabled in `tools.json`.
    pub enabled: bool,
    /// Stable local device id for this host.
    pub device_id: Option<String>,
    /// Local account identifier derived from the host's Ed25519 identity key.
    pub local_account: Option<String>,
    /// 64-character lowercase hex SHA-256 fingerprint of this host's Ed25519
    /// identity public key.
    pub identity_fingerprint: Option<String>,
    /// Why the local Team Space state is unusable. While set, fail-closed
    /// checks refuse Space backlog pushes and paused-space work.
    pub problem: Option<String>,
    pub attachments: Vec<TeamAttachment>,
    /// The last accepted kill switch state for each known space.
    pub spaces: Vec<TeamSpaceState>,
}

impl TeamStatus {
    /// Empty baseline status when Team Space is off or uninitialized.
    pub fn absent() -> Self {
        Self {
            build: "absent",
            enabled: false,
            device_id: None,
            local_account: None,
            identity_fingerprint: None,
            problem: None,
            attachments: Vec::new(),
            spaces: Vec::new(),
        }
    }
}

/// One repository the person attached to a Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamAttachment {
    /// The checkout path the person chose when attaching.
    pub path: String,
    pub space_id: String,
}

/// The last kill switch state accepted for one Space.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceState {
    pub space_id: String,
    /// `"running"` or `"paused"`.
    pub state: &'static str,
    pub seq: i64,
    pub reason: Option<String>,
    pub verified: bool,
    pub unverified_reason: Option<String>,
    pub signer_device: Option<String>,
    pub accepted_at: Option<i64>,
    pub checked_at: Option<i64>,
    pub last_error: Option<String>,
    pub enforce_pause_lock: bool,
    pub quorum_required: u8,
    pub require_peer_review: bool,
}

/// A Team Space this machine belongs to (`cmd_team_list_spaces`, `cmd_team_create_space`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpace {
    pub space_id: String,
    pub name: String,
    /// One of `"owner"`, `"admin"`, `"approver"`, `"developer"`, or `"auditor"`.
    pub role: String,
    pub require_grants: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_limit: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub billing_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_period_end: Option<String>,
}

/// One member of a Team Space (`cmd_team_list_members`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceMember {
    pub account: String,
    pub login: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub joined_at: Option<String>,
    pub device_count: u32,
}

/// Result of inviting an account to a Team Space (`cmd_team_invite_member`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceInvite {
    pub space_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// Result of removing a member from a Team Space (`cmd_team_remove_member`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceMemberRemoval {
    pub space_id: String,
    pub account: String,
    pub removed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_limit: Option<u32>,
}

/// A deduplicated member of a Team Space (`cmd_team_list_space_members`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceDeviceMember {
    pub account: String,
    pub login: String,
    pub role: String,
}

/// What `cmd_team_pause_space` and `cmd_team_resume_space` recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSwitch {
    pub space_id: String,
    /// `"running"` or `"paused"`.
    pub state: &'static str,
    pub seq: i64,
    pub applied: bool,
}

/// An invite minted for a Team Space (`cmd_team_create_invite`), including the
/// trust-anchored `waylode://space/join` URI built from the admin's Ed25519
/// identity fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceInviteBundle {
    pub space_id: String,
    pub code: String,
    pub expires_at: Option<String>,
    pub admin_fingerprint: Option<String>,
    pub invite_uri: Option<String>,
}

/// Outcome of joining a Team Space (`cmd_team_join_space`), including the
/// pinned admin identity details when joined with a trust-anchored fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceJoinResult {
    pub space: TeamSpace,
    pub pinned_admin_account: Option<String>,
    pub pinned_admin_fingerprint: Option<String>,
}

/// One registered device in a Space's device roster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceDevice {
    pub device_id: String,
    pub account: String,
    pub login: String,
    pub role: String,
    pub name: String,
    pub kind: String,
    pub has_x25519_key: bool,
    pub certified: bool,
}

/// Combined member and device roster for a Team Space (`cmd_team_list_space_roster`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TeamSpaceRoster {
    pub space_id: String,
    pub members: Vec<TeamSpaceMember>,
    pub devices: Vec<TeamSpaceDevice>,
    pub manifest_version: u64,
    pub manifest_verified: bool,
    pub signer_account: Option<String>,
}

// ── Signed Space Roster Manifest ─────────────────────────────────────────────

/// One verified member entry inside the signed Space roster manifest stored at
/// `manifest/roster.json` on the orphan backlog ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RosterMember {
    pub account: String,
    pub login: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_b64: Option<String>,
    pub joined_at: String,
}

/// Ed25519-signed Space roster manifest committed to `manifest/roster.json` on
/// `refs/waylode/space/<space_id>/backlog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedRosterManifest {
    pub schema_version: u32,
    pub space_id: String,
    pub space_name: String,
    pub version: u64,
    pub updated_at: String,
    pub signer_account: String,
    pub signer_public_key_b64: String,
    pub members: Vec<RosterMember>,
    pub signature_b64: String,
}

// ── Git-native Space Backlog Schema ──────────────────────────────────────────

/// One checklist item inside a Space task file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceChecklistItem {
    pub id: String,
    pub text: String,
    pub done: bool,
}

/// One typed cross-task relation inside a Space task file.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceTaskRelation {
    /// One of `"blocks"`, `"blocked_by"`, `"parent"`, `"child"`, `"relates_to"`, `"duplicate_of"`.
    pub kind: String,
    pub target_task_uid: String,
}

/// One pull request link attached to a Space task (`https://` only).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpacePrLink {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
}

/// Explicit archive or delete tombstone stored in the task file so deletions
/// and archives are auditable in Git history and participate in three-way merges.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceTaskTombstone {
    /// `"archived"` or `"deleted"`.
    pub state: String,
    pub actor: String,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Canonical structured Space task file persisted at `tasks/<task_uid>.json` on
/// `refs/waylode/space/<space_id>/backlog`.
///
/// Intentionally excludes local filesystem paths, local Git branch bindings,
/// agent logs, and non-engineering PM fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceTaskRecord {
    pub schema_version: u32,
    pub task_uid: String,
    pub space_id: String,
    pub title: String,
    pub description: String,
    pub kind: String,
    pub status: String,
    pub priority: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub checklist: Vec<SpaceChecklistItem>,
    #[serde(default)]
    pub relations: Vec<SpaceTaskRelation>,
    #[serde(default)]
    pub pr_links: Vec<SpacePrLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tombstone: Option<SpaceTaskTombstone>,
    pub created_by: String,
    pub created_at: String,
    pub updated_by: String,
    pub updated_at: String,
}

/// Input payload from the UI to create or update a Space task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceTaskInput {
    #[serde(default)]
    pub task_uid: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub assignee: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub due_date: Option<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub checklist: Vec<SpaceChecklistItem>,
    #[serde(default)]
    pub relations: Vec<SpaceTaskRelation>,
    #[serde(default)]
    pub pr_links: Vec<SpacePrLink>,
    #[serde(default)]
    pub repo_hint: Option<String>,
}

/// Explicit, user-initiated binding of a Space task to a local working branch.
/// Stored only in the isolated local cache, never committed to the orphan ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceBacklogLocalBinding {
    pub space_id: String,
    pub task_uid: String,
    pub repo_path: String,
    pub branch_name: String,
    pub bound_at: i64,
}

/// Indexed view of a Space task served to the Team Space Backlog tab from
/// `space-backlog-cache.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceTaskSummary {
    pub task: SpaceTaskRecord,
    pub assignee_verified: bool,
    pub validation_warnings: Vec<String>,
    pub local_binding: Option<SpaceBacklogLocalBinding>,
}

/// Result of indexing and listing a Space backlog from its orphan Git ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceBacklogListResult {
    pub space_id: String,
    pub ref_name: String,
    pub head_oid: Option<String>,
    pub roster_verified: bool,
    pub roster_version: u64,
    pub tasks: Vec<SpaceTaskSummary>,
}

/// One field diff in a Space task's Git commit history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceTaskFieldDiff {
    pub field: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// One commit in a Space task's auditable Git history on the orphan ref.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceTaskHistoryEntry {
    pub commit_oid: String,
    pub author_name: String,
    pub author_email: String,
    pub timestamp: i64,
    pub subject: String,
    pub action: Option<String>,
    pub roster_account: Option<String>,
    pub diffs: Vec<SpaceTaskFieldDiff>,
}

/// A single field-level three-way merge conflict on a Space task file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceBacklogFieldConflict {
    pub field: String,
    pub base_json: Option<String>,
    pub ours_json: Option<String>,
    pub theirs_json: Option<String>,
}

/// All field-level conflicts detected for one Space task during three-way merge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceBacklogFileConflict {
    pub task_uid: String,
    pub path: String,
    pub field_conflicts: Vec<SpaceBacklogFieldConflict>,
}

/// User's chosen resolution for one conflicting field (`"ours"`, `"theirs"`, or `"custom"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceBacklogFieldResolution {
    pub task_uid: String,
    pub field: String,
    /// `"ours"`, `"theirs"`, or `"custom"`.
    pub choice: String,
    #[serde(default)]
    pub custom_json: Option<String>,
}

/// Outcome of merging two divergent commits on `refs/waylode/space/<space_id>/backlog`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceBacklogMergeResult {
    pub space_id: String,
    pub ref_name: String,
    pub merged: bool,
    pub fast_forward: bool,
    pub commit_oid: Option<String>,
    pub base_oid: Option<String>,
    pub ours_oid: String,
    pub theirs_oid: String,
    pub auto_merged_tasks: Vec<String>,
    pub conflicts: Vec<SpaceBacklogFileConflict>,
}

/// Outcome of pushing or fetching a Space backlog orphan ref against a Git remote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SpaceBacklogSyncResult {
    pub space_id: String,
    pub remote: String,
    pub ref_name: String,
    pub remote_oid: Option<String>,
    pub local_oid: Option<String>,
    pub status: String,
    pub merge: Option<SpaceBacklogMergeResult>,
    pub extra: BTreeMap<String, String>,
}
