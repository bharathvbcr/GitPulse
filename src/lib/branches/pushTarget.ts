import type { BranchInfo } from "./types";

/**
 * Extracts the remote name from a branch's `upstream` tracking ref
 * (e.g. `"fork/feat/a"` -> `"fork"`).
 *
 * Matches the longest known remote name from `branches` first so remotes whose
 * own name contains `/` (such as `team/fork`) resolve accurately; falls back to
 * the segment before the first `/` when remote-tracking rows are not loaded.
 */
export function resolveRemoteFromUpstream(
  upstream: string | null | undefined,
  branches?: readonly BranchInfo[] | null,
): string | undefined {
  const trimmed = upstream?.trim();
  if (!trimmed) return undefined;

  if (branches?.length) {
    const knownRemotes = new Set<string>();
    for (const b of branches) {
      if (b.is_remote && b.remote_name) knownRemotes.add(b.remote_name);
    }
    const matching = [...knownRemotes]
      .filter((r) => trimmed.startsWith(`${r}/`))
      .sort((a, b) => b.length - a.length);
    if (matching.length > 0) return matching[0];
  }

  const slash = trimmed.indexOf("/");
  return slash > 0 ? trimmed.slice(0, slash) : undefined;
}

/**
 * Resolves the configured remote name for a local branch by looking up its
 * `upstream` ref in the loaded branch list. Returns `undefined` when the branch
 * is unpublished or not present in `branches`.
 */
export function resolveBranchRemote(
  branchName: string | null | undefined,
  branches: readonly BranchInfo[] | null | undefined,
): string | undefined {
  if (!branchName || !branches?.length) return undefined;
  const local = branches.find((b) => !b.is_remote && b.name === branchName);
  return resolveRemoteFromUpstream(local?.upstream, branches);
}

/**
 * Formats a push destination label for confirmation and recovery dialogs
 * without fabricating `"origin"` when no remote is known.
 */
export function formatPushTarget(
  remote: string | undefined,
  branch: string | null | undefined,
): string {
  if (remote && branch) return `${remote}/${branch}`;
  if (branch) return branch;
  return remote ?? "upstream";
}
