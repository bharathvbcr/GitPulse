import type { CollisionRisk } from "../insights/types";

export type MergeTrainLaneStatus =
  | "queued"
  | "verified_ready"
  | "conflict_paused"
  | "landed"
  | "held"
  | "failed";

export interface MergeTrainLane {
  branch: string;
  worktree_path: string | null;
  position: number;
  status: MergeTrainLaneStatus;
  source_oid: string | null;
  proposal_ref: string | null;
  conflict_paths: string[];
  error_code: string | null;
  error_message: string | null;
  pr_number: number | null;
  updated_at_ms: number;
}

export interface MergeTrainEnqueueLaneInput {
  branch: string;
  worktree_path?: string | null;
  source_oid?: string | null;
  pr_number?: number | null;
}

export interface MergeTrainEnqueueRequest {
  target_branch?: string | null;
  lanes: MergeTrainEnqueueLaneInput[];
  verify_in_scratch?: boolean | null;
  remove_worktrees?: boolean | null;
}

export interface ProposalSummary {
  ref_name: string;
  branch_hash: string;
  source_commit_oid: string;
  proposal_commit_oid: string;
  tree_oid: string;
  tip_oid: string;
  committer_unix: number;
  resolver: string;
  requested_by: string;
}

export interface MergeTrainSnapshot {
  repo_path: string;
  target_branch: string;
  verify_in_scratch: boolean;
  remove_worktrees: boolean;
  lanes: MergeTrainLane[];
  collisions: CollisionRisk | null;
  proposals: ProposalSummary[];
  updated_at_ms: number;
}

export interface CiAutoFixPlaybook {
  id: string;
  name: string;
  enabled: boolean;
  workflow_pattern: string;
  check_pattern: string;
  branch_prefix: string;
  launcher: string;
  instruction_template: string;
  max_retries: number;
  cooldown_secs: number;
  labels: string[];
}

export interface CiPlaybookEventRecord {
  id: number;
  repo_path: string;
  branch: string;
  workflow_name: string;
  check_name: string;
  run_id: number;
  head_sha: string;
  decision: string;
  task_id: string | null;
  attempt_number: number | null;
  max_retries: number | null;
  remaining_retries: number | null;
  skip_reason: string | null;
  launcher: string | null;
  created_at_ms: number;
}

export interface CiPlaybookStatusSnapshot {
  repo_path: string;
  watched_prefixes: string[];
  worker_enabled: boolean;
  playbooks: CiAutoFixPlaybook[];
  recent_events: CiPlaybookEventRecord[];
}

export interface CiPlaybookTriggerRequest {
  branch: string;
  workflow_name: string;
  check_name?: string | null;
  run_id?: number | null;
  head_sha?: string | null;
  run_url?: string | null;
  raw_log?: string | null;
}

export interface CiPlaybookTriggerResult {
  evaluation:
    | { decision: "trigger"; task_id: string; branch: string; attempt_number: number; remaining_retries: number }
    | { decision: "skip"; kind: string };
  status: CiPlaybookStatusSnapshot;
}
