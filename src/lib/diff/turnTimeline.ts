/**
 * Pure swimlane grouping, filtering, and fork-form helpers for the History
 * Turns checkpoint timeline (`TurnTimelineView.svelte`).
 */
import { filterTurnCheckpoints, type TurnCheckpointSummary } from "./turnCheckpoints";

export const UNASSIGNED_BRANCH_KEY = "(detached)";
export const UNASSIGNED_SESSION_KEY = "(no session)";

export interface TurnTimelineNode {
  entry: TurnCheckpointSummary;
  /** Index within this swimlane in chronological (oldest -> newest) order. */
  laneIndex: number;
  /** Previous checkpoint id in the same swimlane, used for "Previous turn" diffs. */
  previousInLaneId: string | null;
  /** True when this checkpoint's parent commit matches the previous node's commit. */
  continuesParent: boolean;
}

export interface TurnTimelineLane {
  key: string;
  branch: string | null;
  branchLabel: string;
  sessionId: string | null;
  sessionLabel: string;
  /** Nodes ordered chronologically oldest -> newest for left-to-right scanning. */
  nodes: TurnTimelineNode[];
  /** Latest checkpoint timestamp in this lane, used to sort most recent lanes first. */
  latestCreatedAt: number;
}

export interface TurnTimelineFilters {
  branch?: string | null;
  sessionId?: string | null;
  query?: string;
}

export interface TurnTimelineOptions {
  branches: string[];
  sessions: string[];
}

/**
 * Extracts sorted distinct branch and session filter options from raw entries.
 */
export function extractTimelineFilterOptions(
  entries: readonly TurnCheckpointSummary[],
): TurnTimelineOptions {
  const branches = new Set<string>();
  const sessions = new Set<string>();
  for (const entry of entries) {
    branches.add(entry.branch?.trim() || UNASSIGNED_BRANCH_KEY);
    sessions.add(entry.session_id?.trim() || UNASSIGNED_SESSION_KEY);
  }
  return {
    branches: [...branches].sort((a, b) => a.localeCompare(b)),
    sessions: [...sessions].sort((a, b) => a.localeCompare(b)),
  };
}

/**
 * Groups filtered checkpoints into branch + session swimlanes, with each lane's
 * nodes ordered chronologically (oldest -> newest) and lanes ordered by most
 * recent activity first.
 */
export function buildTurnTimelineLanes(
  entries: readonly TurnCheckpointSummary[],
  filters: TurnTimelineFilters = {},
): TurnTimelineLane[] {
  const textFiltered = filterTurnCheckpoints(entries, filters.query ?? "");
  const branchFilter = filters.branch?.trim() || null;
  const sessionFilter = filters.sessionId?.trim() || null;

  const grouped = new Map<
    string,
    {
      branch: string | null;
      branchLabel: string;
      sessionId: string | null;
      sessionLabel: string;
      items: TurnCheckpointSummary[];
    }
  >();

  for (const entry of textFiltered) {
    const branchLabel = entry.branch?.trim() || UNASSIGNED_BRANCH_KEY;
    const sessionLabel = entry.session_id?.trim() || UNASSIGNED_SESSION_KEY;
    if (branchFilter && branchLabel !== branchFilter) continue;
    if (sessionFilter && sessionLabel !== sessionFilter) continue;

    const key = `${branchLabel}\0${sessionLabel}`;
    let bucket = grouped.get(key);
    if (!bucket) {
      bucket = {
        branch: entry.branch?.trim() || null,
        branchLabel,
        sessionId: entry.session_id?.trim() || null,
        sessionLabel,
        items: [],
      };
      grouped.set(key, bucket);
    }
    bucket.items.push(entry);
  }

  const lanes: TurnTimelineLane[] = [];
  for (const [key, bucket] of grouped) {
    // Chronological oldest -> newest; break ties deterministically by id.
    bucket.items.sort((a, b) => a.created_at - b.created_at || a.id.localeCompare(b.id));
    const nodes: TurnTimelineNode[] = bucket.items.map((entry, idx) => {
      const prev = idx > 0 ? bucket.items[idx - 1] : null;
      return {
        entry,
        laneIndex: idx,
        previousInLaneId: prev ? prev.id : null,
        continuesParent: prev !== null && entry.parent === prev.commit,
      };
    });
    const latestCreatedAt = nodes.length > 0 ? nodes[nodes.length - 1].entry.created_at : 0;
    lanes.push({
      key,
      branch: bucket.branch,
      branchLabel: bucket.branchLabel,
      sessionId: bucket.sessionId,
      sessionLabel: bucket.sessionLabel,
      nodes,
      latestCreatedAt,
    });
  }

  lanes.sort(
    (a, b) =>
      b.latestCreatedAt - a.latestCreatedAt ||
      a.branchLabel.localeCompare(b.branchLabel) ||
      a.sessionLabel.localeCompare(b.sessionLabel),
  );
  return lanes;
}

