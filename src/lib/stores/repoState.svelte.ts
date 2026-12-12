/**
 * Fine-grained Svelte 5 reactive state owner for `repoStore`.
 *
 * `repoStore` originally exposed a whole-object `writable<RepoState>` that
 * emitted a fresh object on every publish (status polls every ~6s, selection
 * changes, loading flags, errors). Any `$derived` reading `$repoStore.branches`,
 * `$repoStore.tags`, `$repoStore.statuses`, `$repoStore.openTabs`, or
 * `$repoStore.groupColors` therefore re-evaluated on unrelated publishes unless
 * wrapped in a per-field `readable` store (`field(...)`).
 *
 * `RepoReactiveState` stores each `RepoState` property in its own `$state.raw`
 * field. Using `$state.raw` avoids deep proxy wrapping on large arrays and
 * preserves the reference-equality guarantees from `src/lib/repos/projection.ts`.
 * On every publish (and `featureStore` clamp), `apply(next)` diffs each field
 * against the previous snapshot with `Object.is` and writes only changed fields.
 *
 * ## Migration path & retirement of legacy `field(...)` stores
 * 1. New and migrated Svelte 5 components import `repoState` from
 *    `src/lib/stores/repoStore` and read `repoState.<field>` directly inside
 *    `$derived`, `$effect`, handlers, and markup. No new `field(...)` wrappers
 *    are needed.
 * 2. Existing components reading `$repoStore` or `repoStore.<field>` (and tests
 *    calling `get(repoStore)`) continue to work via the compatibility `subscribe`
 *    shim on `repoStore` while the remaining components migrate incrementally.
 * 3. Legacy `field(...)` stores (`repoStore.statuses`, `repoStore.branches`,
 *    `repoStore.openTabs`, `repoStore.currentBranch`, `repoStore.watch`,
 *    `repoStore.operation`, `repoStore.statusUnavailableSince`,
 *    `repoStore.isLoading`, `repoStore.conflictedCount`, `repoStore.stagedCount`)
 *    can be retired once all components (including `StatusBar.svelte` and its
 *    fanout test) read from `repoState`. Once all `$repoStore` / `get(repoStore)`
 *    callers are migrated, the backing `writable<RepoState>` shim can also be
 *    removed.
 */
import type { BranchInfo, TagInfo } from "../branches/types";
import type { OperationState } from "../repos/operation";
import type { ViewTab } from "../repos/persist";
import { emptyProjected } from "../repos/projection";
import type {
  FileStatus,
  OpenRepoTab,
  RepoState,
  SelectionKind,
} from "../repos/storeTypes";
import type { StashEntry } from "../repos/stash";
import type { GroupColor } from "../repos/tabColors";
import type { WatchState } from "../repos/watchState";
import type { HistoryList } from "../views/historyList";

/**
 * Recursively marks arrays, records, and nested objects as `readonly` so
 * consumers of `repoState` / `repoStore.state` cannot mutate shared projection
 * collections in place (which would bypass `$state.raw` reassignment tracking).
 */
export type DeepReadonly<T> = T extends (...args: never[]) => unknown
  ? T
  : T extends ReadonlyArray<infer U>
    ? readonly DeepReadonly<U>[]
    : T extends object
      ? { readonly [K in keyof T]: DeepReadonly<T[K]> }
      : T;

/** Deeply readonly reactive view of `RepoState` exposed to consumers. */
export type ReadonlyRepoState = DeepReadonly<RepoState>;

/** Exhaustive list of `RepoState` keys managed by `RepoReactiveState`. */
export const REPO_STATE_KEYS = [
  "openTabs",
  "activeTabId",
  "recentRepos",
  "lastClosed",
  "collapsedGroups",
  "groupColors",
  "currentPath",
  "branches",
  "tags",
  "currentBranch",
  "defaultBranch",
  "statuses",
  "conflictedCount",
  "stagedCount",
  "selectedCommitId",
  "selectedCompareBase",
  "selectedFilePath",
  "selectedIsStaged",
  "selectedIgnoreWhitespace",
  "selectedDiff",
  "selectedDiffTruncated",
  "selectedDiffTruncationReason",
  "selectedDiffPending",
  "selectedDiffError",
  "selectionKind",
  "activeTab",
  "viewSections",
  "historyList",
  "terminalOpen",
  "isLoading",
  "error",
  "trustRequired",
  "isAmending",
  "isBare",
  "generation",
  "statsPending",
  "statsFailed",
  "statusUnavailableSince",
  "operation",
  "stashEntries",
  "stashFailed",
  "stashTruncated",
  "tagsTruncated",
  "tagsFailed",
  "watch",
  "fetchedAt",
] as const satisfies readonly (keyof RepoState)[];

