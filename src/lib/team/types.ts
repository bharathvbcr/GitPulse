/**
 * Wire types for Team Space lifecycle, signed roster management, kill switch,
 * and Git-native Space backlogs (`cmd_team_*`).
 *
 * Mirrored 1-to-1 with `src-tauri/src/team/types.rs` and checked by
 * `scripts/check-coverage-types.mjs`.
 */

export type SpaceRole = "owner" | "admin" | "approver" | "developer" | "auditor";

export interface TeamAttachment {
  path: string;
  space_id: string;
}

export interface TeamSpaceState {
  space_id: string;
  state: "running" | "paused";
  seq: number;
  reason: string | null;
  verified: boolean;
  unverified_reason: string | null;
  signer_device: string | null;
  accepted_at: number | null;
  checked_at: number | null;
  last_error: string | null;
  enforce_pause_lock: boolean;
  quorum_required: number;
  require_peer_review: boolean;
}

export interface TeamStatus {
  build: "present" | "absent";
  enabled: boolean;
  device_id: string | null;
  local_account: string | null;
  identity_fingerprint: string | null;
  problem: string | null;
  attachments: TeamAttachment[];
  spaces: TeamSpaceState[];
}

export interface TeamSpace {
  space_id: string;
  name: string;
  role: string;
  require_grants: boolean;
  seat_limit?: number;
  member_count?: number;
  billing_status?: string;
  current_period_end?: string;
}

export interface TeamSpaceMember {
  account: string;
  login: string;
  role: string;
  joined_at?: string;
  device_count: number;
}

export interface TeamSpaceInvite {
  space_id: string;
  account?: string;
  code?: string;
  role: string;
  expires_at?: string;
}

export interface TeamSpaceMemberRemoval {
  space_id: string;
  account: string;
  removed: boolean;
  member_count?: number;
  seat_limit?: number;
}

export interface TeamSpaceDeviceMember {
  account: string;
  login: string;
  role: string;
}

export interface TeamSwitch {
  space_id: string;
  state: "running" | "paused";
  seq: number;
  applied: boolean;
}

export interface TeamSpaceInviteBundle {
  space_id: string;
  code: string;
  expires_at: string | null;
  admin_fingerprint: string | null;
  invite_uri: string | null;
}

export interface TeamSpaceJoinResult {
  space: TeamSpace;
  pinned_admin_account: string | null;
  pinned_admin_fingerprint: string | null;
}

export interface TeamSpaceDevice {
  device_id: string;
  account: string;
  login: string;
  role: string;
  name: string;
  kind: string;
  has_x25519_key: boolean;
  certified: boolean;
}

export interface TeamSpaceRoster {
  space_id: string;
  members: TeamSpaceMember[];
  devices: TeamSpaceDevice[];
  manifest_version: number;
  manifest_verified: boolean;
  signer_account: string | null;
}

export interface RosterMember {
  account: string;
  login: string;
  role: string;
  public_key_b64?: string;
  joined_at: string;
}

export interface SignedRosterManifest {
  schema_version: number;
  space_id: string;
  space_name: string;
  version: number;
  updated_at: string;
  signer_account: string;
  signer_public_key_b64: string;
  members: RosterMember[];
  signature_b64: string;
}

export interface SpaceChecklistItem {
  id: string;
  text: string;
  done: boolean;
}

export interface SpaceTaskRelation {
  kind: string;
  target_task_uid: string;
}

export interface SpacePrLink {
  url: string;
  title?: string;
  state?: string;
}

export interface SpaceTaskTombstone {
  state: string;
  actor: string;
  at: string;
  reason?: string;
}

export interface SpaceTaskRecord {
  schema_version: number;
  task_uid: string;
  space_id: string;
  title: string;
  description: string;
  kind: string;
  status: string;
  priority: number;
  assignee?: string;
  labels: string[];
  due_date?: string;
  acceptance_criteria: string[];
  checklist: SpaceChecklistItem[];
  relations: SpaceTaskRelation[];
  pr_links: SpacePrLink[];
  repo_hint?: string;
  tombstone?: SpaceTaskTombstone;
  created_by: string;
  created_at: string;
  updated_by: string;
  updated_at: string;
}

export interface SpaceTaskInput {
  task_uid?: string | null;
  title: string;
  description?: string;
  kind?: string | null;
  status?: string | null;
  priority?: number | null;
  assignee?: string | null;
  labels?: string[];
  due_date?: string | null;
  acceptance_criteria?: string[];
  checklist?: SpaceChecklistItem[];
  relations?: SpaceTaskRelation[];
  pr_links?: SpacePrLink[];
  repo_hint?: string | null;
}

export interface SpaceBacklogLocalBinding {
  space_id: string;
  task_uid: string;
  repo_path: string;
  branch_name: string;
  bound_at: number;
}

export interface SpaceTaskSummary {
  task: SpaceTaskRecord;
  assignee_verified: boolean;
  validation_warnings: string[];
  local_binding: SpaceBacklogLocalBinding | null;
}

export interface SpaceBacklogListResult {
  space_id: string;
  ref_name: string;
  head_oid: string | null;
  roster_verified: boolean;
  roster_version: number;
  tasks: SpaceTaskSummary[];
}

export interface SpaceTaskFieldDiff {
  field: string;
  before: string | null;
  after: string | null;
}

export interface SpaceTaskHistoryEntry {
  commit_oid: string;
  author_name: string;
  author_email: string;
  timestamp: number;
  subject: string;
  action: string | null;
  roster_account: string | null;
  diffs: SpaceTaskFieldDiff[];
}

export interface SpaceBacklogFieldConflict {
  field: string;
  base_json: string | null;
  ours_json: string | null;
  theirs_json: string | null;
}

export interface SpaceBacklogFileConflict {
  task_uid: string;
  path: string;
  field_conflicts: SpaceBacklogFieldConflict[];
}

export interface SpaceBacklogFieldResolution {
  task_uid: string;
  field: string;
  choice: "ours" | "theirs" | "custom";
  custom_json?: string | null;
}

export interface SpaceBacklogMergeResult {
  space_id: string;
  ref_name: string;
  merged: boolean;
  fast_forward: boolean;
  commit_oid: string | null;
  base_oid: string | null;
  ours_oid: string;
  theirs_oid: string;
  auto_merged_tasks: string[];
  conflicts: SpaceBacklogFileConflict[];
}

export interface SpaceBacklogSyncResult {
  space_id: string;
  remote: string;
  ref_name: string;
  remote_oid: string | null;
  local_oid: string | null;
  status: string;
  merge: SpaceBacklogMergeResult | null;
  extra: Record<string, string>;
}
