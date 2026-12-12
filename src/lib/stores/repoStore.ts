import type { RebaseOutcome, RebasePlanRange, RebaseStep } from "../rebase/planner";
import { derived, get, readable, writable, type Readable } from "svelte/store";
import {
  invoke,
  ipcErrorKind,
  readSecretOverrideApproval,
  type SecretOverrideApproval,
} from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { interfaceStore } from "./interfaceStore";
import { applyFeatureClamp } from "../features/clamp";
import { featureStore } from "../features/featureStore";
import { formatErrorRaw } from "../ui/formatError";
import { describeError, mirrorUserFacingError } from "../ui/copy/describeFailure";
import { diagnostics } from "../diagnostics/diagnostics";
import { harnessStore } from "./harnessStore";
import { askChoice } from "./modalStore";
import { toastStore } from "./toastStore";
import {
  mergeBranchesByIdentity,
  parseBranchPage,
  parseTagList,
  REMOTE_BRANCH_PAGE_SIZE,
  type BranchCounts,
  type BranchInfo,
  type BranchPage,
  type DeadbranchCleanResult,
  type DeadbranchRestoreResult,
  type MergeTeardownResult,
  type RemoteBranchPagination,
  type TagInfo,
  type WorktreeCreated,
  type WorktreeRemoval,
} from "../branches/types";
import type { DeleteOutcome } from "../files/types";
import { readFileWriteError } from "../files/fileWrite";
import { filterStore } from "./filterStore";
import { graphStore, type InvokeFn } from "./graphStore";
import { sessionsByRepo, terminalSessions } from "../terminal/sessionRegistry";
import { requestRepositoryTrust } from "../repos/repositoryTrust";
import {
  displayName,
  isCaseInsensitiveFs,
  sameRepo,
  type PathIdentityOptions,
} from "../repos/paths";
import {
  browserStorage,
  savePersistedWorkspace,
  workspaceToPersisted,
  type ViewTab,
} from "../repos/persist";
import { emptyWorkspace, MAX_OPEN_TABS, type WorkspaceTabs } from "../repos/tabModel";
import * as workspaceSync from "../codeintel/workspaceSync";
import { autoInit } from "../codeintel/autoInit";
import { liveIndex } from "../codeintel/liveIndex";
import { familyFromCommonDir } from "../repos/repoFamily";
import { noteActiveCheckout } from "../repos/stackState";
import { type StashAction, type StashEntry, type StashSaveOptions } from "../repos/stash";
import type { MergeMode } from "../branches/mergeSelection";
import {
  parseGitPreflight,
  type GitIdentity,
  type GitPreflight,
  type IdentityScope,
} from "../repos/gitPreflight";
import {
  AUTO_FETCH_TICK_MS,
  createAutoFetchScheduler,
  loadAutoFetchPrefs,
  parseAutoFetchOutcome,
  saveAutoFetchPrefs,
  withAutoFetchSetting,
  type AutoFetchOutcome,
  type AutoFetchPrefs,
  type AutoFetchSetting,
} from "../repos/autoFetch";
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
import { hasUnstagedChanges } from "../files/fileStatus";
import { indexSelectionPaths } from "../repos/bulkOps";
import {
  operationStatesEqual,
  type OperationAction,
  type OperationState,
  type RepoOperation,
} from "../repos/operation";
import { shallowRecordListEqual } from "../repos/statusPoll";
import { readBackgroundDocument } from "../runtime/foreground";
import { decideCadence } from "../runtime/loadCadence";
import { parseRemoteList, type RemoteChange, type RemoteInfo } from "../repos/remotes";
import { parseSubmoduleList, type SubmoduleChange, type SubmoduleInfo } from "../repos/submodules";
import {
  runAcrossRepos,
  type BulkRunReport,
  type RepoTarget,
  type RunOptions,
} from "../repos/workspaceOps";
import { mapItems, DEFAULT_FAN_OUT } from "../async/pool";
import {
  summarizeWorkspace,
  bulkSkipReason,
  type RepoWipInput,
  type WorkspaceWip,
} from "../repos/wipSummary";
import {
  collectRepoFacts,
  pathsTrustedForBackground,
  toWipInput,
  type RepoFacts,
} from "../repos/facts";
import { watchStatesEqual, type WatchState } from "../repos/watchState";
import { createSessionBook } from "../repos/sessionBook";
import { createCommitDraftStore } from "./commitDraftStore";
import { flushOnPageHide } from "../async/deferredWrite";
import type { FilePatch } from "../diff/patchBuilder";
import type { RepoChange } from "../repos/events";
import type { ReleasePublishResult } from "../ops/model";
import {
  ACTIVATION_FRESH_MS,
  createHydrationController,
  facetForChange,
  mergeFacets,
  repositoryTrustRefused,
  STATS_DRAIN_MAX_BATCHES,
  STATS_PUBLISH_EVERY,
  type BranchGraphFacetPayload,
  type FileStatusFacetPayload,
  type HydrationFacet,
  type MetadataFacetPayload,
} from "../repos/hydration";
import {
  createStatusPoller,
  STATUS_UNAVAILABLE_AFTER_FAILURES,
} from "../repos/statusPoller";
import { createWatchCoordinator } from "../repos/watchCoordinator";
import { createTabActions } from "../repos/tabActions";
import { createViewNavigation } from "../repos/viewNavigation";
import {
  createMutationRunner,
  mutationOutput,
  recordPolicyVerdict,
  REPOSITORY_CHANGED,
  WORKTREE_ONLY,
} from "../repos/mutationRunner";
import type {
  MutationOutcome,
  MutationTarget,
  ResetMode,
  IndexAction,
  CommitSigningConfig,
  CommitSigningMode,
  CommitOptions,
  SelectionKind,
  FileStatus,
  ResolvedRepo,
  BranchStatsReport,
  OpenRepoTab,
  DiffPayload,
  RepoSession,
  RepoState,
  InternalState,
  RepoStoreDeps,
} from "../repos/storeTypes";
import { createProjectionCache, emptyProjected, project } from "../repos/projection";
import { COMPACT_BUDGETS } from "../resourceBudgets";

export type {
  MutationOutcome,
  MutationTarget,
  ResetMode,
  IndexAction,
  CommitSigningConfig,
  CommitSigningMode,
  CommitOptions,
  SelectionKind,
  FileStatus,
  ResolvedRepo,
  BranchStatsReport,
  OpenRepoTab,
  DiffPayload,
  RepoSession,
  RepoState,
  RepoStoreDeps,
};
export type { BranchCounts, BranchInfo, BranchPage, RemoteBranchPagination, TagInfo, ViewTab };
export type { OperationAction, OperationState, RepoOperation };
export type { StashAction, StashEntry, RemoteChange, SubmoduleChange };
export type { WatchState };
export type { BulkRunReport, WorkspaceWip };
export type { RepoFacts };
export type { InvokeFn };
export type {
  FileStatusFacetPayload,
  BranchGraphFacetPayload,
  MetadataFacetPayload,
  HydrationFacet,
};
export {
  facetForChange,
  mergeFacets,
  STATS_DRAIN_MAX_BATCHES,
  ACTIVATION_FRESH_MS,
  STATUS_UNAVAILABLE_AFTER_FAILURES,
  STATS_PUBLISH_EVERY,
  repositoryTrustRefused,
  pathsTrustedForBackground,
};

const MENU_RECENT_CAP = 12;
/** Trailing debounce for localStorage writes and the native-menu rebuild. */
const PERSIST_DEBOUNCE_MS = 300;
/** Default page size for incremental `cmd_list_tags` pagination. */
const TAG_PAGE_SIZE = 400;