export class RepoReactiveState implements RepoState {
  openTabs: OpenRepoTab[];
  activeTabId: string | null;
  recentRepos: string[];
  lastClosed: string[];
  collapsedGroups: string[];
  groupColors: GroupColor[];
  currentPath: string | null;
  branches: BranchInfo[];
  tags: TagInfo[];
  currentBranch: string | null;
  defaultBranch: string | null;
  statuses: FileStatus[];
  conflictedCount: number;
  stagedCount: number;
  selectedCommitId: string | null;
  selectedCompareBase: string | null;
  selectedFilePath: string | null;
  selectedIsStaged: boolean;
  selectedIgnoreWhitespace: boolean;
  selectedDiff: string | null;
  selectedDiffTruncated: boolean;
  selectedDiffTruncationReason: string | null;
  selectedDiffPending: boolean;
  selectedDiffError: string | null;
  selectionKind: SelectionKind;
  activeTab: ViewTab;
  viewSections: Record<string, string>;
  historyList: HistoryList;
  terminalOpen: boolean;
  isLoading: boolean;
  error: string | null;
  trustRequired: boolean;
  isAmending: boolean;
  isBare: boolean;
  generation: number;
  statsPending: boolean;
  statsFailed: boolean;
  statusUnavailableSince: number | null;
  operation: OperationState;
  stashEntries: StashEntry[];
  stashFailed: boolean;
  stashTruncated: boolean;
  tagsTruncated: boolean;
  tagsFailed: boolean;
  watch: WatchState;
  fetchedAt: number | null;

  /**
   * Plain non-reactive snapshot of the last applied state. Comparing against
   * `#prev` instead of reading `this.*` inside `apply()` avoids registering
   * reactive dependencies if a publish is ever triggered inside an `$effect`.
   */
  #prev: RepoState;

  constructor(initial: RepoState = emptyProjected()) {
    this.#prev = initial;
    this.openTabs = $state.raw(initial.openTabs);
    this.activeTabId = $state.raw(initial.activeTabId);
    this.recentRepos = $state.raw(initial.recentRepos);
    this.lastClosed = $state.raw(initial.lastClosed);
    this.collapsedGroups = $state.raw(initial.collapsedGroups);
    this.groupColors = $state.raw(initial.groupColors);
    this.currentPath = $state.raw(initial.currentPath);
    this.branches = $state.raw(initial.branches);
    this.tags = $state.raw(initial.tags);
    this.currentBranch = $state.raw(initial.currentBranch);
    this.defaultBranch = $state.raw(initial.defaultBranch);
    this.statuses = $state.raw(initial.statuses);
    this.conflictedCount = $state.raw(initial.conflictedCount);
    this.stagedCount = $state.raw(initial.stagedCount);
    this.selectedCommitId = $state.raw(initial.selectedCommitId);
    this.selectedCompareBase = $state.raw(initial.selectedCompareBase);
    this.selectedFilePath = $state.raw(initial.selectedFilePath);
    this.selectedIsStaged = $state.raw(initial.selectedIsStaged);
    this.selectedIgnoreWhitespace = $state.raw(initial.selectedIgnoreWhitespace);
    this.selectedDiff = $state.raw(initial.selectedDiff);
    this.selectedDiffTruncated = $state.raw(initial.selectedDiffTruncated);
    this.selectedDiffTruncationReason = $state.raw(initial.selectedDiffTruncationReason);
    this.selectedDiffPending = $state.raw(initial.selectedDiffPending);
    this.selectedDiffError = $state.raw(initial.selectedDiffError);
    this.selectionKind = $state.raw(initial.selectionKind);
    this.activeTab = $state.raw(initial.activeTab);
    this.viewSections = $state.raw(initial.viewSections);
    this.historyList = $state.raw(initial.historyList);
    this.terminalOpen = $state.raw(initial.terminalOpen);
    this.isLoading = $state.raw(initial.isLoading);
    this.error = $state.raw(initial.error);
    this.trustRequired = $state.raw(initial.trustRequired);
    this.isAmending = $state.raw(initial.isAmending);
    this.isBare = $state.raw(initial.isBare);
    this.generation = $state.raw(initial.generation);
    this.statsPending = $state.raw(initial.statsPending);
    this.statsFailed = $state.raw(initial.statsFailed);
    this.statusUnavailableSince = $state.raw(initial.statusUnavailableSince);
    this.operation = $state.raw(initial.operation);
    this.stashEntries = $state.raw(initial.stashEntries);
    this.stashFailed = $state.raw(initial.stashFailed);
    this.stashTruncated = $state.raw(initial.stashTruncated);
    this.tagsTruncated = $state.raw(initial.tagsTruncated);
    this.tagsFailed = $state.raw(initial.tagsFailed);
    this.watch = $state.raw(initial.watch);
    this.fetchedAt = $state.raw(initial.fetchedAt);
  }

