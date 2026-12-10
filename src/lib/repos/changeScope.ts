/**
 * Which views a `repo-changed` event may cost a refresh.
 *
 * Every event used to reach every view: a `git fetch` (remote refs and
 * objects, nothing in the checkout) still re-measured line counts and
 * coverage, rebuilt the code index and re-read the document vault. The
 * watcher now says what moved ({@link RepoChange}); each view below declares
 * what it is derived from, and an event that touches none of it is not its
 * refresh.
 *
 * Two rules keep this from hiding a real change:
 *
 * - **`index` counts as content.** Every git command that rewrites tracked
 *   files — checkout, reset, merge, stash, rebase — writes the index, and the
 *   worktree watch is non-recursive on Linux and Windows, so a deep file
 *   rewritten by git often surfaces as nothing else there. A commit writes it too; that costs a refresh,
 *   not a missed one.
 * - **No change, or `unknown`, is everything.** A payload this build cannot
 *   read, or a backend error the watcher could not classify, refreshes every
 *   view, as every event did before.
 *
 * Repository state (status, branches, graph) depends on all of it and is not
 * routed here: `repoStore` refreshes on every event, under the scope rules in
 * `watcherRefresh.ts`. Scope deferral for the other views stays where it is —
 * the metric cells, the code-index queue and the docs queue each already wait
 * for their repository to be visible and active.
 */

import type { ReadDomain } from "../ipc/sharedReads";
import type { ChangeKind, RepoChange } from "./events";

export type ChangeDependency = (change: RepoChange) => boolean;
export type HydrationFacet = "status" | "branches" | "metadata" | "all";

export interface ChangeKindRule {
  readonly facet: HydrationFacet;
  readonly invalidatedDomains: readonly ReadDomain[];
  readonly codeIndex: boolean;
  readonly docs: boolean;
  readonly storage: boolean;
}

export interface RepoChangePlan {
  readonly hydrationFacet: HydrationFacet;
  readonly invalidatedDomains: readonly ReadDomain[];
  readonly codeIndex: boolean;
  readonly docs: boolean;
  readonly metrics: boolean;
}

const ALL_READ_DOMAINS: readonly ReadDomain[] = ["status", "branches", "metadata", "graph"];

const FULL_CHANGE_PLAN: RepoChangePlan = {
  hydrationFacet: "all",
  invalidatedDomains: ALL_READ_DOMAINS,
  codeIndex: true,
  docs: true,
  metrics: true,
};

/**
 * Exhaustive mapping from each Rust watcher `ChangeKind` to its hydration facet,
 * invalidated shared-read domains, and file-derived view flags. Adding a variant
 * to `ChangeKind` without adding a rule here fails TypeScript compilation.
 */
export const CHANGE_KIND_RULES: Readonly<Record<ChangeKind, ChangeKindRule>> = {
  refs: {
    facet: "branches",
    invalidatedDomains: ["branches", "graph"],
    codeIndex: false,
    docs: false,
    storage: false,
  },
  index: {
    facet: "status",
    invalidatedDomains: ["status"],
    codeIndex: true,
    docs: true,
    storage: true,
  },
  config: {
    facet: "metadata",
    invalidatedDomains: ["metadata"],
    codeIndex: false,
    docs: false,
    storage: false,
  },
  ignore: {
    facet: "status",
    invalidatedDomains: ["status"],
    codeIndex: true,
    docs: true,
    storage: true,
  },
  objects: {
    facet: "branches",
    invalidatedDomains: ["branches", "graph"],
    codeIndex: false,
    docs: false,
    storage: true,
  },
  git_state: {
    facet: "branches",
    invalidatedDomains: ["branches", "metadata", "graph"],
    codeIndex: false,
    docs: false,
    storage: true,
  },
  worktree: {
    facet: "status",
    invalidatedDomains: ["status"],
    codeIndex: true,
    docs: false,
    storage: true,
  },
  documents: {
    facet: "status",
    invalidatedDomains: ["status"],
    codeIndex: false,
    docs: true,
    storage: false,
  },
  unknown: {
    facet: "all",
    invalidatedDomains: ALL_READ_DOMAINS,
    codeIndex: true,
    docs: true,
    storage: true,
  },
};

