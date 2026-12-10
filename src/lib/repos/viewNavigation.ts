import { get } from "svelte/store";
import { hasUnstagedChanges } from "../files/fileStatus";
import { sectionOff, viewDisabled } from "../features/clamp";
import { disabledFeatures } from "../features/featureStore";
import { graphStore, type InvokeFn } from "../stores/graphStore";
import type { CommitBody } from "../diff/compareTypes";
import type { CommitDraftStore } from "../stores/commitDraftStore";
import { toastStore } from "../stores/toastStore";
import { interfaceStore } from "../stores/interfaceStore";
import { historySelectionLabel, sanitizeHistoryList, type HistoryList } from "../views/historyList";
import { describeDestination, resolveSection } from "../views/viewRegistry";
import { createDiffSelection } from "./diffSelection";
import { sameRepo, type PathIdentityOptions } from "./paths";
import type { ViewTab } from "./persist";
import type { DiffPayload, RepoSession } from "./storeTypes";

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
  setFleetOpen?: (open: boolean) => void;
  /** Feature ids turned off in Settings → Features. Defaults to the feature store. */
  disabledFeatures?: () => readonly string[];
  /** Tells the user a switch was refused. Defaults to one toast linking to Settings → Features. */
  refuseDoor?: (destination: string) => void;
  /** Per-tab commit draft store; used to pre-fill HEAD's message when toggling Amend on. */
  commitDrafts?: Pick<CommitDraftStore, "read" | "set">;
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

  function selectCommitDiff(commitId: string): Promise<void> {
    return diffSelection.select({
      read: (invoke, repoPath) =>
        invoke<DiffPayload>("cmd_get_commit_diff", { repoPath, commitId }),
      filePath: null,
      commitId,
      isStaged: false,
      kind: "commit",
      history: "never",
    });
  }

  function selectCommitFileDiff(commitId: string, filePath: string): Promise<void> {
    if (doorClosed("history", "diff")) return Promise.resolve();
    return diffSelection.select({
      read: (invoke, repoPath) =>
        invoke<DiffPayload>("cmd_get_commit_file_diff", {
          repoPath,
          commitId,
          filePath,
        }),
      filePath,
      commitId,
      isStaged: false,
      kind: "commit",
      history: "always",
    });
  }

  function selectRangeDiff(from: string, to: string): Promise<void> {
    if (doorClosed("history", "diff")) return Promise.resolve();
    return diffSelection.select({
      read: (invoke, repoPath) =>
        invoke<DiffPayload>("cmd_get_range_diff", { repoPath, from, to }),
      filePath: `${from}...${to}`,
      commitId: null,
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
      read: (invoke, repoPath) =>
        invoke<DiffPayload>("cmd_get_compare_diff", {
          repoPath,
          from: base,
          to: target,
          filePath,
        }),
      filePath,
      commitId: target,
      compareBase: base,
      isStaged: false,
      kind: "compare",
      history: "always",
    });
  }

  /**
   * Asynchronously refetches the active session's selected diff when its
   * payload was cleared (by LRU trimming or deep idle shedding) while keeping
   * the session's current `activeTab` and `viewSections` untouched.
   */
  function reloadSelectedDiff(): Promise<void> {
    const session = deps.activeSession();
    if (
      !session ||
      session.selectedDiff !== null ||
      session.selectedDiffPending ||
      session.trustRequired ||
      session.missing ||
      session.error
    ) {
      return Promise.resolve();
    }
    const off = disabledNow();
    if (viewDisabled("history", off) || sectionOff("history", "diff", off)) {
      return Promise.resolve();
    }
    switch (session.selectionKind) {
      case "file": {
        const filePath = session.selectedFilePath;
        if (!filePath) return Promise.resolve();
        const isStaged = session.selectedIsStaged;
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
          history: "never",
          worktree: true,
        });
      }
      case "commit": {
        const commitId = session.selectedCommitId;
        if (!commitId) return Promise.resolve();
        const filePath = session.selectedFilePath;
        if (filePath) {
          return diffSelection.select({
            read: (invoke, repoPath) =>
              invoke<DiffPayload>("cmd_get_commit_file_diff", {
                repoPath,
                commitId,
                filePath,
              }),
            filePath,
            commitId,
            isStaged: false,
            kind: "commit",
            history: "never",
          });
        }
        return diffSelection.select({
          read: (invoke, repoPath) =>
            invoke<DiffPayload>("cmd_get_commit_diff", { repoPath, commitId }),
          filePath: null,
          commitId,
          isStaged: false,
          kind: "commit",
          history: "never",
        });
      }
      case "range": {
        const range = session.selectedFilePath;
        if (!range) return Promise.resolve();
        const sep = range.indexOf("...");
        if (sep <= 0 || sep + 3 >= range.length) return Promise.resolve();
        const from = range.slice(0, sep);
        const to = range.slice(sep + 3);
        return diffSelection.select({
          read: (invoke, repoPath) =>
            invoke<DiffPayload>("cmd_get_range_diff", { repoPath, from, to }),
          filePath: range,
          commitId: null,
          isStaged: false,
          kind: "range",
          history: "never",
        });
      }
      case "compare": {
        const base = session.selectedCompareBase;
        const target = session.selectedCommitId;
        if (!base || !target) return Promise.resolve();
        const filePath = session.selectedFilePath;
        return diffSelection.select({
          read: (invoke, repoPath) =>
            invoke<DiffPayload>("cmd_get_compare_diff", {
              repoPath,
              from: base,
              to: target,
              filePath,
            }),
          filePath,
          commitId: target,
          compareBase: base,
          isStaged: false,
          kind: "compare",
          history: "never",
        });
      }
    }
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
      selectedCompareBase: null,
      selectedDiff: null,
      selectedDiffTruncated: false,
      selectedDiffTruncationReason: null,
      selectedDiffSecretFindings: [],
      selectedDiffSecretFindingsTotal: 0,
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
    reloadSelectedDiff,
    supersedeDiffSelection: () => {
      diffSelection.supersede();
    },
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
        selectedCompareBase: null,
        selectionKind: "file",
        selectedDiffPending: false,
        ...(filePath === null
          ? {
              selectedDiff: null,
              selectedDiffTruncated: false,
              selectedDiffTruncationReason: null,
              selectedDiffError: null,
              selectedIsStaged: false,
            }
          : {}),
      });
    },
    setIgnoreWhitespace: (next: boolean) => {
      const session = deps.activeSession();
      if (!session) return;
      if (session.selectedIgnoreWhitespace === next) return;
      const {
        selectedFilePath: filePath,
        selectedIsStaged: isStaged,
        selectionKind,
      } = session;
      deps.applyToSession(session.id, session.generation, {
        selectedIgnoreWhitespace: next,
      });
      if (selectionKind !== "file" || !filePath) return;
      void selectFileDiff(filePath, isStaged);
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
    selectRangeDiff,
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
        selectedFilePath: null,
        selectedDiff: null,
        selectedDiffTruncated: false,
        selectedDiffTruncationReason: null,
        selectedDiffSecretFindings: [],
        selectedDiffSecretFindingsTotal: 0,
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
      deps.applyToSession(session.id, session.generation, { isAmending });
      if (!isAmending || !deps.commitDrafts) return;
      if (deps.commitDrafts.read(session.id).trim() !== "") return;

      const currentBranch = session.branches.find((b) => b.is_current);
      let headOid = currentBranch?.tip_commit_id ?? "";
      let headSummary = currentBranch?.last_summary ?? "";
      if (!headOid) {
        const graph = get(graphStore);
        const headCommit =
          (graph.headId ? graph.commits.find((c) => c.id === graph.headId) : undefined) ??
          graph.commits[0];
        if (headCommit) {
          headOid = headCommit.id;
          headSummary = headCommit.summary;
        }
      }
      if (!headOid) return;

      const { id: sessionId, generation, path: repoPath } = session;
      const drafts = deps.commitDrafts;
      void invokeFn<CommitBody[]>("cmd_get_commit_bodies", {
        repoPath,
        commitIds: [headOid],
      })
        .then((rows) => {
          const latest = deps.activeSession();
          if (
            !latest ||
            latest.id !== sessionId ||
            latest.generation !== generation ||
            !latest.isAmending ||
            drafts.read(sessionId).trim() !== ""
          ) {
            return;
          }
          const body = rows[0]?.body.trimEnd() ?? "";
          const fullMessage = body
            ? headSummary
              ? `${headSummary}\n\n${body}`
              : body
            : headSummary;
          if (fullMessage) drafts.set(fullMessage);
        })
        .catch(() => {
          // Best-effort prefill: if HEAD has no body or the read fails, leave the draft untouched.
          const latest = deps.activeSession();
          if (
            headSummary &&
            latest &&
            latest.id === sessionId &&
            latest.generation === generation &&
            latest.isAmending &&
            drafts.read(sessionId).trim() === ""
          ) {
            drafts.set(headSummary);
          }
        });
    },
  };
}