  /**
   * Diffs each `RepoState` property with `Object.is` against the previous
   * snapshot and writes only fields whose reference or primitive value changed.
   */
  apply(next: RepoState): void {
    const prev = this.#prev;
    if (prev === next) return;
    this.#prev = next;

    if (!Object.is(prev.openTabs, next.openTabs)) this.openTabs = next.openTabs;
    if (!Object.is(prev.activeTabId, next.activeTabId)) this.activeTabId = next.activeTabId;
    if (!Object.is(prev.recentRepos, next.recentRepos)) this.recentRepos = next.recentRepos;
    if (!Object.is(prev.lastClosed, next.lastClosed)) this.lastClosed = next.lastClosed;
    if (!Object.is(prev.collapsedGroups, next.collapsedGroups)) this.collapsedGroups = next.collapsedGroups;
    if (!Object.is(prev.groupColors, next.groupColors)) this.groupColors = next.groupColors;
    if (!Object.is(prev.currentPath, next.currentPath)) this.currentPath = next.currentPath;
    if (!Object.is(prev.branches, next.branches)) this.branches = next.branches;
    if (!Object.is(prev.tags, next.tags)) this.tags = next.tags;
    if (!Object.is(prev.currentBranch, next.currentBranch)) this.currentBranch = next.currentBranch;
    if (!Object.is(prev.defaultBranch, next.defaultBranch)) this.defaultBranch = next.defaultBranch;
    if (!Object.is(prev.statuses, next.statuses)) this.statuses = next.statuses;
    if (!Object.is(prev.conflictedCount, next.conflictedCount)) this.conflictedCount = next.conflictedCount;
    if (!Object.is(prev.stagedCount, next.stagedCount)) this.stagedCount = next.stagedCount;
    if (!Object.is(prev.selectedCommitId, next.selectedCommitId)) this.selectedCommitId = next.selectedCommitId;
    if (!Object.is(prev.selectedCompareBase, next.selectedCompareBase)) this.selectedCompareBase = next.selectedCompareBase;
    if (!Object.is(prev.selectedFilePath, next.selectedFilePath)) this.selectedFilePath = next.selectedFilePath;
    if (!Object.is(prev.selectedIsStaged, next.selectedIsStaged)) this.selectedIsStaged = next.selectedIsStaged;
    if (!Object.is(prev.selectedIgnoreWhitespace, next.selectedIgnoreWhitespace)) this.selectedIgnoreWhitespace = next.selectedIgnoreWhitespace;
    if (!Object.is(prev.selectedDiff, next.selectedDiff)) this.selectedDiff = next.selectedDiff;
    if (!Object.is(prev.selectedDiffTruncated, next.selectedDiffTruncated)) this.selectedDiffTruncated = next.selectedDiffTruncated;
    if (!Object.is(prev.selectedDiffTruncationReason, next.selectedDiffTruncationReason)) this.selectedDiffTruncationReason = next.selectedDiffTruncationReason;
    if (!Object.is(prev.selectedDiffPending, next.selectedDiffPending)) this.selectedDiffPending = next.selectedDiffPending;
    if (!Object.is(prev.selectedDiffError, next.selectedDiffError)) this.selectedDiffError = next.selectedDiffError;
    if (!Object.is(prev.selectionKind, next.selectionKind)) this.selectionKind = next.selectionKind;
    if (!Object.is(prev.activeTab, next.activeTab)) this.activeTab = next.activeTab;
    if (!Object.is(prev.viewSections, next.viewSections)) this.viewSections = next.viewSections;
    if (!Object.is(prev.historyList, next.historyList)) this.historyList = next.historyList;
    if (!Object.is(prev.terminalOpen, next.terminalOpen)) this.terminalOpen = next.terminalOpen;
    if (!Object.is(prev.isLoading, next.isLoading)) this.isLoading = next.isLoading;
    if (!Object.is(prev.error, next.error)) this.error = next.error;
    if (!Object.is(prev.trustRequired, next.trustRequired)) this.trustRequired = next.trustRequired;
    if (!Object.is(prev.isAmending, next.isAmending)) this.isAmending = next.isAmending;
    if (!Object.is(prev.isBare, next.isBare)) this.isBare = next.isBare;
    if (!Object.is(prev.generation, next.generation)) this.generation = next.generation;
    if (!Object.is(prev.statsPending, next.statsPending)) this.statsPending = next.statsPending;
    if (!Object.is(prev.statsFailed, next.statsFailed)) this.statsFailed = next.statsFailed;
    if (!Object.is(prev.statusUnavailableSince, next.statusUnavailableSince)) this.statusUnavailableSince = next.statusUnavailableSince;
    if (!Object.is(prev.operation, next.operation)) this.operation = next.operation;
    if (!Object.is(prev.stashEntries, next.stashEntries)) this.stashEntries = next.stashEntries;
    if (!Object.is(prev.stashFailed, next.stashFailed)) this.stashFailed = next.stashFailed;
    if (!Object.is(prev.stashTruncated, next.stashTruncated)) this.stashTruncated = next.stashTruncated;
    if (!Object.is(prev.tagsTruncated, next.tagsTruncated)) this.tagsTruncated = next.tagsTruncated;
    if (!Object.is(prev.tagsFailed, next.tagsFailed)) this.tagsFailed = next.tagsFailed;
    if (!Object.is(prev.watch, next.watch)) this.watch = next.watch;
    if (!Object.is(prev.fetchedAt, next.fetchedAt)) this.fetchedAt = next.fetchedAt;
  }
}

export function createRepoReactiveState(initial: RepoState = emptyProjected()): RepoReactiveState {
  return new RepoReactiveState(initial);
}