export function createRepoStore(deps: RepoStoreDeps = {}) {
  const invokeFn = deps.invoke ?? (invoke as InvokeFn);
  const storage = deps.storage === undefined ? browserStorage() : deps.storage;
  const options: PathIdentityOptions = {
    caseInsensitive: deps.caseInsensitive ?? isCaseInsensitiveFs(),
  };
  const graph = deps.graph ?? graphStore;
  const filters = deps.filter ?? filterStore;
  const terminals = deps.terminals ?? {
    countFor: (repoPath: string) => sessionsByRepo(get(terminalSessions), options).get(repoPath) ?? 0,
    hostedFor: (repoPath: string) =>
      sessionsByRepo(
        get(terminalSessions).filter((record) => !!record.checkout),
        options,
      ).get(repoPath) ?? 0,
  };

  /** Rows `publish` can reuse; see `ProjectionCache`. */
  const projection = createProjectionCache();
  let internal: InternalState = {
    workspace: emptyWorkspace(),
    sessions: {},
    workspaceError: null,
  };
  /** Insertion-ordered tab ids from least to most recently used. */
  const sessionRecency = new Set<string>();
  let sessionCacheLimit = Math.max(
    1,
    Math.floor(deps.sessionCacheLimit ?? COMPACT_BUDGETS.session_cache_repositories),
  );

  const { subscribe, set: setPublished } = writable<RepoState>(emptyProjected());
  // The projection as the sessions say it, before features are subtracted:
  // turning a feature back on must restore what was saved, so the clamp is
  // applied where the view is read and never written into a session.
  let projected: RepoState = emptyProjected();
  let disabledNow: readonly string[] = [];
  function set(state: RepoState) {
    projected = state;
    setPublished(applyFeatureClamp(state, disabledNow));
  }
  featureStore.subscribe(({ disabled }) => {
    if (disabled === disabledNow) return;
    disabledNow = disabled;
    setPublished(applyFeatureClamp(projected, disabled));
  });

  function field<T>(select: (state: RepoState) => T): Readable<T> {
    return readable(select(get({ subscribe })), (setValue) => {
      let held: { value: T } | null = null;
      return subscribe((state) => {
        const value = select(state);
        if (held !== null && Object.is(held.value, value)) return;
        held = { value };
        setValue(value);
      });
    });
  }

  const contentRevisions = writable<Record<string, string>>({});
  let openEpoch = 0;
  let syncingFilter = false;

  const sessionBook = createSessionBook((a, b) => sameRepo(a, b, options));
  const { snapshotRuns, pollRuns, statusPollApplied, statsInflight } = sessionBook;

  let lastPersistedPayload: string | null = null;
  let lastSentRecentsJson: string | null = null;
  let lastWorkspaceSyncKey: string | null = null;
  const commitDrafts = createCommitDraftStore({ storage });
  let draftTabs: readonly { id: string }[] | null = null;
  let lastLiveScopeKey: string | null = null;
  let persistTimer: ReturnType<typeof setTimeout> | null = null;
  let workspaceEpoch = 0;
  let droppedPaths: string[] = [];
  let persistSuspended = 0;

  let publishHeld = 0;
  let publishOwed = false;

  function holdPublish(): () => void {
    publishHeld += 1;
    let released = false;
    return () => {
      if (released) return;
      released = true;
      publishHeld -= 1;
      if (publishHeld === 0 && publishOwed) {
        publishOwed = false;
        publish();
      }
    };
  }

  function publish() {
    if (publishHeld > 0) {
      publishOwed = true;
      return;
    }
    const activeId = internal.workspace.activeId;
    if (activeId) {
      const family = familyFromCommonDir(internal.sessions[activeId]?.commonDir, options);
      noteActiveCheckout(family?.key, activeId);
    }
    if (draftTabs !== internal.workspace.tabs) {
      draftTabs = internal.workspace.tabs;
      commitDrafts.retain(draftTabs.map((tab) => tab.id));
    }
    commitDrafts.setActiveTab(activeId);
    set(project(internal, options, projection));
    persist();
    const active = internal.workspace.activeId
      ? internal.sessions[internal.workspace.activeId]
      : undefined;
    const trusted = pathsTrustedForBackground(
      internal.workspace.tabs.map((tab) => ({
        path: tab.path,
        trustRequired: internal.sessions[tab.id]?.trustRequired === true,
        missing: internal.sessions[tab.id]?.missing === true,
        parked: internal.sessions[tab.id]?.watch.status === "parked",
      })),
      active?.path ?? null,
    );
    const visible = !readBackgroundDocument();
    const syncKey = JSON.stringify([trusted.activeKey, trusted.retainedKeys]);
    if (syncKey !== lastWorkspaceSyncKey) {
      lastWorkspaceSyncKey = syncKey;
      workspaceSync.scheduleWorkspaceSync(trusted.activeKey, trusted.retainedKeys);
      autoInit.setScope({
        activeKey: trusted.activeKey,
        retainedKeys: trusted.retainedKeys,
        visible,
      });
    }
    const liveKey = JSON.stringify([trusted.activeKey, trusted.liveKeys]);
    if (liveKey !== lastLiveScopeKey) {
      lastLiveScopeKey = liveKey;
      liveIndex.setScope({
        activeKey: trusted.activeKey,
        retainedKeys: trusted.liveKeys,
        visible,
      });
    }
  }

  function commitEdit(closed: readonly string[] = []) {
    workspaceEpoch += 1;
    for (const path of closed) {
      if (path && !droppedPaths.includes(path)) droppedPaths.push(path);
    }
    if (droppedPaths.length > MAX_OPEN_TABS * 2) {
      droppedPaths = droppedPaths.slice(-MAX_OPEN_TABS * 2);
    }
  }

  function persist() {
    if (persistSuspended > 0) return;
    if (persistTimer !== null || typeof setTimeout === "undefined") return;
    persistTimer = setTimeout(() => flushPersist(), PERSIST_DEBOUNCE_MS);
  }

  function flushPersist(force = false) {
    if (persistTimer !== null) {
      clearTimeout(persistTimer);
      persistTimer = null;
    }
    if (persistSuspended > 0) return;
    const data = workspaceToPersisted(internal.workspace, internal.sessions, workspaceEpoch);
    const recents = internal.workspace.recents.slice(0, MENU_RECENT_CAP);
    const payload = JSON.stringify({ data, recents, dropped: droppedPaths });
    if (!force && payload === lastPersistedPayload) return;
    const closed = droppedPaths.slice();
    if (!savePersistedWorkspace(storage, data, closed, options)) {
      lastPersistedPayload = null;
      if (typeof setTimeout !== "undefined" && persistTimer === null) {
        persistTimer = setTimeout(() => flushPersist(), PERSIST_DEBOUNCE_MS);
      }
    } else {
      lastPersistedPayload = payload;
      droppedPaths = [];
    }
    const recentsJson = JSON.stringify(recents);
    if (recentsJson !== lastSentRecentsJson) {
      lastSentRecentsJson = recentsJson;
      void invokeFn("cmd_set_recent_menu", { paths: recents }).catch((error) => {
        if (lastSentRecentsJson === recentsJson) lastSentRecentsJson = null;
        diagnostics.warn("desktop:recent-menu", error);
      });
    }
  }

  function replaceWorkspace(next: WorkspaceTabs) {
    internal = { ...internal, workspace: next };
  }

  function putSession(session: RepoSession) {
    internal.sessions[session.id] = session;
    if (!sessionRecency.has(session.id)) {
      sessionRecency.add(session.id);
    }
  }

  function hasSessionPayload(session: RepoSession): boolean {
    return (
      session.hasHydrated ||
      session.selectedDiff !== null ||
      session.statuses.length > 0 ||
      session.branches.length > 0 ||
      session.tags.length > 0 ||
      session.stashEntries.length > 0
    );
  }

  function clearSessionPayload(session: RepoSession): RepoSession {
    return {
      ...session,
      selectedDiff: null,
      selectedDiffTruncated: false,
      selectedDiffTruncationReason: null,
      selectedDiffPending: false,
      selectedDiffError: null,
      statuses: [],
      branches: [],
      tags: [],
      stashEntries: [],
      hasHydrated: false,
      isLoading: false,
      statsPending: false,
      generation: session.generation + 1,
    };
  }

  function touchSession(id: string): void {
    if (!internal.sessions[id]) return;
    sessionRecency.delete(id);
    sessionRecency.add(id);
  }

  function trimSessions(publishIfChanged = false): number {
    const activeId = internal.workspace.activeId;
    const maxBackground = Math.max(0, sessionCacheLimit - (activeId !== null ? 1 : 0));
    let retainedBackground = 0;
    for (const [id, session] of Object.entries(internal.sessions)) {
      if (id !== activeId && hasSessionPayload(session)) {
        retainedBackground += 1;
      }
    }
    if (retainedBackground <= maxBackground) return 0;

    let trimmed = 0;
    for (const id of sessionRecency) {
      if (retainedBackground <= maxBackground) break;
      if (id === activeId) continue;
      const session = internal.sessions[id];
      if (!session || !hasSessionPayload(session)) continue;
      hydration.cancelStatus(id);
      sessionBook.hydratedAt.delete(id);
      sessionBook.statsDrained.delete(id);
      internal.sessions[id] = clearSessionPayload(session);
      retainedBackground -= 1;
      trimmed += 1;
    }
    if (trimmed > 0 && publishIfChanged) {
      publish();
    }
    return trimmed;
  }

  function retainedSessionCount(): number {
    let count = 0;
    for (const session of Object.values(internal.sessions)) {
      if (hasSessionPayload(session)) count += 1;
    }
    return count;
  }

  function activeSession(): RepoSession | undefined {
    const id = internal.workspace.activeId;
    return id ? internal.sessions[id] : undefined;
  }

  function resolveTarget(target: MutationTarget): RepoSession | null {
    const session = internal.sessions[target.tabId];
    if (!session || !sameRepo(session.path, target.path, options)) return null;
    if (session.missing || session.trustRequired) return null;
    return session;
  }

  /**
   * Value equality for the small plain records a listing answers with
   * (`branchCounts`, `remoteBranchPagination`): numbers, strings, nulls and
   * records of those. Every read builds them afresh, so identity would call
   * an unchanged listing a change and republish the whole session.
   */
  function plainRecordsEqual(a: unknown, b: unknown): boolean {
    if (a === b) return true;
    if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
    if (Array.isArray(a) || Array.isArray(b)) return false;
    const left = a as Record<string, unknown>;
    const right = b as Record<string, unknown>;
    const keys = Object.keys(left);
    if (keys.length !== Object.keys(right).length) return false;
    return keys.every((key) => Object.hasOwn(right, key) && plainRecordsEqual(left[key], right[key]));
  }

  function patchIsNoop(session: RepoSession, patch: Partial<RepoSession>): boolean {
    for (const key of Object.keys(patch) as (keyof RepoSession)[]) {
      const incoming = patch[key];
      if (incoming === session[key]) continue;
      if (key === "branchCounts" || key === "remoteBranchPagination") {
        if (plainRecordsEqual(session[key], incoming)) continue;
        return false;
      }
      if (key === "watch") {
        if (watchStatesEqual(session.watch, incoming as unknown as WatchState)) continue;
        return false;
      }
      if (key === "operation") {
        if (
          operationStatesEqual(session.operation, incoming as unknown as OperationState)
        ) {
          continue;
        }
        return false;
      }
      if (
        Array.isArray(incoming) &&
        Array.isArray(session[key]) &&
        shallowRecordListEqual(
          session[key] as unknown as Record<string, unknown>[],
          incoming as unknown as Record<string, unknown>[],
        )
      ) {
        continue;
      }
      return false;
    }
    return true;
  }

  function applyToSession(
    id: string,
    generation: number,
    patchOrFn: Partial<RepoSession> | ((current: RepoSession) => Partial<RepoSession>),
  ) {
    const session = internal.sessions[id];
    if (!session || session.generation !== generation) return false;
    const patch = typeof patchOrFn === "function" ? patchOrFn(session) : patchOrFn;
    if (patchIsNoop(session, patch)) return false;
    const nextSession = { ...session, ...patch };
    putSession(nextSession);
    if (hasSessionPayload(nextSession)) {
      trimSessions();
    }
    publish();
    return true;
  }

  function bumped(session: RepoSession): RepoSession {
    return {
      ...session,
      generation: session.generation + 1,
      // A drain still running for the old generation hands its work to the new
      // one when it stops (`fetchBranchStats`), and that call decides when the
      // numbers are complete. Clearing the flag here would show partial stats
      // as finished until then.
      statsPending: statsInflight.has(session.id) ? session.statsPending : false,
    };
  }

  function syncFilterFromSession(session: RepoSession | undefined) {
    syncingFilter = true;
    try {
      if (!session) {
        filters.clear();
        return;
      }
      filters.setSearch(session.searchQuery);
      filters.selectBranch(session.selectedBranch);
    } finally {
      syncingFilter = false;
    }
  }

  function revealGraph(session: RepoSession | undefined) {
    if (!session) {
      graph.showRepo(null);
      return;
    }
    graph.showRepo(session.path);
  }

  filters.subscribe((value) => {
    if (syncingFilter) return;
    const session = activeSession();
    if (!session) return;
    if (
      session.searchQuery === value.searchQuery &&
      session.selectedBranch === value.selectedBranch
    ) {
      return;
    }
    putSession({
      ...session,
      searchQuery: value.searchQuery,
      selectedBranch: value.selectedBranch,
    });
    publish();
  });

  function setError(error: string | null): void {
    if (error) mirrorUserFacingError("repo", error);
    const session = activeSession();
    if (
      internal.workspaceError === error &&
      (session === undefined || session.error === error)
    ) {
      return;
    }
    if (session) {
      putSession({ ...session, error });
    }
    internal = { ...internal, workspaceError: error };
    publish();
  }

  const hydration = createHydrationController({
    invoke: invokeFn,
    sessionById: (id) => internal.sessions[id],
    applyToSession,
    sessionBook,
    onContentRevision: (path, revision) => {
      contentRevisions.update((revisions) => ({
        ...Object.fromEntries(
          Object.values(internal.sessions)
            .filter((session) => revisions[session.path] !== undefined)
            .map((session) => [session.path, revisions[session.path]]),
        ),
        [path]: revision,
      }));
    },
  });

  async function refresh(repoPath?: string, facet: HydrationFacet = "all") {
    const session = repoPath
      ? Object.values(internal.sessions).find((item) => sameRepo(item.path, repoPath, options))
      : activeSession();
    if (!session || session.trustRequired) return;
    const generation = session.generation;
    applyToSession(session.id, generation, {
      isLoading: !session.hasHydrated,
    });
    await hydration.hydrate(session.id, session.path, generation, facet);
    const latest = internal.sessions[session.id];
    if (
      latest &&
      internal.workspace.activeId === session.id &&
      (facet === "all" || facet === "branches")
    ) {
      void graph.loadGraph(latest.path, latest.searchQuery, latest.selectedBranch);
    }
  }

  let mutationRunner!: ReturnType<typeof createMutationRunner>;

  const watchCoordinator = createWatchCoordinator({
    invoke: invokeFn,
    options,
    sessionBook,
    sessionById: (id) => internal.sessions[id],
    activeSession,
    findSessionByPath: (repoPath) =>
      Object.values(internal.sessions).find((item) => sameRepo(item.path, repoPath, options)),
    applyToSession,
    refresh,
    holdsPath: (path) => mutationRunner.holdsPath(path),
    watchScope: () => get(interfaceStore).watchScope,
  });

  // A changed watch scope applies to the live watches now, not at the next
  // 60 s re-assert. The first emission only records the starting scope.
  let appliedWatchScope: string | undefined;
  interfaceStore.subscribe(({ watchScope }) => {
    const changed = appliedWatchScope !== undefined && appliedWatchScope !== watchScope;
    appliedWatchScope = watchScope;
    if (changed) void watchCoordinator.reassertWatches();
  });

  const statusPoller = createStatusPoller({
    invoke: invokeFn,
    activeSession,
    sessionById: (id) => internal.sessions[id],
    applyToSession,
    snapshotRunOf: (id) => snapshotRuns.get(id),
    getPollRun: (id) => pollRuns.get(id),
    setPollRun: (id, run) => {
      pollRuns.set(id, run);
    },
    deletePollRun: (id) => {
      pollRuns.delete(id);
    },
    notePollApplied: (id) => {
      statusPollApplied.set(id, (statusPollApplied.get(id) ?? 0) + 1);
    },
    acquireWatch: watchCoordinator.acquireWatch,
    hydrate: (id, path, generation) => hydration.hydrate(id, path, generation),
    decideCadence,
    isBackground: readBackgroundDocument,
  });

  function ensureStatusPoll() {
    statusPoller.ensure();
  }

  function stopStatusPoll() {
    statusPoller.stop();
  }

  async function runStatusPoll() {
    await statusPoller.run();
  }
  // Retain the lifecycle wrapper name pinned by repoStore.lifecycle.test.ts.
  void runStatusPoll;

  // For the life of the store, not only while the poll runs. `pagehide` is
  // fired at window; this binds through the shared flush registry.
  flushOnPageHide(() => flushPersist(true));

  const tabActions = createTabActions({
    invoke: invokeFn,
    storage,
    options,
    graph,
    terminals,
    projection,
    sessionBook,
    commitDrafts,
    watchCoordinator,
    hydration,
    statusPoller: {
      ensure: ensureStatusPoll,
      stop: stopStatusPoll,
      rearm: () => statusPoller.rearm(),
      resetDuration: () => statusPoller.resetDuration(),
    },
    getInternal: () => internal,
    setWorkspaceError: (workspaceError) => {
      internal = { ...internal, workspaceError };
    },
    setSessions: (sessions) => {
      internal = { ...internal, sessions };
      for (const id of [...sessionRecency]) {
        if (!sessions[id]) sessionRecency.delete(id);
      }
      for (const id of Object.keys(sessions)) {
        if (!sessionRecency.has(id)) sessionRecency.add(id);
      }
    },
    replaceWorkspace,
    putSession,
    activeSession,
    applyToSession,
    bumped,
    resolveTarget,
    syncFilterFromSession,
    revealGraph,
    publish,
    holdPublish,
    commitEdit,
    flushPersist,
    suspendPersist: () => {
      persistSuspended += 1;
      let resumed = false;
      return () => {
        if (resumed) return;
        resumed = true;
        persistSuspended -= 1;
        flushPersist(true);
      };
    },
    resetLoadedWorkspace: (epoch) => {
      workspaceEpoch = epoch;
      droppedPaths = [];
    },
    getOpenEpoch: () => openEpoch,
    bumpOpenEpoch: () => ++openEpoch,
    setError,
    touchSession,
    trimSessions: () => {
      trimSessions();
    },
    reloadSelectedDiff: () => viewNav.reloadSelectedDiff(),
  });

  const viewNav = createViewNavigation({
    invoke: invokeFn,
    options,
    activeSession,
    applyToSession,
    getOpenEpoch: () => openEpoch,
    bumpOpenEpoch: () => ++openEpoch,
    openRepo: tabActions.openRepo,
    flushPersist,
    commitDrafts,
  });

  mutationRunner = createMutationRunner({
    activeSession,
    sessionById: (id) => internal.sessions[id],
    activeId: () => internal.workspace.activeId,
    resolveTarget,
    applyToSession,
    refresh,
    selectFileDiff: viewNav.selectFileDiff,
    markEchoSuccess: (path) => {
      statusPoller.resetBackoff();
      watchCoordinator.markEchoSuccess(path);
    },
    replayDroppedEchoes: watchCoordinator.replayDroppedEchoes,
    requestTrust: (path) => requestRepositoryTrust(path, "Trust Repository", invokeFn),
  });

  const { beginMutation, runMutating } = mutationRunner;

  /** The secret scan refused the push: the one failure "Push anyway" answers. */
  const secretScanRefused = (err: unknown) => ipcErrorKind(err) === "secret_scan_blocked";

  /** A plain push was rejected by the remote as non-fast-forward. */
  const pushNonFastForward = (err: unknown) =>
    ipcErrorKind(err) === "push_rejected_non_fast_forward";

  /**
   * A push the secret scan refused, offered once more past the scan. The
   * toast carries the refusal (shape, commit, path and line, never a value);
   * its "Push anyway" button is the only caller of `again`, which sends the
   * refusal's `overrideApproval` to the repository that was refused, not
   * whichever tab is active by then. No member takes the override from a
   * caller, so no other path can send it.
   */
  function offerPushPastSecretScan(
    outcome: MutationOutcome,
    again: (approval: SecretOverrideApproval) => Promise<MutationOutcome>,
  ): MutationOutcome {
    if (outcome.ok || !secretScanRefused(outcome.cause)) return outcome;
    const approval = readSecretOverrideApproval(outcome.cause);
    // Sticky (duration 0): an action toast otherwise expires, and this one is
    // the only place the refusal's findings are shown.
    toastStore.error(
      outcome.error ?? "Push blocked by the secret scan.",
      approval ? { label: "Push anyway", onClick: async () => (await again(approval)).ok } : undefined,
      0,
    );
    return { ...outcome, surfaced: true };
  }

  function repoFacts(): RepoFacts[] {
    return collectRepoFacts(internal.workspace.tabs, internal.sessions);
  }

  let autoFetchPrefs: AutoFetchPrefs = loadAutoFetchPrefs();

  async function autoFetchRepo(path: string): Promise<AutoFetchOutcome> {
    if (mutationRunner.hasActiveGroup(path, "fetch")) {
      return { status: "skipped", reason: "fetch already in progress" };
    }
    const result = await invokeFn<unknown>("cmd_auto_fetch", { repoPath: path });
    recordPolicyVerdict(result, path);
    const outcome = parseAutoFetchOutcome(mutationOutput(result));
    if (outcome.status === "fetched") {
      watchCoordinator.markEchoSuccess(path);
      invalidateGitHubContext(path, undefined, { reason: "fetch" });
      const session = activeSession();
      if (session?.path === path) await refresh(path);
    }
    return outcome;
  }

  function wipInputs(): RepoWipInput[] {
    return repoFacts().map(toWipInput);
  }

  async function runStageBatch(kind: IndexAction): Promise<MutationOutcome> {
    const session = activeSession();
    if (!session) return { ok: false, error: "No active repository" };
    const files = session.statuses.filter((file) =>
      kind === "unstage" ? file.is_staged : hasUnstagedChanges(file),
    );
    if (files.length === 0) return { ok: true };
    if (kind === "stage" && files.some((file) => file.is_conflicted)) {
      return {
        ok: false,
        error: "Resolve conflicts before staging all files. Stage each resolved file explicitly.",
      };
    }
    const filePaths = indexSelectionPaths(files, kind);
    const finishActivity = beginMutation(session.path, `${kind}-all`);
    try {
      const outcome = await runMutating(
        `${kind}-all`,
        `${filePaths.length} paths`,
        (path) => invokeFn("cmd_change_index", { repoPath: path, filePaths, action: kind }),
        { session, trackActivity: false, ...WORKTREE_ONLY },
      );
      if (!outcome.ok) {
        await refresh(session.path, "status");
        applyToSession(session.id, session.generation, {
          error: outcome.error ?? "Index update failed",
        });
      }
      return outcome;
    } finally {
      finishActivity();
    }
  }

  const currentPathStore = derived({ subscribe }, (state) => state.currentPath);
  const activeActionGroups = derived(
    [currentPathStore, mutationRunner.mutationActivity],
    ([$currentPath, $activity]): ReadonlySet<MutationActionGroup> => {
      const groups = new Set<MutationActionGroup>();
      if (!$currentPath) return groups;
      const kinds = $activity[$currentPath];
      if (!kinds) return groups;
      for (const kind of kinds) {
        const group = actionGroupForKind(kind);
        if (group) groups.add(group);
      }
      return groups;
    },
  );

  const store = {
    subscribe,
    currentPath: currentPathStore,
    statuses: field((state) => state.statuses),
    branches: field((state) => state.branches),
    tags: field((state) => state.tags),
    openTabs: field((state) => state.openTabs),
    currentBranch: field((state) => state.currentBranch),
    watch: field((state) => state.watch),
    operation: field((state) => state.operation),
    statusUnavailableSince: field((state) => state.statusUnavailableSince),
    isLoading: field((state) => state.isLoading),
    conflictedCount: field((state) => state.conflictedCount),
    stagedCount: field((state) => state.stagedCount),
    commitDraft: commitDrafts,
    mutationActivity: mutationRunner.mutationActivity,
    activeActionGroups,
    captureTarget: (): MutationTarget | null => {
      const session = activeSession();
      return session ? { tabId: session.id, path: session.path } : null;
    },
    targetIsActive: (target: MutationTarget | null): boolean => {
      const session = activeSession();
      return Boolean(target && session && resolveTarget(target) === session);
    },
    contentRevisions: { subscribe: contentRevisions.subscribe },
    setError,
    trustRepo: (path: string) => requestRepositoryTrust(path, "Trust Repository", invokeFn),
    retainedSessionRecords: (): number => sessionBook.size(),
    /** How many repository sessions currently hold hydrated snapshots or diffs. */
    retainedSessions: (): number => retainedSessionCount(),
    /** How many repository sessions may keep their heavy payloads warm at once. */
    sessionCacheLimit: (): number => sessionCacheLimit,
    /**
     * Changes how many repository sessions keep their heavy payloads warm
     * (floored, at least one; non-finite values are ignored). Shrinking the
     * limit trims the least recently used background sessions immediately,
     * never touching the active tab.
     */
    setSessionCacheLimit: (next: number): void => {
      if (!Number.isFinite(next)) return;
      sessionCacheLimit = Math.max(1, Math.floor(next));
      trimSessions(true);
    },
    /**
     * Clears heavy payloads (`selectedDiff`, `statuses`, `branches`, `tags`,
     * `stashEntries`) across every open session — including the active tab —
     * during deep idle shedding while preserving lightweight UI and selection
     * state so waking reloads cleanly. A session whose path is held by an
     * in-flight Git mutation keeps its payload, so the mutation's own refresh
     * is not raced by a shed (and a later rehydrate) mid-operation.
     */
    shedAllPayloads: (): number => {
      const active = activeSession();
      if (!active || !mutationRunner.holdsPath(active.path)) {
        viewNav.supersedeDiffSelection();
      }
      let shed = 0;
      for (const [id, session] of Object.entries(internal.sessions)) {
        if (!hasSessionPayload(session)) continue;
        if (mutationRunner.holdsPath(session.path)) continue;
        hydration.cancelStatus(id);
        sessionBook.hydratedAt.delete(id);
        sessionBook.statsDrained.delete(id);
        internal.sessions[id] = clearSessionPayload(session);
        shed += 1;
      }
      if (shed > 0) {
        publish();
      }
      return shed;
    },
    /**
     * Rehydrates the active repository session after deep idle shedding and
     * asynchronously reloads its selected diff when a target is preserved.
     */
    rehydrateActive: async (): Promise<void> => {
      const session = activeSession();
      if (!session || session.trustRequired || session.missing) return;
      const generation = session.generation;
      applyToSession(session.id, generation, {
        isLoading: !session.hasHydrated,
        error: null,
      });
      await hydration.hydrate(session.id, session.path, generation, "all");
      const live = internal.sessions[session.id];
      if (
        live &&
        internal.workspace.activeId === session.id &&
        live.generation === generation &&
        !live.error &&
        !live.trustRequired &&
        live.selectedDiff === null
      ) {
        await viewNav.reloadSelectedDiff();
      }
    },
    ...tabActions,
    refresh,
    hydrateFacet: async (repoPath?: string, facet: HydrationFacet = "all") =>
      refresh(repoPath, facet),
    loadFileStatusFacet: hydration.loadFileStatusFacet,
    loadBranchGraphFacet: hydration.loadBranchGraphFacet,
    loadMetadataFacet: hydration.loadMetadataFacet,
    onPolledChange: statusPoller.onPolledChange,
    handleRepoChanged: async (changedPath?: string | null, change?: RepoChange | null) => {
      statusPoller.resetBackoff();
      await watchCoordinator.handleRepoChanged(changedPath, change);
    },
    handleWatchEnded: watchCoordinator.handleWatchEnded,
    markRepoGone: watchCoordinator.markRepoGone,
    flushPersistedWorkspace: () => {
      flushPersist(true);
    },
    ...viewNav,
    stageFile: async (filePath: string) =>
      runMutating(
        "stage",
        filePath,
        (path) => invokeFn("cmd_stage_file", { repoPath: path, filePath }),
        WORKTREE_ONLY,
      ),
    unstageFile: async (filePath: string) => {
      const session = activeSession();
      if (!session) return { ok: false, error: "No active repository" };
      const file = session.statuses.find(
        (entry) => entry.path === filePath && entry.is_staged,
      );
      const filePaths = file ? indexSelectionPaths([file], "unstage") : [filePath];
      return runMutating(
        "unstage",
        filePath,
        (path) =>
          filePaths.length > 1
            ? invokeFn("cmd_change_index", { repoPath: path, filePaths, action: "unstage" })
            : invokeFn("cmd_unstage_file", { repoPath: path, filePath }),
        { session, ...WORKTREE_ONLY },
      );
    },
    stageSelectivePatch: async (filePatch: FilePatch, isStaging: boolean = true) => {
      if (isStaging) {
        return runMutating(
          "stage-patch",
          filePatch.new_path,
          (path) => invokeFn("cmd_stage_selective_patch", { repoPath: path, filePatch }),
          WORKTREE_ONLY,
        );
      } else {
        return runMutating(
          "unstage-patch",
          filePatch.new_path,
          (path) => invokeFn("cmd_unstage_selective_patch", { repoPath: path, filePatch }),
          WORKTREE_ONLY,
        );
      }
    },
    discardSelectivePatch: async (filePatch: FilePatch, target?: MutationTarget | null) =>
      runMutating(
        "discard-patch",
        filePatch.new_path !== "/dev/null" ? filePatch.new_path : filePatch.old_path,
        (path) => invokeFn("cmd_discard_selective_patch", { repoPath: path, filePatch }),
        { target, ...WORKTREE_ONLY },
      ),
    stageAll: () => runStageBatch("stage"),
    unstageAll: () => runStageBatch("unstage"),
    discardChanges: async (filePath: string, target?: MutationTarget | null) =>
      runMutating(
        "discard",
        filePath,
        (path) => invokeFn("cmd_discard_changes", { repoPath: path, filePath }),
        { target, ...WORKTREE_ONLY },
      ),
    /**
     * The same index and worktree mutations for a checkout named by path
     * rather than by tab. A Mavi thread's worktree is usually not the open
     * repository, so these carry an explicit `repoPath`; they still pass
     * through `runMutating`, which queues them behind other writes to that
     * path, asks for trust on a refusal and files the policy verdict and the
     * action with the harness store. A direct `invoke` from the view did
     * none of that.
     */
    stageFileAt: async (repoPath: string, filePath: string) =>
      runMutating(
        "stage",
        filePath,
        (path) => invokeFn("cmd_stage_file", { repoPath: path, filePath }),
        { repoPath, ...WORKTREE_ONLY },
      ),
    unstageFileAt: async (repoPath: string, filePath: string) =>
      runMutating(
        "unstage",
        filePath,
        (path) => invokeFn("cmd_unstage_file", { repoPath: path, filePath }),
        { repoPath, ...WORKTREE_ONLY },
      ),
    discardChangesAt: async (repoPath: string, filePath: string) =>
      runMutating(
        "discard",
        filePath,
        (path) => invokeFn("cmd_discard_changes", { repoPath: path, filePath }),
        { repoPath, ...WORKTREE_ONLY },
      ),
    commitAt: async (repoPath: string, message: string) =>
      runMutating(
        "commit",
        message.split("\n")[0].slice(0, 80),
        (path) => invokeFn("cmd_commit", { repoPath: path, message, amend: false }),
        { repoPath, singleFlightGroup: "commit" },
      ),
    /**
     * Reads the active repository's commit-signing configuration without
     * invoking a signing program. Falls back to signing off on failure so the
     * composer never surfaces a config-read error for unset settings.
     */
    getCommitSigningConfig: async (repoPath?: string): Promise<CommitSigningConfig | null> => {
      const path = repoPath ?? projected.currentPath;
      if (!path) return null;
      try {
        return await invokeFn<CommitSigningConfig>("cmd_get_commit_signing_config", {
          repoPath: path,
        });
      } catch {
        return { gpg_sign: false, format: "openpgp", signing_key: null };
      }
    },
    // `overrideApproval` is extracted from a `secret_scan_blocked` refusal and
    // sent only by the person's "Commit anyway" button; nothing else passes it.
    commit: async (
      message: string,
      amend: boolean = false,
      overrideApproval?: SecretOverrideApproval,
      commitOptions?: CommitOptions,
    ) =>
      runMutating(
        "commit",
        message.split("\n")[0].slice(0, 80),
        (path) =>
          invokeFn("cmd_commit", {
            repoPath: path,
            message,
            amend,
            ...(overrideApproval ? { overrideApproval } : {}),
            options: commitOptions,
          }),
        { singleFlightGroup: "commit" },
      ),
    quickCommit: async (
      message: string,
      overrideApproval?: SecretOverrideApproval,
      commitOptions?: CommitOptions,
    ) =>
      runMutating(
        "commit",
        message.split("\n")[0].slice(0, 80),
        (path) =>
          invokeFn("cmd_quick_commit", {
            repoPath: path,
            message,
            ...(overrideApproval ? { overrideApproval } : {}),
            options: commitOptions,
          }),
        { singleFlightGroup: "commit" },
      ),
    checkoutBranch: async (branchName: string) =>
      runMutating("checkout", branchName, (path) =>
        invokeFn("cmd_checkout_branch", { repoPath: path, branchName }),
      ),
    checkoutDetached: async (revision: string) =>
      runMutating("checkout", revision, (path) =>
        invokeFn("cmd_checkout_detached", { repoPath: path, revision }),
      ),
    createBranch: async (
      branchName: string,
      startPoint?: string,
      target?: MutationTarget | null,
    ) =>
      runMutating(
        "branch",
        branchName,
        (path) => invokeFn("cmd_create_branch", { repoPath: path, branchName, startPoint }),
        { target, facet: "branches" },
      ),
    renameBranch: async (
      oldName: string,
      newName: string,
      target?: MutationTarget | null,
    ) =>
      runMutating(
        "branch-rename",
        `${oldName} → ${newName}`,
        (path) => invokeFn("cmd_rename_branch", { repoPath: path, oldName, newName }),
        { target, facet: "branches" },
      ),
    deleteBranch: async (
      branchName: string,
      force: boolean = false,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating(
        force ? "branch-delete-force" : "branch-delete",
        branchName,
        (path) => invokeFn("cmd_delete_branch", { repoPath: path, branchName, force }),
        { target, facet: "branches", expected: handled ? () => true : undefined },
      ),
    stashAction: async (action: StashAction, entry: StashEntry) =>
      runMutating(`stash-${action}`, entry.selector, (path) =>
        invokeFn("cmd_stash_action", {
          repoPath: path,
          action,
          index: entry.index,
          expectedOid: entry.oid,
        }),
      ),
    stashShow: async (oid: string): Promise<DiffPayload> => {
      const session = activeSession();
      if (!session) throw new Error("No repository is open.");
      return invokeFn<DiffPayload>("cmd_stash_show", { repoPath: session.path, oid });
    },
    cherryPick: async (
      commits: string[],
      noCommit = false,
      mainline?: number,
      repository?: MutationTarget | null,
    ) =>
      runMutating(
        "cherry-pick",
        commits.join(", "),
        (path) =>
          invokeFn("cmd_cherry_pick", {
            repoPath: path,
            commits,
            noCommit,
            ...(mainline !== undefined ? { mainline } : {}),
          }),
        { target: repository },
      ),
    revertCommits: async (
      commits: string[],
      noCommit = false,
      mainline?: number,
      repository?: MutationTarget | null,
    ) =>
      runMutating(
        "revert",
        commits.join(", "),
        (path) =>
          invokeFn("cmd_revert", {
            repoPath: path,
            commits,
            noCommit,
            ...(mainline !== undefined ? { mainline } : {}),
          }),
        { target: repository },
      ),
    resetTo: async (
      mode: ResetMode,
      target: string,
      repository?: MutationTarget | null,
    ) =>
      runMutating(
        `reset-${mode}`,
        target,
        (path) => invokeFn("cmd_reset", { repoPath: path, mode, target }),
        { target: repository },
      ),
    listRemotes: async (): Promise<{ remotes: RemoteInfo[]; truncated: boolean }> => {
      const session = activeSession();
      if (!session) return { remotes: [], truncated: false };
      const raw = await invokeFn<unknown>("cmd_list_remotes", { repoPath: session.path });
      const parsed = parseRemoteList(raw);
      if (parsed.failed) {
        throw new Error("The remote list was not readable.");
      }
      return { remotes: parsed.remotes, truncated: parsed.truncated };
    },
    remoteChange: async (change: RemoteChange) =>
      runMutating(`remote-${change.kind}`, change.name, (path) =>
        invokeFn("cmd_remote_change", { repoPath: path, change }),
      ),
    listSubmodules: async (): Promise<{
      submodules: SubmoduleInfo[];
      truncated: boolean;
    }> => {
      const session = activeSession();
      if (!session) return { submodules: [], truncated: false };
      const raw = await invokeFn<unknown>("cmd_list_submodules", {
        repoPath: session.path,
      });
      const parsed = parseSubmoduleList(raw);
      if (parsed.failed) {
        throw new Error("The submodule list was not readable.");
      }
      return { submodules: parsed.submodules, truncated: parsed.truncated };
    },
    submoduleChange: async (change: SubmoduleChange) =>
      runMutating(
        `submodule-${change.kind}`,
        ("path" in change && change.path) || "all submodules",
        (path) => invokeFn("cmd_submodule_change", { repoPath: path, change }),
      ),
    createTag: async (
      tagName: string,
      commitId?: string,
      message?: string,
      target?: MutationTarget | null,
    ) =>
      runMutating(
        "tag",
        tagName,
        (path) =>
          invokeFn("cmd_create_tag", {
            repoPath: path,
            tagName,
            commitId: commitId ?? null,
            message: message ?? null,
          }),
        { target },
      ),
    deleteTag: async (tagName: string, target?: MutationTarget | null) =>
      runMutating(
        "tag-delete",
        tagName,
        (path) => invokeFn("cmd_delete_tag", { repoPath: path, tagName }),
        { target },
      ),
    createFile: async (
      filePath: string,
      target?: MutationTarget | null,
      repoPath?: string | null,
    ) =>
      runMutating(
        "create",
        filePath,
        (path) => invokeFn("cmd_create_file", { repoPath: path, filePath }),
        {
          ...(repoPath ? { repoPath } : { target }),
          expected: (err) => {
            const refusal = readFileWriteError(err);
            return refusal?.code === "already_exists" && refusal.path === filePath;
          },
        },
      ),
    createDir: async (
      dirPath: string,
      target?: MutationTarget | null,
      repoPath?: string | null,
    ) =>
      runMutating(
        "create-dir",
        dirPath,
        (path) => invokeFn("cmd_create_dir", { repoPath: path, dirPath }),
        {
          ...(repoPath ? { repoPath } : { target }),
          expected: (err) => {
            const refusal = readFileWriteError(err);
            return refusal?.code === "already_exists" && refusal.path === dirPath;
          },
        },
      ),
    movePath: async (
      from: string,
      to: string,
      target?: MutationTarget | null,
      repoPath?: string | null,
    ) =>
      runMutating(
        "move",
        `${from} → ${to}`,
        (path) => invokeFn("cmd_move_path", { repoPath: path, from, to }),
        repoPath ? { repoPath } : { target },
      ),
    deletePath: async (
      filePath: string,
      target?: MutationTarget | null,
      repoPath?: string | null,
    ) =>
      runMutating<DeleteOutcome>(
        "delete",
        filePath,
        (path) => invokeFn("cmd_delete_path", { repoPath: path, path: filePath }),
        repoPath ? { repoPath } : { target },
      ),
    pruneWorktrees: async (target?: MutationTarget | null) =>
      runMutating(
        "worktree-prune",
        "stale worktree metadata",
        (path) => invokeFn("cmd_prune_worktree", { repoPath: path }),
        { target },
      ),
    worktreeCowSync: async (
      worktreePath: string,
      target?: MutationTarget | null,
    ) =>
      runMutating(
        "worktree-cow-sync",
        worktreePath,
        (path) =>
          invokeFn("cmd_worktree_cow_sync", { repoPath: path, targetPath: worktreePath }),
        { target },
      ),
    addWorktree: async (
      request: {
        targetPath: string;
        newBranch: string | null;
        startPoint: string | null;
        detach: boolean;
        cowCaches: boolean;
        runHooks: boolean;
        seedDevmap?: boolean;
        zeroCopyDevmap?: boolean;
        sparsePaths?: string[] | null;
        forkFrom?: string | null;
      },
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating<WorktreeCreated>(
        "worktree",
        request.newBranch ? `${request.newBranch} → ${request.targetPath}` : request.targetPath,
        (path) =>
          invokeFn("cmd_add_worktree", {
            repoPath: path,
            targetPath: request.targetPath,
            newBranch: request.newBranch,
            startPoint: request.startPoint,
            detach: request.detach,
            cowCaches: request.cowCaches,
            runHooks: request.runHooks,
            ...(request.seedDevmap !== undefined ? { seedDevmap: request.seedDevmap } : {}),
            ...(request.zeroCopyDevmap !== undefined
              ? { zeroCopyDevmap: request.zeroCopyDevmap }
              : {}),
            ...(request.sparsePaths !== undefined ? { sparsePaths: request.sparsePaths } : {}),
            ...(request.forkFrom !== undefined ? { forkFrom: request.forkFrom } : {}),
          }),
        { target, expected: handled ? () => true : undefined },
      ),
    removeWorktree: async (
      targetPath: string,
      force: boolean,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating<WorktreeRemoval>(
        "worktree-remove",
        targetPath,
        (path) => invokeFn("cmd_remove_worktree", { repoPath: path, targetPath, force }),
        { target, expected: handled ? () => true : undefined },
      ),
    lockWorktree: async (
      targetPath: string,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating(
        "worktree-lock",
        targetPath,
        (path) =>
          invokeFn("cmd_lock_worktree", { repoPath: path, targetPath, reason: null }),
        { target, expected: handled ? () => true : undefined },
      ),
    unlockWorktree: async (
      targetPath: string,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating(
        "worktree-unlock",
        targetPath,
        (path) => invokeFn("cmd_unlock_worktree", { repoPath: path, targetPath }),
        { target, expected: handled ? () => true : undefined },
      ),
    worktreeMergeTeardown: async (
      request: {
        worktreePath: string;
        targetBranch: string | null;
        squash: boolean;
        expectedTip: string;
        requireWriteTree?: boolean;
        taskId?: string;
      },
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating<MergeTeardownResult>(
        "worktree-merge",
        `${request.worktreePath} merge-teardown`,
        (path) =>
          invokeFn("cmd_worktree_merge_teardown", {
            repoPath: path,
            worktreePath: request.worktreePath,
            targetBranch: request.targetBranch,
            squash: request.squash,
            expectedTip: request.expectedTip,
            requireWriteTree: request.requireWriteTree === true,
            ...(request.taskId ? { taskId: request.taskId } : {}),
          }),
        { target, expected: handled ? () => true : undefined },
      ),
    deadbranchClean: async (
      branches: string[],
      force: boolean,
      createBackup: boolean,
      target?: MutationTarget | null,
    ) =>
      runMutating<DeadbranchCleanResult>(
        "deadbranch-clean",
        `${branches.length} branches`,
        (path) =>
          invokeFn("cmd_deadbranch_clean", {
            repoPath: path,
            branches,
            force,
            createBackup,
          }),
        { target },
      ),
    deadbranchRestore: async (backupPath: string, target?: MutationTarget | null) =>
      runMutating<DeadbranchRestoreResult>(
        "deadbranch-restore",
        backupPath,
        (path) =>
          invokeFn("cmd_deadbranch_restore", {
            repoPath: path,
            backupPath,
            branches: null,
          }),
        { target },
      ),
    workspaceWip: (): WorkspaceWip => summarizeWorkspace(wipInputs()),
    repoFacts: (): RepoFacts[] => repoFacts(),
    runAcrossOpenRepos: async (
      kind: "fetch" | "pull",
      runOptions: RunOptions & { only?: readonly string[] } = {},
    ): Promise<BulkRunReport> => {
      const byPath = new Map(wipInputs().map((input) => [input.path, input]));
      const restrict = runOptions.only ? new Set(runOptions.only) : null;
      const targets: RepoTarget[] = internal.workspace.tabs
        .filter((tab) => restrict === null || restrict.has(tab.path))
        .map((tab) => ({
          path: tab.path,
          label: byPath.get(tab.path)?.label ?? displayName(tab.path),
        }));
      const tabIds = new Map(internal.workspace.tabs.map((tab) => [tab.path, tab.id]));
      const endSweep = beginMutation("", `${kind}-all`);
      try {
        const report = await runAcrossRepos(
          targets,
          async (target) => {
            const input = byPath.get(target.path);
            const skip = input ? bulkSkipReason(input) : "Repository is no longer open.";
            if (skip) return { skip };
            const tabId = tabIds.get(target.path);
            const mutationTarget = tabId ? { tabId, path: target.path } : null;
            if (!mutationTarget || !resolveTarget(mutationTarget)) {
              return { skip: "Repository is no longer open, or is unavailable." };
            }
            const outcome = await runMutating(
              kind,
              target.label,
              (path) =>
                kind === "fetch"
                  ? invokeFn("cmd_fetch", { repoPath: path })
                  : invokeFn("cmd_pull", { repoPath: path }),
              { target: mutationTarget, skipRefresh: true },
            );
            if (!outcome.ok) throw new Error(outcome.error ?? `${kind} failed`);
          },
          runOptions,
        );
        const succeeded = report.results.filter((result) => result.status === "ok");
        for (const result of succeeded) {
          invalidateGitHubContext(result.path, undefined, { reason: kind });
        }
        await mapItems(
          succeeded,
          DEFAULT_FAN_OUT,
          (result) => refresh(result.path),
        );
        return report;
      } finally {
        endSweep();
      }
    },
    operationAction: async (action: OperationAction) =>
      runMutating(`operation-${action}`, action, (path) =>
        invokeFn("cmd_repo_operation_action", { repoPath: path, action }),
      ),
    rebasePlanCommits: async (ontoCommit: string): Promise<RebasePlanRange | null> => {
      const session = activeSession();
      if (!session) return null;
      return invokeFn<RebasePlanRange>("cmd_rebase_plan_commits", {
        repoPath: session.path,
        ontoCommit,
      });
    },
    rebaseInteractive: (ontoCommit: string, steps: RebaseStep[]) =>
      runMutating<RebaseOutcome>(
        "rebase",
        ontoCommit,
        (path) => invokeFn("cmd_rebase_interactive", { repoPath: path, ontoCommit, steps }),
        { expected: (err) => ipcErrorKind(err) === "operation_cancelled" },
      ),
    cancelRebase: async (repoPath?: string): Promise<boolean> => {
      const path = repoPath ?? activeSession()?.path;
      if (!path) return false;
      const stopped = await invokeFn<unknown>("cmd_cancel_rebase", { repoPath: path });
      return stopped === true;
    },
    mergeBranch: async (branchName: string, mode: MergeMode = "default") =>
      runMutating(mode === "squash" ? "merge-squash" : "merge", branchName, (path) =>
        invokeFn("cmd_merge_branch", { repoPath: path, branchName, mode }),
      ),
    fetch: async (remote?: string, target?: MutationTarget | null) => {
      let syncedPath: string | null = null;
      const outcome = await runMutating(
        "fetch",
        remote ?? "origin",
        (path) => {
          syncedPath = path;
          return invokeFn("cmd_fetch", { repoPath: path, remote });
        },
        { target, singleFlightGroup: "fetch" },
      );
      if (outcome.ok && syncedPath) invalidateGitHubContext(syncedPath, undefined, { reason: "fetch" });
      return outcome;
    },
    pull: async (
      remote?: string,
      branch?: string,
      rebase?: boolean,
      target?: MutationTarget | null,
    ) => {
      let syncedPath: string | null = null;
      const outcome = await runMutating(
        rebase ? "pull-rebase" : "pull",
        [remote, branch].filter(Boolean).join(" ") || "upstream",
        (path) => {
          syncedPath = path;
          return invokeFn("cmd_pull", { repoPath: path, remote, branch, rebase });
        },
        { target, singleFlightGroup: "pull" },
      );
      if (outcome.ok && syncedPath) invalidateGitHubContext(syncedPath, undefined, { reason: "pull" });
      return outcome;
    },
    pullRebaseConfig: async (): Promise<string | null> => {
      const session = activeSession();
      if (!session) return null;
      const value = await invokeFn<unknown>("cmd_pull_rebase_config", {
        repoPath: session.path,
      });
      return typeof value === "string" ? value : null;
    },
    cancelHooks: async (): Promise<number> => {
      const session = activeSession();
      if (!session) return 0;
      const stopped = await invokeFn<unknown>("cmd_cancel_git_hooks", {
        repoPath: session.path,
      });
      return typeof stopped === "number" ? stopped : 0;
    },
    gitIdentity: async (): Promise<GitIdentity | null> => {
      const session = activeSession();
      if (!session) return null;
      return invokeFn<GitIdentity>("cmd_git_identity", { repoPath: session.path });
    },
    setGitIdentity: async (name: string, email: string, scope: IdentityScope) =>
      runMutating<GitIdentity>(
        "identity",
        scope === "global" ? "global identity" : "repository identity",
        (path) => invokeFn("cmd_set_git_identity", { repoPath: path, name, email, scope }),
        { skipRefresh: true },
      ),
    gitPreflight: async (): Promise<GitPreflight> =>
      parseGitPreflight(await invokeFn<unknown>("cmd_git_preflight", {})),
    autoFetchSetting: (path: string): AutoFetchSetting | null => autoFetchPrefs[path] ?? null,
    setAutoFetch: (path: string, setting: AutoFetchSetting) => {
      autoFetchPrefs = withAutoFetchSetting(autoFetchPrefs, path, setting);
      try {
        saveAutoFetchPrefs(autoFetchPrefs);
      } catch (error) {
        diagnostics.warn(
          "autoFetch",
          `couldn't save auto-fetch settings: ${formatErrorRaw(error)}`,
        );
      }
    },
    startAutoFetch: (): (() => void) => {
      const scheduler = createAutoFetchScheduler({
        prefs: () => autoFetchPrefs,
        now: () => Date.now(),
        candidates: () => {
          const byPath = new Map(wipInputs().map((input) => [input.path, input]));
          const activeId = internal.workspace.activeId;
          return internal.workspace.tabs.map((tab) => {
            const input = byPath.get(tab.path);
            return {
              path: tab.path,
              active: tab.id === activeId,
              skip: input ? bulkSkipReason(input) : "not loaded",
            };
          });
        },
        fetch: (path) => autoFetchRepo(path),
        onError: (path, error) =>
          diagnostics.warn(
            "autoFetch",
            `auto-fetch of ${path} failed: ${formatErrorRaw(error)}`,
          ),
      });
      return createAdaptiveTimer(() => void scheduler.tick(), AUTO_FETCH_TICK_MS);
    },
    push: async (
      remote?: string,
      branch?: string,
      force: boolean = false,
      target?: MutationTarget | null,
    ): Promise<MutationOutcome> => {
      const session = target === undefined ? activeSession() : undefined;
      const refused: MutationTarget | null =
        target !== undefined ? target : session ? { tabId: session.id, path: session.path } : null;
      let syncedPath: string | null = null;
      const run = (
        overrideApproval: SecretOverrideApproval | undefined,
        at: MutationTarget | null | undefined,
      ) =>
        runMutating(
          force ? "push-force" : "push",
          [remote, branch].filter(Boolean).join(" ") || "upstream",
          (path) => {
            syncedPath = path;
            return invokeFn("cmd_push", {
              repoPath: path,
              remote,
              branch,
              force,
              ...(overrideApproval ? { overrideApproval } : {}),
            });
          },
          {
            target: at,
            expected: (err) => secretScanRefused(err) || (!force && pushNonFastForward(err)),
            singleFlightGroup: "push",
          },
        );
      // Every attempt, including a "Push anyway" retry with the reviewed
      // approval, re-offers the secret-scan override on a fresh refusal and
      // the non-fast-forward recovery on a diverged remote.
      const attempt = async (
        overrideApproval: SecretOverrideApproval | undefined,
        at: MutationTarget | null | undefined,
      ): Promise<MutationOutcome> => {
        const outcome = offerPushPastSecretScan(await run(overrideApproval, at), (nextApproval) =>
          attempt(nextApproval, refused),
        );
        if (outcome.ok && syncedPath) invalidateGitHubContext(syncedPath, undefined, { reason: "push" });
        if (!force && !outcome.ok && pushNonFastForward(outcome.cause)) {
          const resolved = refused ? resolveTarget(refused) : session;
          const branchName = branch ?? resolved?.currentBranch;
          const remoteName = remote ?? "origin";
          const refLabel = branchName ? `${remoteName}/${branchName}` : remote ?? "upstream";
          // Launch non-blockingly so `await repoStore.push()` resolves immediately
          // instead of hanging callers while the user decides how to recover.
          void askChoice({
            title: "Push rejected (non-fast-forward)",
            message:
              `Remote ${refLabel} has diverged from your local branch. Pull and rebase your commits onto upstream, or safely overwrite remote history with --force-with-lease.\n\nUses --force-with-lease --force-if-includes to protect unseen remote commits.`,
            confirmLabel: "Pull & Rebase",
            alternateLabel: "Force Push with Lease",
            cancelLabel: "Cancel",
          }).then((choice) => {
            if (choice === "confirm") {
              void store.pull(remote, branch, true, refused);
            } else if (choice === "alternate") {
              void store.push(remote, branch, true, refused);
            }
          });
          return { ...outcome, surfaced: true };
        }
        return outcome;
      };
      return attempt(undefined, target);
    },
    reportIssue: async (
      title: string,
      body: string,
      labels: string[] = [],
      target?: { repoPath: string },
      remoteName?: string | null,
    ): Promise<MutationOutcome<string>> => {
      const create = (path: string) =>
        invokeFn("cmd_github_create_issue", {
          repoPath: path,
          title,
          body,
          labels,
          ...(remoteName ? { remoteName } : {}),
        });
      const label = title.slice(0, 80);
      if (!target) return runMutating<string>("issue-report", label, create);
      const path = target.repoPath.trim();
      if (!path) return { ok: false, error: "No repository checkout was given for the issue." };
      try {
        const result = await create(path);
        const policy = recordPolicyVerdict(result, path);
        harnessStore.recordAction({
          repoPath: path,
          kind: "issue-report",
          label,
          ok: true,
          verdict: policy ?? null,
        });
        const output = mutationOutput<string>(result);
        return output === undefined ? { ok: true, policy } : { ok: true, policy, output };
      } catch (err: unknown) {
        harnessStore.recordAction({ repoPath: path, kind: "issue-report", label, ok: false });
        return { ok: false, error: describeError(err, "repo") };
      }
    },
    // `overrideApproval` only from the release pane's "Publish anyway" button,
    // extracted from a `secret_scan_blocked` refusal of this tag's push.
    publishRelease: async (
      tag: string,
      message: string,
      overrideApproval?: SecretOverrideApproval,
    ) =>
      runMutating<ReleasePublishResult>("release-publish", tag, (path) =>
        invokeFn("cmd_publish_release", {
          repoPath: path,
          tag,
          message,
          ...(overrideApproval ? { overrideApproval } : {}),
        }),
      ),
    /**
     * Loads the next page (or all remaining pages when `all` is true) of tags
     * for the active repository, deduplicating by tag name if refs shifted
     * between fetches and discarding the result if the active session changed.
     */
    loadMoreTags: async (all: boolean = false): Promise<void> => {
      const session = activeSession();
      if (!session || session.tagsLoadingMore || !session.tagsTruncated) return;
      const { id, path, generation } = session;
      const offset = session.tags.length;
      if (!applyToSession(id, generation, { tagsLoadingMore: true })) return;
      try {
        const raw = await invokeFn<unknown>("cmd_list_tags", {
          repoPath: path,
          offset,
          limit: all ? 0 : TAG_PAGE_SIZE,
        });
        const parsed = parseTagList(raw);
        if (parsed.failed) {
          applyToSession(id, generation, { tagsLoadingMore: false });
          return;
        }
        applyToSession(id, generation, (current) => {
          const seen = new Set(current.tags.map((tag) => tag.name));
          const merged = [...current.tags];
          for (const tag of parsed.tags) {
            if (!seen.has(tag.name)) {
              seen.add(tag.name);
              merged.push(tag);
            }
          }
          return {
            tags: merged,
            tagsTruncated: parsed.truncated,
            tagsTotalCount: Math.max(parsed.total_count, merged.length),
            tagsLoadingMore: false,
            tagsFailed: false,
          };
        });
      } catch {
        applyToSession(id, generation, { tagsLoadingMore: false });
      }
    },
    stashSave: async (
      message?: string,
      stashOptions?: StashSaveOptions,
      target?: MutationTarget | null,
    ): Promise<MutationOutcome> => {
      const session =
        target === undefined ? activeSession() : (target && resolveTarget(target)) || undefined;
      if (!session) {
        return target === undefined
          ? { ok: false, error: "No repository is open." }
          : {
              ok: false,
              error: REPOSITORY_CHANGED,
              refused: true,
              surfaced: false,
            };
      }
      if (session.statuses.length === 0) {
        return {
          ok: false,
          error: "No local changes to stash.",
          surfaced: false,
        };
      }
      return runMutating(
        "stash",
        message ?? "",
        (path) =>
          invokeFn("cmd_stash_save", { repoPath: path, message, options: stashOptions }),
        target === undefined
          ? { session, singleFlightGroup: "stash" }
          : { target, singleFlightGroup: "stash" },
      );
    },
    stashPop: async (target?: MutationTarget | null) => {
      const session =
        target === undefined ? activeSession() : (target && resolveTarget(target)) || undefined;
      if (!session) {
        return target === undefined
          ? { ok: false as const, error: "No repository is open." }
          : {
              ok: false as const,
              error: REPOSITORY_CHANGED,
              refused: true,
              surfaced: false,
            };
      }
      if (session.stashFailed) {
        return {
          ok: false as const,
          error:
            "The stash list couldn't be read, so popping it would target the wrong entry.",
        };
      }
      const top = session.stashEntries[0];
      if (!top) return { ok: false as const, error: "Nothing is stashed." };
      return runMutating(
        "unstash",
        top.selector,
        (path) =>
          invokeFn("cmd_stash_action", {
            repoPath: path,
            action: "pop",
            index: top.index,
            expectedOid: top.oid,
          }),
        { target: { tabId: session.id, path: session.path } },
      );
    },
    loadMoreRemoteBranches: async (
      remote: string,
      pageSize: number = REMOTE_BRANCH_PAGE_SIZE,
    ): Promise<void> => {
      const session = activeSession();
      if (!session) return;
      const entry = session.remoteBranchPagination[remote];
      if (!entry || !entry.hasMore || entry.loadingMore) return;
      const { id, path, generation } = session;
      const offset = entry.nextOffset ?? entry.loadedCount;

      applyToSession(id, generation, (current) => {
        const prev = current.remoteBranchPagination[remote];
        if (!prev) return {};
        return {
          remoteBranchPagination: {
            ...current.remoteBranchPagination,
            [remote]: { ...prev, loadingMore: true, error: null },
          },
        };
      });

      try {
        const raw = await invokeFn<unknown>("cmd_list_branches", {
          repoPath: path,
          scope: "remote",
          remote,
          offset,
          limit: pageSize,
        });
        const page = parseBranchPage(raw);
        applyToSession(id, generation, (current) => {
          const mergedBranches = mergeBranchesByIdentity(current.branches, page.branches);
          const loadedForRemote = mergedBranches.filter(
            (b) => b.is_remote && (b.remote_name || "origin") === remote,
          ).length;
          const totalCount = Math.max(page.total, loadedForRemote);
          const hasMore = page.has_more && loadedForRemote < totalCount;
          const nextOffset = hasMore ? (page.next_offset ?? loadedForRemote) : null;
          const nextPagination: Record<string, RemoteBranchPagination> = {
            ...current.remoteBranchPagination,
            [remote]: {
              loadedCount: loadedForRemote,
              totalCount,
              hasMore,
              nextOffset,
              loadingMore: false,
              error: null,
            },
          };
          let nextCounts = current.branchCounts;
          if (nextCounts && nextCounts.remote_totals_by_remote[remote] !== totalCount) {
            const nextByRemote = {
              ...nextCounts.remote_totals_by_remote,
              [remote]: totalCount,
            };
            const remoteTotal = Object.values(nextByRemote).reduce((sum, n) => sum + n, 0);
            nextCounts = {
              ...nextCounts,
              remote_total: remoteTotal,
              remote_totals_by_remote: nextByRemote,
              ref_generation: page.ref_generation ?? nextCounts.ref_generation,
            };
          }
          return {
            branches: mergedBranches,
            branchCounts: nextCounts,
            remoteBranchPagination: nextPagination,
          };
        });
      } catch (err: unknown) {
        const message = describeError(err, "repo");
        applyToSession(id, generation, (current) => {
          const prev = current.remoteBranchPagination[remote];
          if (!prev) return {};
          return {
            remoteBranchPagination: {
              ...current.remoteBranchPagination,
              [remote]: { ...prev, loadingMore: false, error: message },
            },
          };
        });
      }
    },
    loadAllRemoteBranches: async (remote: string): Promise<void> => {
      const session = activeSession();
      if (!session) return;
      const entry = session.remoteBranchPagination[remote];
      if (!entry || !entry.hasMore || entry.loadingMore) return;
      const { id, path, generation } = session;
      const offset = entry.nextOffset ?? entry.loadedCount;

      applyToSession(id, generation, (current) => {
        const prev = current.remoteBranchPagination[remote];
        if (!prev) return {};
        return {
          remoteBranchPagination: {
            ...current.remoteBranchPagination,
            [remote]: { ...prev, loadingMore: true, error: null },
          },
        };
      });

      try {
        const raw = await invokeFn<unknown>("cmd_list_branches", {
          repoPath: path,
          scope: "remote",
          remote,
          offset,
        });
        const page = parseBranchPage(raw);
        applyToSession(id, generation, (current) => {
          const mergedBranches = mergeBranchesByIdentity(current.branches, page.branches);
          const loadedForRemote = mergedBranches.filter(
            (b) => b.is_remote && (b.remote_name || "origin") === remote,
          ).length;
          const totalCount = Math.max(page.total, loadedForRemote);
          const nextPagination: Record<string, RemoteBranchPagination> = {
            ...current.remoteBranchPagination,
            [remote]: {
              loadedCount: loadedForRemote,
              totalCount,
              hasMore: false,
              nextOffset: null,
              loadingMore: false,
              error: null,
            },
          };
          let nextCounts = current.branchCounts;
          if (nextCounts && nextCounts.remote_totals_by_remote[remote] !== totalCount) {
            const nextByRemote = {
              ...nextCounts.remote_totals_by_remote,
              [remote]: totalCount,
            };
            const remoteTotal = Object.values(nextByRemote).reduce((sum, n) => sum + n, 0);
            nextCounts = {
              ...nextCounts,
              remote_total: remoteTotal,
              remote_totals_by_remote: nextByRemote,
              ref_generation: page.ref_generation ?? nextCounts.ref_generation,
            };
          }
          return {
            branches: mergedBranches,
            branchCounts: nextCounts,
            remoteBranchPagination: nextPagination,
          };
        });
      } catch (err: unknown) {
        const message = describeError(err, "repo");
        applyToSession(id, generation, (current) => {
          const prev = current.remoteBranchPagination[remote];
          if (!prev) return {};
          return {
            remoteBranchPagination: {
              ...current.remoteBranchPagination,
              [remote]: { ...prev, loadingMore: false, error: message },
            },
          };
        });
      }
    },
    searchBranches: async (
      query: string,
      opts?: {
        repoPath?: string;
        scope?: "all" | "local" | "remote";
        remote?: string;
        limit?: number;
      },
    ): Promise<BranchPage> => {
      const path = opts?.repoPath ?? activeSession()?.path;
      if (!path) {
        return {
          branches: [],
          total: 0,
          has_more: false,
          next_offset: null,
          ref_generation: null,
        };
      }
      const raw = await invokeFn<unknown>("cmd_list_branches", {
        repoPath: path,
        scope: opts?.scope ?? "all",
        ...(opts?.remote ? { remote: opts.remote } : {}),
        offset: 0,
        ...(opts?.limit !== undefined ? { limit: opts.limit } : {}),
        query,
      });
      return parseBranchPage(raw);
    },
  };

  return store;
}

export type MutationActionGroup = "commit" | "fetch" | "pull" | "push" | "stash";

/** Maps a recorded mutation kind to its UI/single-flight action group. */
export function actionGroupForKind(kind: string): MutationActionGroup | null {
  switch (kind) {
    case "commit":
      return "commit";
    case "fetch":
      return "fetch";
    case "pull":
    case "pull-rebase":
      return "pull";
    case "push":
    case "push-force":
      return "push";
    case "stash":
      return "stash";
    default:
      return null;
  }
}

export const repoStore = createRepoStore();
/** `repoStore.currentPath`, importable as a store of its own. */
export const currentRepoPath = repoStore.currentPath;
