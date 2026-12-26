// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { hasUnstagedChanges } from "../files/fileStatus";
import { sectionOff, viewDisabled } from "../features/clamp";
import { disabledFeatures } from "../features/featureStore";
import { graphStore, type InvokeFn } from "../stores/graphStore";
import { toastStore } from "../stores/toastStore";
import { interfaceStore } from "../stores/interfaceStore";
import { historySelectionLabel, sanitizeHistoryList, type HistoryList } from "../views/historyList";
import { describeDestination, resolveSection } from "../views/viewRegistry";
import { createDiffSelection } from "./diffSelection";
import { sameRepo, type PathIdentityOptions } from "./paths";
import type { ViewTab } from "./persist";
import type { CommitTarget, DiffPayload, RepoSession } from "./storeTypes";
import type { CommitSessionSelection } from "../commit/sessionAttribution";

export type ViewSessionPatch =
  | Partial<RepoSession>
  | ((current: RepoSession) => Partial<RepoSession>);

export interface ViewNavigationDeps {
  invoke: InvokeFn;
  options: PathIdentityOptions;
  activeSession(): RepoSession | undefined;
  applyToSession(id: string, generation: number, patchOrFn: ViewSessionPatch): boolean;
  getOpenEpoch(): number;
  bumpOpenEpoch(): number;
  openRepo(
    rawPath: string,
    extras?: { onReady?: (canonicalPath: string) => void },
  ): Promise<boolean>;
  flushPersist(force?: boolean): void;
  selectCommitById?: (
    commitId: string,
    opts?: { summary?: string; pin?: boolean },
  ) => Promise<void>;
  reloadCommitDetails?: (
    commitId: string,
    parentIndex: number | null,
    repoPath?: string,
  ) => Promise<void>;
  setFleetOpen?: (open: boolean) => void;
  /** Feature ids turned off in Settings → Features. Defaults to the feature store. */
  disabledFeatures?: () => readonly string[];
  /** Tells the user a switch was refused. Defaults to one toast linking to Settings → Features. */
  refuseDoor?: (destination: string) => void;
}

/** One notice, with a way to the switch that closed the door. */
function noticeDoorClosed(destination: string): void {
  toastStore.action(
    `${destination} is turned off in Settings → Features.`,
    "Open Features settings",
    () => {
      window.dispatchEvent(
        new CustomEvent("waylode:open-settings", { detail: { section: "features" } }),
      );
    },
  );
}

/**
 * Owns diff/file/commit selection, history lens selection, active view tab/section,
 * terminal dock visibility, and commit amend state.
 */