/**
 * Finds the previous checkpoint id for `turnId`, preferring the preceding node
 * in the same swimlane and falling back to the chronologically earlier entry in
 * the full list.
 */
export function previousTurnIdFor(
  lanes: readonly TurnTimelineLane[],
  allEntries: readonly TurnCheckpointSummary[],
  turnId: string,
): string | null {
  for (const lane of lanes) {
    const node = lane.nodes.find((item) => item.entry.id === turnId);
    if (node) {
      if (node.previousInLaneId) return node.previousInLaneId;
      break;
    }
  }
  const sorted = [...allEntries].sort(
    (a, b) => a.created_at - b.created_at || a.id.localeCompare(b.id),
  );
  const idx = sorted.findIndex((item) => item.id === turnId);
  return idx > 0 ? sorted[idx - 1].id : null;
}

/**
 * Client-side validation for a fork branch name matching Git's ref-format rules
 * and the backend's `validate_short_ref_name` guardrails.
 */
export function validateForkBranchName(raw: string): string | null {
  const name = raw.trim();
  if (!name) return "Enter a branch name.";
  if (name.length > 200) return "Branch name is too long.";
  if (name.startsWith("-")) return "Branch name cannot start with '-'.";
  if (name === "@" || name === "HEAD") return "Branch name cannot be HEAD or '@'.";
  if (name.startsWith("/") || name.endsWith("/") || name.includes("//")) {
    return "Branch name cannot start or end with '/' or contain '//'.";
  }
  if (name.startsWith(".") || name.endsWith(".") || name.endsWith(".lock")) {
    return "Branch name cannot start or end with '.' or end with '.lock'.";
  }
  if (name.includes("..") || name.includes("@{") || name.includes("\\")) {
    return "Branch name contains disallowed Git ref sequence ('..', '@{', or '\\').";
  }
  if (/[\s~^:?*[\x00-\x1f\x7f]/.test(name)) {
    return "Branch name cannot contain spaces or Git ref metacharacters (~ ^ : ? * [).";
  }
  if (name.split("/").some((segment) => segment.startsWith(".") || segment.endsWith(".lock"))) {
    return "Branch path segments cannot start with '.' or end with '.lock'.";
  }
  return null;
}

function sanitizeSlug(input: string): string {
  return input
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 32);
}

/**
 * Builds a valid suggested branch name for forking a turn checkpoint.
 */
export function suggestForkBranchName(entry: TurnCheckpointSummary): string {
  const shortCommit = entry.commit.slice(0, 7) || "turn";
  const branchBase = entry.branch ? sanitizeSlug(entry.branch.split("/").pop() ?? "") : "";
  const suffix = branchBase ? `${branchBase}-${shortCommit}` : shortCommit;
  return `turn/${suffix}`;
}

/**
 * Builds a suggested sibling worktree directory path for a forked turn branch.
 */
export function suggestForkWorktreePath(repoPath: string, branchName: string): string {
  const normalized = repoPath.replace(/[\\/]+$/, "");
  const sep = normalized.includes("\\") && !normalized.includes("/") ? "\\" : "/";
  const lastSep = normalized.lastIndexOf(sep);
  const parent = lastSep > 0 ? normalized.slice(0, lastSep) : normalized;
  const repoName = lastSep >= 0 ? normalized.slice(lastSep + 1) : "repo";
  const slug = sanitizeSlug(branchName.replace(/\//g, "-")) || "turn-fork";
  return `${parent}${sep}${repoName}-${slug}`;
}

/**
 * Detects whether a restore error indicates a dirty working tree requiring
 * explicit force confirmation.
 */
export function isDirtyWorkingTreeError(message: string): boolean {
  const lower = message.toLowerCase();
  return lower.includes("uncommitted changes") || lower.includes("became dirty") || lower.includes("force=true");
}