/** Every kind this build understands; checked against `ChangeKind` in Rust. */
export const CHANGE_KINDS: readonly ChangeKind[] = Object.keys(CHANGE_KIND_RULES) as ChangeKind[];

const KINDS: ReadonlySet<string> = new Set(CHANGE_KINDS);

function isChangeKind(value: unknown): value is ChangeKind {
  return typeof value === "string" && KINDS.has(value);
}

function isString(value: unknown): value is string {
  return typeof value === "string";
}

export function mergeFacets(
  existing: HydrationFacet | undefined,
  incoming: HydrationFacet,
): HydrationFacet {
  if (!existing || existing === incoming) return incoming;
  if (existing === "all" || incoming === "all") return "all";
  return "all";
}

/**
 * Maps a watcher `RepoChange` (or `null`/unrecognized payload) to the unified
 * hydration, shared-read invalidation, and view-routing plan.
 */
export function planRepoChange(change?: RepoChange | null): RepoChangePlan {
  if (!change || !Array.isArray(change.kinds) || change.kinds.length === 0) {
    return FULL_CHANGE_PLAN;
  }

  let hydrationFacet: HydrationFacet | undefined;
  const domains = new Set<ReadDomain>();
  let codeIndex = false;
  let docs = false;
  let metrics = false;

  for (const kind of change.kinds) {
    const rule = CHANGE_KIND_RULES[kind];
    if (!rule) return FULL_CHANGE_PLAN;
    hydrationFacet = mergeFacets(hydrationFacet, rule.facet);
    for (const domain of rule.invalidatedDomains) domains.add(domain);
    if (rule.codeIndex) codeIndex = true;
    if (rule.docs) docs = true;
    if (rule.codeIndex || rule.storage) metrics = true;
  }

  return {
    hydrationFacet: hydrationFacet ?? "all",
    invalidatedDomains: ALL_READ_DOMAINS.filter((domain) => domains.has(domain)),
    codeIndex,
    docs,
    metrics,
  };
}

/** Derived from the checkout's files: line counts, coverage, the code index. */
export const dependsOnWorktreeContent: ChangeDependency = (change) =>
  change.kinds.some((kind) => CHANGE_KIND_RULES[kind]?.codeIndex ?? true);

/**
 * The document vault: tracked Markdown. The watcher marks an entry that is,
 * or may contain, a document (`documents`); the index decides what is tracked.
 */
export const dependsOnDocuments: ChangeDependency = (change) =>
  change.kinds.some((kind) => CHANGE_KIND_RULES[kind]?.docs ?? true);

/** Disk usage covers the checkout and the git directory alike. */
export const dependsOnStorage: ChangeDependency = (change) =>
  change.kinds.some((kind) => CHANGE_KIND_RULES[kind]?.storage ?? true);

/**
 * The payload's change, or null when it carries none this build can trust.
 * Null is not "nothing changed": the router refreshes every view for it.
 */
export function readRepoChange(value: unknown): RepoChange | null {
  if (typeof value !== "object" || value === null) return null;
  const { kinds, paths, paths_truncated } = value as Record<string, unknown>;
  if (!Array.isArray(kinds) || kinds.length === 0) return null;
  if (!kinds.every(isChangeKind)) return null;
  if (!Array.isArray(paths) || !paths.every(isString)) return null;
  if (typeof paths_truncated !== "boolean") return null;
  return { kinds, paths, paths_truncated };
}

export interface RepoChangeTargets {
  /** Repository state: every event. No path means the current repository. */
  repoState(path: string | undefined, change: RepoChange | null, plan: RepoChangePlan): void;
  /** Each metric applies its own dependency to `change` (null: all). */
  metrics(path: string, change: RepoChange | null): void;
  codeIndex(path: string): void;
  docs(path: string): void;
}

/**
 * Routes one event. `blocked` is a repository awaiting trust: its state
 * refresh runs (it reports the block), nothing derived from its files does.
 */
export function routeRepoChange(
  path: string | undefined,
  change: RepoChange | null,
  blocked: boolean,
  targets: RepoChangeTargets,
): void {
  const plan = planRepoChange(change);
  targets.repoState(path, change, plan);
  if (!path || blocked) return;
  if (plan.metrics) targets.metrics(path, change);
  if (plan.codeIndex) targets.codeIndex(path);
  if (plan.docs) targets.docs(path);
}
