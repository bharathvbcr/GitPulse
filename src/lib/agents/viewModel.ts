/**
 * Pure view-model helpers for the Global Agents plane: multi-word search,
 * smart repository grouping, running/done state predicates, and filter counts.
 */
import { countAgentRows, applyAgentTree, type AgentFilter, type AgentRow, type AttentionReason } from "./plane";
import { displayName, identityKey, type PathIdentityOptions } from "../repos/paths";
import { agentKindLabel } from "../work/agentWorktree";
import { matchesMaviFilter, type MaviAgentRow } from "../mavi/agentsRows";

export type AgentGroupMode = "auto" | "repo" | "flat";

export function isAgentGroupMode(value: unknown): value is AgentGroupMode {
  return value === "auto" || value === "repo" || value === "flat";
}

/**
 * Discriminated union of plane rows and Mavi thread rows for unified triage,
 * grouping, and keyboard navigation without leaking Mavi concepts into `plane.ts`.
 */
export type UnifiedAgentRow =
  | { readonly kind: "plane"; readonly id: string; readonly row: AgentRow }
  | { readonly kind: "mavi"; readonly id: string; readonly row: MaviAgentRow };

export function maviRowId(key: string): string {
  return `mavi:${key}`;
}

export const SSH_HOSTS_GROUP_KEY = "__ssh__";

export interface AgentRepoGroup {
  readonly key: string;
  readonly repoPath: string;
  readonly repoLabel: string;
  readonly ssh: boolean;
  readonly roots: AgentRow[];
  readonly maviRows: MaviAgentRow[];
  readonly total: number;
  readonly running: number;
  readonly attention: number;
  readonly done: number;
}

const BLOCKING_REASONS: ReadonlySet<AttentionReason> = new Set([
  "needs-you",
  "error",
  "pending",
  "blocked",
  "collision",
  "disconnected",
  "unstarted",
  "signalled",
]);

const DONE_OR_NOTICE_REASONS: ReadonlySet<AttentionReason> = new Set([
  "finished",
  "idle-waiting",
  "notice",
]);

function rowSearchText(row: AgentRow): string {
  const kindLabel = row.kind ? agentKindLabel(row.kind) : "";
  return [
    row.session,
    row.repoLabel,
    row.checkout,
    row.kind,
    kindLabel,
    row.launcher ?? "",
    row.attentionLabel,
    row.attentionDetail ?? "",
    row.worktreePath,
  ]
    .join("\n")
    .toLowerCase();
}

function tokenizeQuery(query: string): string[] {
  return query
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean);
}

function matchesTreeTokens(row: AgentRow, tokens: readonly string[], inheritedText: string): boolean {
  const combined = inheritedText ? `${inheritedText}\n${rowSearchText(row)}` : rowSearchText(row);
  if (tokens.every((token) => combined.includes(token))) return true;
  return row.children.some((child) => matchesTreeTokens(child, tokens, combined));
}

/**
 * Filters `roots` by a multi-word, case-insensitive query across row metadata
 * and descendants. Keeps a parent root whenever it or any descendant matches.
 */
export function searchAgentTree(roots: readonly AgentRow[], query: string): AgentRow[] {
  const tokens = tokenizeQuery(query);
  if (tokens.length === 0) return [...roots];
  return roots.filter((row) => matchesTreeTokens(row, tokens, ""));
}

/**
 * Filters `rows` (Mavi threads) by the same multi-word, case-insensitive query.
 */
export function searchMaviRows(rows: readonly MaviAgentRow[], query: string): MaviAgentRow[] {
  const tokens = tokenizeQuery(query);
  if (tokens.length === 0) return [...rows];
  return rows.filter((row) => {
    const haystack = [
      row.title,
      row.where,
      row.root ?? "",
      row.presence,
      row.attention,
      row.status,
      "Mavi thread",
    ]
      .join("\n")
      .toLowerCase();
    return tokens.every((token) => haystack.includes(token));
  });
}

function rowAttentionTier(row: AgentRow): 0 | 1 | 2 | null {
  if (row.attentionUrgency === "error" || row.attention.includes("error")) return 0;
  if (row.attentionUrgency === "blocking" || row.attention.some((reason) => BLOCKING_REASONS.has(reason))) return 1;
  if (row.attention.some((reason) => DONE_OR_NOTICE_REASONS.has(reason))) return 2;
  return null;
}

function maviAttentionTier(row: MaviAgentRow): 0 | 1 | 2 | null {
  if (row.status === "failed") return 0;
  if (row.status === "needs_you" || row.status === "review") return 1;
  if (row.status === "done") return 2;
  return null;
}

