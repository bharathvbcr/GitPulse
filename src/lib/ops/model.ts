import { invoke } from "../ipc/invoke";
import type { PolicyVerdict } from "../stores/harnessStore";
import type { Omissions } from "../diff/turnCheckpoints";

export interface BranchCleanupCandidate {
  name: string;
  /** Tip SHA for restore via `createBranch(name, tip)` after delete. */
  tip_commit_id: string;
  last_summary: string;
  last_author: string;
  last_commit_timestamp: number;
  upstream_gone: boolean;
  /**
   * Merged only by tree comparison (a squash or rebase merge): `git branch -d`
   * refuses it, so it is deleted through the gated dead-branch clean.
   */
  merged_by_tree: boolean;
}

export interface BranchCleanupPlan {
  default_branch: string;
  current_branch: string;
  total_local_branches: number;
  protected_branches: number;
  unmerged_branches: number;
  /** Unmerged branches whose squash/rebase comparison did not run or failed; they may be merged. */
  unchecked_branches: number;
  unchecked_reason: string | null;
  candidates: BranchCleanupCandidate[];
}

export interface TagCleanupEntry {
  name: string;
  commit_id: string;
  summary: string;
  commits_ahead_of_base: number;
  commits_behind_base: number;
}

/**
 * What the repository retains on tags — the half `BranchCleanupPlan` cannot
 * see, since a commit held by a tag alone is on no branch.
 *
 * `retained`/`candidates` are capped samples; the `*_count` fields beside them
 * are whole. `uncompared_tags` is neither deletable nor retained work: it is
 * the number of tags the comparison could not be made for.
 */
export interface TagCleanupPlan {
  compared_to: string | null;
  total_tags: number;
  uncompared_tags: number;
  retained_count: number;
  deletable_count: number;
  retained: TagCleanupEntry[];
  candidates: TagCleanupEntry[];
  truncated: boolean;
}

export type ReviewSeverity = "error" | "warning" | "info";

export interface CommitMessageFinding {
  commit_id: string;
  short_id: string;
  subject: string;
  severity: ReviewSeverity;
  code: string;
  detail: string;
}

export interface CommitReviewReport {
  range: string;
  total_commits: number;
  reviewed_commits: number;
  truncated: boolean;
  conventional_commits: number;
  issue_linked_commits: number;
  findings: CommitMessageFinding[];
}

export interface IssueInfo {
  number: number;
  title: string;
  state: string;
  url: string;
  labels: string[];
  updated_at: string;
  author: string;
}

export interface ReleaseInfo {
  tag_name: string;
  name: string;
  is_draft: boolean;
  is_prerelease: boolean;
  is_latest: boolean;
  published_at: string;
  created_at: string;
  url: string;
}

export interface ReleasePublishResult {
  tag: string;
  remote: string;
  created_tag: boolean;
  /** Mirrors Rust `ReleasePublishResult::tag_policy: Option<PolicyVerdict>` (no serde rename). */
  tag_policy?: PolicyVerdict | null;
  output: string;
}

export function formatReleaseDate(isoString: string): string {
  if (!isoString) return "";
  try {
    const d = new Date(isoString);
    if (isNaN(d.getTime())) return isoString;
    return d.toLocaleDateString(undefined, {
      year: "numeric",
      month: "short",
      day: "numeric",
    });
  } catch {
    return isoString;
  }
}

const STABLE_RELEASE = /^v(\d+)\.(\d+)\.(\d+)$/;
const BETA_RELEASE = /^v(\d+)\.(\d+)\.(\d+)-beta\.([1-9]\d*)$/;

/**
 * Suggests one patch past the highest stable `vMAJOR.MINOR.PATCH` tag.
 * When a repository has published only `-beta.N` tags so far (no stable tag
 * yet), suggests the next beta `vMAJOR.MINOR.PATCH-beta.(N+1)` instead of
 * regressing to `v0.0.1`.
 */
export function releaseTagSuggestion(tags: string[]): string {
  let best: [number, number, number] | null = null;
  let bestBeta: [number, number, number, number] | null = null;
  for (const tag of tags) {
    const match = STABLE_RELEASE.exec(tag);
    if (match) {
      const candidate: [number, number, number] = [
        Number(match[1]),
        Number(match[2]),
        Number(match[3]),
      ];
      if (
        !best ||
        candidate[0] > best[0] ||
        (candidate[0] === best[0] && candidate[1] > best[1]) ||
        (candidate[0] === best[0] && candidate[1] === best[1] && candidate[2] > best[2])
      ) {
        best = candidate;
      }
      continue;
    }
    const betaMatch = BETA_RELEASE.exec(tag);
    if (betaMatch) {
      const candidate: [number, number, number, number] = [
        Number(betaMatch[1]),
        Number(betaMatch[2]),
        Number(betaMatch[3]),
        Number(betaMatch[4]),
      ];
      if (
        !bestBeta ||
        candidate[0] > bestBeta[0] ||
        (candidate[0] === bestBeta[0] && candidate[1] > bestBeta[1]) ||
        (candidate[0] === bestBeta[0] && candidate[1] === bestBeta[1] && candidate[2] > bestBeta[2]) ||
        (candidate[0] === bestBeta[0] &&
          candidate[1] === bestBeta[1] &&
          candidate[2] === bestBeta[2] &&
          candidate[3] > bestBeta[3])
      ) {
        bestBeta = candidate;
      }
    }
  }
  if (best) return `v${best[0]}.${best[1]}.${best[2] + 1}`;
  if (bestBeta) return `v${bestBeta[0]}.${bestBeta[1]}.${bestBeta[2]}-beta.${bestBeta[3] + 1}`;
  return "v0.0.1";
}