export function createViewNavigation(deps: ViewNavigationDeps) {
  const { invoke: invokeFn, options } = deps;
  const selectCommitById =
    deps.selectCommitById ??
    ((commitId, opts) => graphStore.selectCommitById(commitId, opts));
  const reloadCommitDetails =
    deps.reloadCommitDetails ??
    ((commitId, parentIndex, repoPath) =>
      graphStore.reloadDetailsForParent(commitId, parentIndex, repoPath));
  const setFleetOpen =
    deps.setFleetOpen ?? ((open) => interfaceStore.setFleetOpen(open));

  const disabledNow = deps.disabledFeatures ?? disabledFeatures;
  const refuse = deps.refuseDoor ?? noticeDoorClosed;

  /**
   * True when `tab` (or `section` of it) is turned off. The caller leaves
   * state alone and the user is told once; a refused link must never land on
   * Work without saying why.
   */
  function doorClosed(tab: ViewTab, section?: string): boolean {
    const off = disabledNow();
    if (viewDisabled(tab, off)) {
      refuse(describeDestination(tab));
      return true;
    }
    const wanted = section ? resolveSection(tab, section) : null;
    if (wanted && sectionOff(tab, wanted, off)) {
      refuse(describeDestination(tab, wanted));
      return true;
    }
    return false;
  }

  const diffSelection = createDiffSelection({
    invoke: invokeFn,
    activeSession: deps.activeSession,
    applyToSession: deps.applyToSession,
    openEpoch: deps.getOpenEpoch,
  });

  function selectFileDiff(filePath: string, isStaged: boolean = false): Promise<void> {
    // Every caller (the sidebar's file list, the diff pane itself, the refetch
    // after a mutation, which asks only while History → Diff is shown through
    // the feature clamp) shows the diff in History; with that door closed a
    // click would show nothing.
    if (doorClosed("history", "diff")) return Promise.resolve();
    return diffSelection.select({
      read: (invoke, repoPath, ignoreWhitespace) =>
        invoke<DiffPayload>("cmd_get_file_diff", {
          repoPath,
          filePath,
          isStaged,
          ignoreWhitespace,
        }),
      filePath,
      commitId: null,
      isStaged,
      kind: "file",
      history: "unlessNavigated",
      worktree: true,
    });
  }

  /** Normalizes a 1-based parent index: `null` represents Parent 1 (default). */
  function normalizeParentIndex(parentIndex: number | null | undefined): number | null {
    return parentIndex != null && parentIndex > 1 ? parentIndex : null;
  }

  /**
   * Resolves the merge parent index for a commit diff request: explicit value
   * wins, otherwise preserves the active parent when staying on the same
   * commit, and resets to `null` (Parent 1) when opening a different commit.
   */
  function resolveCommitParentIndex(
    commitId: string,
    explicitParentIndex?: number | null,
  ): number | null {
    if (explicitParentIndex !== undefined) {
      return normalizeParentIndex(explicitParentIndex);
    }
    const session = deps.activeSession();
    if (session?.selectedCommitId === commitId && session.selectionKind === "commit") {
      return session.selectedCommitParentIndex ?? null;
    }
    return null;
  }

  function selectCommitDiff(
    commitId: string,
    parentIndex?: number | null,
  ): Promise<void> {
    const resolvedParent = resolveCommitParentIndex(commitId, parentIndex);
    return diffSelection.select({
      read: (invoke, repoPath, ignoreWhitespace) =>
        invoke<DiffPayload>("cmd_get_commit_diff", {
          repoPath,
          commitId,
          ignoreWhitespace,
          ...(resolvedParent !== null ? { parentIndex: resolvedParent } : {}),
        }),
      filePath: null,
      commitId,
      commitParentIndex: resolvedParent,
      isStaged: false,
      kind: "commit",
      history: "never",
    });
  }

  function selectCommitFileDiff(
    commitId: string,
    filePath: string,
    parentIndex?: number | null,
  ): Promise<void> {
    if (doorClosed("history", "diff")) return Promise.resolve();
    const resolvedParent = resolveCommitParentIndex(commitId, parentIndex);
    return diffSelection.select({
      read: (invoke, repoPath, ignoreWhitespace) =>
        invoke<DiffPayload>("cmd_get_commit_file_diff", {
          repoPath,
          commitId,
          filePath,
          ignoreWhitespace,
          ...(resolvedParent !== null ? { parentIndex: resolvedParent } : {}),
        }),
      filePath,
      commitId,
      commitParentIndex: resolvedParent,
      isStaged: false,
      kind: "commit",
      history: "always",
    });
  }

  function selectRange(from: string, to: string, filePath: string | null): Promise<void> {
    if (doorClosed("history", "diff")) return Promise.resolve();
    return diffSelection.select({
      read: (invoke, repoPath, ignoreWhitespace) =>
        invoke<DiffPayload>("cmd_get_range_diff", {
          repoPath,
          from,
          to,
          filePath,
          ignoreWhitespace,
        }),
      filePath,
      commitId: null,
      rangeFrom: from,
      rangeTo: to,
      isStaged: false,
      kind: "range",
      history: "always",
    });
  }

  function selectComparison(
    base: string,
    target: string,
    filePath: string | null,
  ): Promise<void> {
    if (doorClosed("history", "diff")) return Promise.resolve();
    return diffSelection.select({
      read: (invoke, repoPath, ignoreWhitespace) =>
        invoke<DiffPayload>("cmd_get_compare_diff", {
          repoPath,
          from: base,
          to: target,
          filePath,
          ignoreWhitespace,
        }),
      filePath,
      commitId: target,
      compareBase: base,
      isStaged: false,
      kind: "compare",
      history: "always",
    });
  }

  /** A stash entry, by object id: its position on the stack is anyone's to move. */
  function selectStash(oid: string, filePath: string | null): Promise<void> {
    if (doorClosed("history", "diff")) return Promise.resolve();
    return diffSelection.select({
      read: (invoke, repoPath, ignoreWhitespace) =>
        filePath === null
          ? invoke<DiffPayload>("cmd_stash_show", { repoPath, oid, ignoreWhitespace })
          : invoke<DiffPayload>("cmd_stash_file_diff", { repoPath, oid, filePath, ignoreWhitespace }),
      filePath,
      commitId: null,
      stash: oid,
      isStaged: false,
      kind: "stash",
      history: "always",
    });
  }

  async function previewUncommitted(
    repoPath?: string,
    isStaged?: boolean,
  ): Promise<void> {
    if (doorClosed("history", "diff")) return;
    const session = deps.activeSession();
    const target = repoPath ?? session?.path;
    if (!target) return;
    if (
      !session ||
      !sameRepo(session.path, target, options) ||
      session.isLoading ||
      session.error
    ) {
      let preview: Promise<void> | undefined;
      await deps.openRepo(target, {
        onReady: () => {
          preview = previewUncommitted(undefined, isStaged);
        },
      });
      await preview;
      return;
    }
    const file =
      session.statuses.find(
        (status) =>
          isStaged === undefined ||
          (isStaged ? status.is_staged : hasUnstagedChanges(status)),
      ) ?? session.statuses[0];
    const side =
      isStaged === false && file && hasUnstagedChanges(file)
        ? false
        : (file?.is_staged ?? false);
    deps.bumpOpenEpoch();
    diffSelection.supersede();
    deps.applyToSession(session.id, session.generation, {
      selectedFilePath: file?.path ?? null,
      selectedCommitId: null,
      selectedCommitParentIndex: null,
      selectedCompareBase: null,
      selectedRangeFrom: null,
      selectedRangeTo: null,
      selectedStash: null,
      selectedDiff: null,
      selectedDiffTruncated: false,
      selectedDiffTruncationReason: null,
      selectedDiffError: null,
      selectedDiffPending: Boolean(file),
      selectedIsStaged: side,
      selectionKind: "file",
      activeTab: "history",
      viewSections: { ...session.viewSections, history: "diff" },
    });
    setFleetOpen(false);
    if (file) await selectFileDiff(file.path, side);
  }

  return {
    previewUncommitted,
    selectFileDiff,
    selectFilePath: (filePath: string | null) => {
      const session = deps.activeSession();
      if (!session) return;
      // A diff read in flight would apply its own file when it lands. This
      // selection is newer, so it stops that read: otherwise a read slowed by
      // an agent's load lands later and Code view opens its file unasked.
      diffSelection.supersede();
      deps.applyToSession(session.id, session.generation, {
        selectedFilePath: filePath,
        selectedCommitId: null,
        selectedCommitParentIndex: null,
        selectedCompareBase: null,
        selectedRangeFrom: null,
        selectedRangeTo: null,
        selectedStash: null,
        selectionKind: "file",
        selectedDiffPending: false,
      });
    },
    setIgnoreWhitespace: (next: boolean) => {
      const session = deps.activeSession();
      if (!session) return;
      if (session.selectedIgnoreWhitespace === next) return;
      const {
        selectedFilePath: filePath,
        selectedCommitId: commitId,
        selectedCommitParentIndex: parentIndex,
        selectedCompareBase: compareBase,
        selectedRangeFrom: rangeFrom,
        selectedRangeTo: rangeTo,
        selectedStash: stash,
        selectedIsStaged: isStaged,
        selectionKind,
      } = session;
      deps.applyToSession(session.id, session.generation, {
        selectedIgnoreWhitespace: next,
      });
      if (selectionKind === "file") {
        if (filePath) void selectFileDiff(filePath, isStaged);
      } else if (selectionKind === "commit") {
        if (!commitId) return;
        if (filePath) void selectCommitFileDiff(commitId, filePath, parentIndex);
        else void selectCommitDiff(commitId, parentIndex);
      } else if (selectionKind === "range") {
        if (rangeFrom && rangeTo) void selectRange(rangeFrom, rangeTo, filePath);
      } else if (selectionKind === "compare") {
        if (compareBase && commitId) void selectComparison(compareBase, commitId, filePath);
      } else if (selectionKind === "stash") {
        if (stash) void selectStash(stash, filePath);
      }
    },
    setCommitParentIndex: (parentIndex: number) => {
      const session = deps.activeSession();
      if (!session || session.selectionKind !== "commit" || !session.selectedCommitId) return;
      const normalized = normalizeParentIndex(parentIndex);
      if ((session.selectedCommitParentIndex ?? null) === normalized) return;
      const { selectedCommitId: commitId, selectedFilePath: filePath, path: repoPath } = session;
      void reloadCommitDetails(commitId, normalized, repoPath);
      if (filePath) void selectCommitFileDiff(commitId, filePath, normalized);
      else void selectCommitDiff(commitId, normalized);
    },
    selectHistoryCommit: (
      commitId: string,
      opts: { summary?: string; pin?: boolean; label?: string } = {},
    ) => {
      if (!commitId) return;
      historySelectionLabel.set(opts.label ? { commitId, label: opts.label } : null);
      void selectCommitById(commitId, { summary: opts.summary, pin: opts.pin });
      void selectCommitDiff(commitId);
    },
    selectCommitDiff,
    selectCommitFileDiff,
    selectRangeDiff: (from: string, to: string) => selectRange(from, to, null),
    selectRangeFileDiff: (from: string, to: string, filePath: string) =>
      selectRange(from, to, filePath),
    selectStashDiff: (oid: string) => selectStash(oid, null),
    selectStashFileDiff: (oid: string, filePath: string) => selectStash(oid, filePath),
    selectCompareDiff: (base: string, target: string) =>
      selectComparison(base, target, null),
    selectCompareFileDiff: (base: string, target: string, filePath: string) =>
      selectComparison(base, target, filePath),
    setActiveTab: (tab: ViewTab, section?: string) => {
      if (doorClosed(tab, section)) return;
      deps.bumpOpenEpoch();
      const session = deps.activeSession();
      if (!session) return;
      const resolved = section ? resolveSection(tab, section) : null;
      deps.applyToSession(session.id, session.generation, {
        activeTab: tab,
        ...(resolved
          ? { viewSections: { ...session.viewSections, [tab]: resolved } }
          : {}),
        ...(tab === "history" && resolved === "graph"
          ? { historyList: "commits" as const }
          : {}),
      });
      deps.flushPersist();
    },
    setHistoryList: (list: HistoryList) => {
      const session = deps.activeSession();
      if (!session) return;
      const next = sanitizeHistoryList(list);
      if (session.historyList === next) return;
      deps.applyToSession(session.id, session.generation, { historyList: next });
      deps.flushPersist();
    },
    setViewSection: (tab: ViewTab, section: string) => {
      if (doorClosed(tab, section)) return;
      deps.bumpOpenEpoch();
      const session = deps.activeSession();
      if (!session) return;
      const resolved = resolveSection(tab, section);
      if (!resolved || session.viewSections[tab] === resolved) return;
      deps.applyToSession(session.id, session.generation, {
        viewSections: { ...session.viewSections, [tab]: resolved },
      });
      deps.flushPersist();
    },
    setTerminalOpen: (open: boolean): boolean => {
      const session = deps.activeSession();
      if (!session || session.terminalOpen === open) return false;
      if (
        !deps.applyToSession(session.id, session.generation, {
          terminalOpen: open,
        })
      ) {
        return false;
      }
      deps.flushPersist();
      return true;
    },
    toggleTerminal: (): boolean => {
      const session = deps.activeSession();
      if (!session) return false;
      if (
        !deps.applyToSession(session.id, session.generation, {
          terminalOpen: !session.terminalOpen,
        })
      ) {
        return false;
      }
      deps.flushPersist();
      return true;
    },
    inspectCommitInHistory: (commitId: string) => {
      if (doorClosed("history")) return;
      deps.bumpOpenEpoch();
      const session = deps.activeSession();
      if (!session || !commitId) return;
      // As in selectFilePath: a newer selection stops the read in flight.
      diffSelection.supersede();
      deps.applyToSession(session.id, session.generation, {
        selectedDiffPending: false,
        selectedCommitId: commitId,
        selectedCompareBase: null,
        selectedRangeFrom: null,
        selectedRangeTo: null,
        selectedStash: null,
        selectedFilePath: null,
        selectedDiff: null,
        selectedDiffTruncated: false,
        selectedDiffTruncationReason: null,
        selectedDiffError: null,
        selectedIsStaged: false,
        selectionKind: "commit",
        activeTab: "history",
        historyList: "commits",
      });
      deps.flushPersist();
    },
    setAmending: (isAmending: boolean) => {
      const session = deps.activeSession();
      if (!session) return;
      deps.applyToSession(session.id, session.generation, {
        isAmending,
        ...(isAmending ? { commitTarget: null } : {}),
      });
    },
    setCommitTarget: (commitTarget: CommitTarget | null) => {
      const session = deps.activeSession();
      if (!session) return;
      deps.applyToSession(session.id, session.generation, {
        commitTarget,
        ...(commitTarget ? { isAmending: false } : {}),
      });
    },
    setSelectedCommitSession: (selectedCommitSession: CommitSessionSelection) => {
      const session = deps.activeSession();
      if (!session) return;
      deps.applyToSession(session.id, session.generation, { selectedCommitSession });
    },
  };
}