function unifiedAttentionTier(item: UnifiedAgentRow | AgentRow): 0 | 1 | 2 | null {
  if ("kind" in item && (item.kind === "plane" || item.kind === "mavi") && "row" in item) {
    return item.kind === "plane" ? rowAttentionTier(item.row) : maviAttentionTier(item.row);
  }
  return rowAttentionTier(item as AgentRow);
}

function unifiedTimestamp(item: UnifiedAgentRow): number {
  return item.kind === "plane" ? (item.row.attentionAt ?? 0) : (item.row.lastActivityAt ?? 0);
}

function unifiedRepoLabel(item: UnifiedAgentRow): string {
  return item.kind === "plane" ? item.row.repoLabel : item.row.where;
}

function unifiedTitle(item: UnifiedAgentRow): string {
  return item.kind === "plane" ? item.row.session : item.row.title;
}

/**
 * Walks `roots` and all descendants alongside `maviRows`, collecting every row
 * whose attention has a blocking/error reason or a done/notification reason
 * (`finished`, `idle-waiting`, `notice`, or Mavi `needs_you`, `failed`,
 * `review`, `done`), sorted urgency-first (error/failed -> blocking/review ->
 * finished/done), then most recent timestamp descending, then label, title,
 * and id.
 */
export function collectAttentionAndDoneRows(
  roots: readonly AgentRow[],
  maviRows: readonly MaviAgentRow[] = [],
): UnifiedAgentRow[] {
  const collected: UnifiedAgentRow[] = [];
  const walk = (row: AgentRow): void => {
    if (rowAttentionTier(row) !== null) {
      collected.push({ kind: "plane", id: row.id, row });
    }
    row.children.forEach(walk);
  };
  roots.forEach(walk);
  for (const row of maviRows) {
    if (maviAttentionTier(row) !== null) {
      collected.push({ kind: "mavi", id: maviRowId(row.key), row });
    }
  }
  collected.sort((a, b) => {
    const tierDiff = (unifiedAttentionTier(a) ?? 9) - (unifiedAttentionTier(b) ?? 9);
    if (tierDiff !== 0) return tierDiff;
    const atDiff = unifiedTimestamp(b) - unifiedTimestamp(a);
    if (atDiff !== 0) return atDiff;
    return (
      unifiedRepoLabel(a).localeCompare(unifiedRepoLabel(b)) ||
      unifiedTitle(a).localeCompare(unifiedTitle(b)) ||
      a.id.localeCompare(b.id)
    );
  });
  return collected;
}

/**
 * Dynamic heading for the ungrouped Attention & Done tray.
 */
export function attentionTrayHeading(rows: readonly (UnifiedAgentRow | AgentRow)[]): string {
  let hasBlocking = false;
  let hasDone = false;
  for (const row of rows) {
    const tier = unifiedAttentionTier(row);
    if (tier === 0 || tier === 1) hasBlocking = true;
    else if (tier === 2) hasDone = true;
  }
  if (hasBlocking && hasDone) return "Needs attention & finished";
  if (hasBlocking) return "Needs attention";
  return "Finished";
}

/**
 * True when the row represents a live agent that is not fully idle and has no
 * blocking, error, finished, or idle-waiting standing attention.
 */
export function isRowActivelyRunning(row: AgentRow): boolean {
  if (row.presence !== "live" || row.fullyIdle) return false;
  if (row.attentionUrgency === "blocking" || row.attentionUrgency === "error") return false;
  return !row.attention.some(
    (reason) => BLOCKING_REASONS.has(reason) || reason === "finished" || reason === "idle-waiting",
  );
}

/** True when the row's standing attention indicates it finished or is waiting idle. */
export function isRowDone(row: AgentRow): boolean {
  return row.attention.includes("finished") || row.attention.includes("idle-waiting");
}

/** True when a Mavi thread is actively working or running a background task. */
export function isMaviRowActivelyRunning(row: MaviAgentRow): boolean {
  return row.live && (row.status === "working" || row.status === "background");
}

/** True when a Mavi thread has an unseen finished turn. */
export function isMaviRowDone(row: MaviAgentRow): boolean {
  return row.status === "done";
}

function rowHasBlockingAttention(row: AgentRow): boolean {
  if (row.attentionUrgency === "blocking" || row.attentionUrgency === "error") return true;
  return row.attention.some((reason) => BLOCKING_REASONS.has(reason));
}