export function summarizeCommitReview(report: CommitReviewReport): string {
  if (report.truncated) {
    return `Reviewed ${report.reviewed_commits} of ${report.total_commits} outgoing commits (capped).`;
  }
  return `Reviewed all ${report.reviewed_commits} outgoing commits.`;
}

/**
 * Which delete a selection of cleanup candidates takes. An ancestry-merged
 * branch is removed with the ordinary `git branch -d`. A branch merged only by
 * tree comparison is refused by `-d`, so it goes through the gated dead-branch
 * clean, which re-proves the merge before it forces anything.
 */
export function splitBranchCleanup(
  candidates: BranchCleanupCandidate[],
  selected: readonly string[],
): { ancestry: BranchCleanupCandidate[]; byTree: BranchCleanupCandidate[] } {
  const chosen = new Set(selected);
  const picked = candidates.filter((candidate) => chosen.has(candidate.name));
  return {
    ancestry: picked.filter((candidate) => !candidate.merged_by_tree),
    byTree: picked.filter((candidate) => candidate.merged_by_tree),
  };
}

export interface OpRefEntry {
  refname: string;
  oid: string;
  current_oid: string | null;
}

export interface OpSnapshotSummary {
  seq: number;
  op_ref: string;
  snapshot_oid: string;
  created_at: number;
  command: string;
  head_ref: string | null;
  head_oid: string | null;
  stash_oid: string | null;
  refs: OpRefEntry[];
  version?: number;
  index_tree?: string | null;
  worktree_tree?: string | null;
  untracked_tree?: string | null;
  omissions?: Omissions;
}

export interface OpSnapshotList {
  entries: OpSnapshotSummary[];
  total: number;
  truncated: boolean;
}

export interface OpUndoExpectation {
  refname: string;
  expected_oid: string | null;
}

export interface OpUndoPlan {
  seq: number;
  expected_refs: OpUndoExpectation[];
  expected_created_refs?: OpUndoExpectation[];
  confirm_dirty: boolean;
}

export interface OpUndoOutcome {
  seq: number;
  op_ref: string;
  restored_refs: number;
  deleted_refs?: number;
  head_before: string | null;
  head_after: string | null;
  safety_snapshot_ref?: string | null;
  worktree_restored?: boolean;
  omissions?: Omissions;
}

export interface SnapshotRefChange {
  refname: string;
  from_oid: string | null;
  to_oid: string | null;
  status: "unchanged" | "moved" | "restore_deleted" | "will_delete" | string;
}

export interface WorktreeSnapshotPreview {
  target_ref: string;
  kind: "op_snapshot" | "turn_checkpoint" | string;
  version: number;
  seq: number | null;
  label: string;
  head_ref: string | null;
  head_oid: string | null;
  refs_to_restore: SnapshotRefChange[];
  refs_to_delete: SnapshotRefChange[];
  staged_files_changed: number;
  worktree_files_changed: number;
  untracked_preserved: number;
  untracked_quarantined: number;
  untracked_restored: number;
  has_dirty_worktree: boolean;
  omissions: Omissions;
  omitted_samples: string[];
}

export async function previewWorktreeSnapshot(
  repoPath: string,
  targetRef: string,
  worktreePath: string | null = null,
): Promise<WorktreeSnapshotPreview> {
  return invoke<WorktreeSnapshotPreview>("cmd_preview_worktree_snapshot", {
    repoPath,
    targetRef,
    worktreePath,
  });
}

export function formatOpUndoSummary(outcome: OpUndoOutcome): string {
  const parts: string[] = [
    `Restored ${outcome.restored_refs} ${outcome.restored_refs === 1 ? "reference" : "references"}`,
  ];
  const deleted = outcome.deleted_refs ?? 0;
  if (deleted > 0) {
    parts.push(`deleted ${deleted} post-snapshot ${deleted === 1 ? "ref" : "refs"}`);
  }
  if (outcome.worktree_restored) {
    parts.push("restored worktree and staged index");
  }
  const base = `${parts.join(", ")} from snapshot #${outcome.seq}.`;
  if (outcome.safety_snapshot_ref) {
    return `${base} Safety snapshot saved at ${outcome.safety_snapshot_ref}.`;
  }
  return base;
}

export interface NonStandardRefSample {
  refname: string;
  object_id: string;
  timestamp: number | null;
  age_secs: number | null;
}

export interface NonStandardRefNamespaceSummary {
  namespace: string;
  count: number;
  oldest_timestamp: number | null;
  newest_timestamp: number | null;
  oldest_age_secs: number | null;
  newest_age_secs: number | null;
  samples: NonStandardRefSample[];
  truncated: boolean;
}

export interface NonStandardRefInventory {
  total_refs: number;
  namespaces: NonStandardRefNamespaceSummary[];
}

export async function nonStandardRefInventory(repoPath: string): Promise<NonStandardRefInventory> {
  return invoke<NonStandardRefInventory>("cmd_non_standard_ref_inventory", { repoPath });
}
