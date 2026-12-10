import type { BranchInfo } from "./types";

const HEX_OID = /^[0-9a-fA-F]{1,64}$/;

/**
 * Whether `value` is a valid commit OID for backend compare commands
 * (`validate_oid` in `src-tauri/src/engine/git_reader.rs` accepts 1..=64 ASCII
 * hex digits and refuses branch names or revspecs).
 */
export function isCommitOid(value: string | null | undefined): value is string {
  if (!value) return false;
  return HEX_OID.test(value.trim());
}

export interface ResolveBranchCompareInput {
  target: BranchInfo;
  branches: readonly BranchInfo[];
  currentBranch: string | null;
  defaultBranch: string | null;
  repoPath: string | null;
  getHeadId: (repoPath: string) => Promise<string>;
}

export type ResolveBranchCompareResult =
  | { ok: true; from: string; to: string }
  | { ok: false; reason: string };

/**
 * Resolves the two commit OIDs needed for `repoStore.selectCompareDiff(from, to)`
 * when comparing `target` against the current checkout from `BranchList`.
 *
 * The backend compare commands require validated commit OIDs, so this reads
 * tip OIDs from branch metadata first and falls back to `cmd_get_head_id` when
 * HEAD is detached or current-branch metadata lacks a commit OID.
 */
export async function resolveBranchCompareTargets(
  input: ResolveBranchCompareInput,
): Promise<ResolveBranchCompareResult> {
  const { target, branches, currentBranch, defaultBranch, repoPath, getHeadId } = input;

  const liveTarget =
    branches.find((b) => b.name === target.name && b.is_remote === target.is_remote) ?? target;
  if (!isCommitOid(liveTarget.tip_commit_id)) {
    return {
      ok: false,
      reason: `Couldn't compare with ${target.name}: its tip commit couldn't be resolved.`,
    };
  }
  const to = liveTarget.tip_commit_id.trim();

  let from: string | null = null;
  const currentMeta =
    branches.find((b) => b.is_current && !b.is_remote) ??
    (currentBranch ? branches.find((b) => !b.is_remote && b.name === currentBranch) : undefined);
  if (isCommitOid(currentMeta?.tip_commit_id)) {
    from = currentMeta.tip_commit_id.trim();
  }

  if (!from && repoPath) {
    try {
      const headId = await getHeadId(repoPath);
      if (isCommitOid(headId)) {
        from = headId.trim();
      }
    } catch {
      // Fall through to default branch metadata or a clear failure notice.
    }
  }

  if (!from && defaultBranch) {
    const defaultMeta =
      branches.find((b) => !b.is_remote && b.name === defaultBranch) ??
      branches.find((b) => !b.is_remote && b.is_default);
    if (isCommitOid(defaultMeta?.tip_commit_id)) {
      from = defaultMeta.tip_commit_id.trim();
    }
  }

  if (!from) {
    return {
      ok: false,
      reason: "Couldn't compare branches: the current branch commit couldn't be resolved.",
    };
  }

  return { ok: true, from, to };
}