function summarizeGroupCounts(
  roots: readonly AgentRow[],
  maviRows: readonly MaviAgentRow[],
): { running: number; attention: number; done: number } {
  let running = 0;
  let attention = 0;
  let done = 0;
  const walk = (row: AgentRow): void => {
    if (row.origin !== "session") {
      if (isRowActivelyRunning(row)) running += 1;
      if (rowHasBlockingAttention(row)) attention += 1;
      else if (isRowDone(row)) done += 1;
    }
    row.children.forEach(walk);
  };
  roots.forEach(walk);
  for (const row of maviRows) {
    if (isMaviRowActivelyRunning(row)) running += 1;
    if (row.needsAction) attention += 1;
    else if (isMaviRowDone(row)) done += 1;
  }
  return { running, attention, done };
}

/**
 * Excludes root rows whose `id` is in `excludedIds` (for example, rows already
 * surfaced in an expanded Needs attention tray) so they are not duplicated in
 * the repository-grouped table below.
 */
export function excludeAgentRootsById(
  roots: readonly AgentRow[],
  excludedIds: ReadonlySet<string>,
): AgentRow[] {
  if (excludedIds.size === 0) return [...roots];
  return roots.filter((row) => !excludedIds.has(row.id));
}

/**
 * Groups visible root rows and local Mavi threads by normalized repository
 * identity, sorted deterministically alphabetically by `repoLabel` (and then
 * `key`). Remote SSH Mavi threads are placed under a dedicated `SSH hosts`
 * group sorted after local repositories.
 */
export function groupAgentTreeByRepo(
  roots: readonly AgentRow[],
  paths: PathIdentityOptions,
  maviRows: readonly MaviAgentRow[] = [],
): AgentRepoGroup[] {
  const buckets = new Map<
    string,
    { repoPath: string; repoLabel: string; ssh: boolean; roots: AgentRow[]; maviRows: MaviAgentRow[] }
  >();
  for (const row of roots) {
    const rawPath = row.repoPath || row.checkoutPath || "";
    const normalized = rawPath ? identityKey(rawPath, paths) || rawPath : "__unresolved__";
    const existing = buckets.get(normalized);
    if (existing) {
      existing.roots.push(row);
    } else {
      const repoLabel = row.repoLabel || (row.repoPath ? displayName(row.repoPath) : "Repository not resolved");
      buckets.set(normalized, {
        repoPath: row.repoPath || row.checkoutPath || "",
        repoLabel,
        ssh: false,
        roots: [row],
        maviRows: [],
      });
    }
  }
  for (const row of maviRows) {
    if (row.ssh || !row.root) {
      const existing = buckets.get(SSH_HOSTS_GROUP_KEY);
      if (existing) {
        existing.maviRows.push(row);
      } else {
        buckets.set(SSH_HOSTS_GROUP_KEY, {
          repoPath: "",
          repoLabel: "SSH hosts",
          ssh: true,
          roots: [],
          maviRows: [row],
        });
      }
      continue;
    }
    const normalized = identityKey(row.root, paths) || row.root;
    const existing = buckets.get(normalized);
    if (existing) {
      existing.maviRows.push(row);
    } else {
      buckets.set(normalized, {
        repoPath: row.root,
        repoLabel: displayName(row.root) || row.where,
        ssh: false,
        roots: [],
        maviRows: [row],
      });
    }
  }
  const groups: AgentRepoGroup[] = [];
  for (const [key, bucket] of buckets) {
    const counts = summarizeGroupCounts(bucket.roots, bucket.maviRows);
    groups.push({
      key,
      repoPath: bucket.repoPath,
      repoLabel: bucket.repoLabel,
      ssh: bucket.ssh,
      roots: bucket.roots,
      maviRows: bucket.maviRows,
      total: countAgentRows(bucket.roots) + bucket.maviRows.length,
      running: counts.running,
      attention: counts.attention,
      done: counts.done,
    });
  }
  groups.sort((a, b) => {
    if (a.ssh !== b.ssh) return a.ssh ? 1 : -1;
    return a.repoLabel.localeCompare(b.repoLabel) || a.key.localeCompare(b.key);
  });
  return groups;
}

const ALL_FILTERS: readonly AgentFilter[] = [
  "all",
  "attention",
  "notifications",
  "gaps",
  "live",
  "parallel",
];

/**
 * Computes visible row counts per filter tab from the currently scoped plane
 * roots and scoped Mavi rows.
 */
export function countAgentFilters(
  scoped: readonly AgentRow[],
  scopedMavi: readonly MaviAgentRow[] = [],
): Record<AgentFilter, number> {
  const counts = {} as Record<AgentFilter, number>;
  for (const filter of ALL_FILTERS) {
    const planeCount = countAgentRows(applyAgentTree(scoped, filter));
    const maviCount = scopedMavi.reduce((acc, row) => acc + (matchesMaviFilter(row, filter) ? 1 : 0), 0);
    counts[filter] = planeCount + maviCount;
  }
  return counts;
}
