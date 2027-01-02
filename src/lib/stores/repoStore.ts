// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { changePage, explainRefusal } from "../github/manviRefusal";
import type { AgreedRestack, RestackRecord, StackRestack } from "../workbench/postLandRestack";
import type { RebaseOutcome, RebaseRangeCommit, RebaseStep } from "../rebase/planner";
import type { CommitSignatureCheck } from "../pulse/types";
import { derived, get, readable, writable, type Readable } from "svelte/store";
import { invoke, ipcErrorKind, shownFindings, type ShownFindings } from "../ipc/invoke";
import { invalidateGitHubContext } from "../ipc/githubContext";
import { interfaceStore } from "./interfaceStore";
import { applyFeatureClamp } from "../features/clamp";
import { featureStore } from "../features/featureStore";
import { formatErrorRaw } from "../ui/formatError";
import { announcePolite } from "../ui/announcer";
import { describeError, mirrorUserFacingError } from "../ui/copy/describeFailure";
import { diagnostics } from "../diagnostics/diagnostics";
import { harnessStore, type Guarded } from "./harnessStore";
import { toastStore } from "./toastStore";
import { askConfirm } from "./modalStore";
import {
  type BranchInfo,
  type DeadbranchCleanResult,
  type DeadbranchRestoreResult,
  type MergeTeardownResult,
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
import { parseStashList, type StashAction, type StashActionOptions, type StashEntry, type StashSaveOptions } from "../repos/stash";
import {
  EMPTY_SPARSE_STATUS,
  parseSparseCheckoutStatus,
  type SparseCheckoutStatus,
} from "../repos/sparseCheckout";
import type { MergeMode } from "../branches/mergeSelection";
import type { StashBackups, StashesBroughtBack, StashesCleared } from "../repos/stashBackup";
import type { MovedByHand, Relocation } from "../worktrees/relocate";
import {
  parseGitPreflight,
  type GitIdentity,
  type GitPreflight,
  type IdentityScope,
} from "../repos/gitPreflight";
import {
  parseLfsLocksReport,
  parseLfsStatusReport,
  type LfsLocksReport,
  type LfsStatusReport,
} from "../repos/lfs";
import {
  AUTO_FETCH_TICK_MS,
  createAutoFetchScheduler,
  loadAutoFetchPrefs,
  movedAutoFetchPrefs,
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
import { AUTOSTASH_KEPT, type PullOptions } from "../repos/pullOptions";
import { parsePruneTagsPreview, parseRemoteList, type FetchOptions, type PruneTagsPreview, type PushDestination, type PushOptions, type RemoteChange, type RemoteInfo } from "../repos/remotes";
export type { FetchOptions, PushOptions };
import { parseConfigEntries, type ConfigEntry, type ConfigScope } from "../repos/repoConfig";
export type { ConfigEntry, ConfigScope };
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
import type { LatestOpSnapshot, OpUndoOutcome, OpUndoPlan, ReleasePublishResult } from "../ops/model";

/** Verified session provenance attached to desktop commit commands when present. */
export interface CommitSessionContext {
  sessionId: string;
  actorKind?: string;
  transcriptPath?: string | null;
  summary?: string | null;
}

/** What one commit adds to Git's own configuration (Rust `CommitOptions`). */
export interface CommitOptions {
  /** Adds a `Signed-off-by` trailer with the committer's identity. */
  signoff?: boolean;
  /** Signs or does not sign, whatever `commit.gpgSign` says; absent leaves it to Git. */
  sign?: boolean | null;
}

/** Only what was asked for: an absent argument leaves the commit to Git's configuration. */
function commitOptionArgs(options: CommitOptions | null | undefined): CommitOptions {
  return {
    ...(options?.signoff ? { signoff: true } : {}),
    ...(typeof options?.sign === "boolean" ? { sign: options.sign } : {}),
  };
}

/** The undo was refused for uncommitted changes it would overwrite; a person can agree to that. */
function isDirtyWorktreeUndoRefusal(cause: unknown): boolean {
  return ipcErrorKind(cause) === "restore_would_overwrite";
}

/** How many refs the undo question names before it only counts them. */
const REFS_SINCE_SHOWN = 12;

/** The branches and tags an undo changes besides its own operation's, for the person to agree to. */
function describeRefsSince({ changed_since, result_known }: LatestOpSnapshot): string {
  const lines = changed_since.slice(0, REFS_SINCE_SHOWN).map(({ refname, current_oid, restored_oid }) => {
    const name = refname.replace(/^refs\/(heads|tags)\//, (_, kind) => (kind === "tags" ? "tag " : ""));
    if (!restored_oid) return `${name}: deleted (now at ${current_oid?.slice(0, 8)})`;
    return current_oid
      ? `${name}: moved from ${current_oid.slice(0, 8)} back to ${restored_oid.slice(0, 8)}`
      : `${name}: made again at ${restored_oid.slice(0, 8)}`;
  });
  const more = changed_since.length - lines.length;
  return [
    result_known
      ? "These branches and tags changed after the operation, and this changes them too:"
      : "Waylode did not see this operation finish, so its own changes are in this list. These branches and tags would change:",
    ...lines,
    ...(more > 0 ? [`and ${more} more`] : []),
    "A backup of each commit they are at now is kept under refs/gitpulse/backups/.",
  ].join("\n");
}
export type { CommitSessionSelection } from "../commit/sessionAttribution";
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
import type { DiscardFile, DiscardPlan, Discarded } from "../files/discardPreview";
import { RestoreNeedsConfirmation } from "../repos/storeTypes";
import type {
  CheckoutOutcome,
  MutationOutcome,
  MutationTarget,
  ResetMode,
  IndexAction,
  IndexFlagKind,
  IndexFlagAction,
  IndexFlaggedFile,
  SelectionKind,
  FileStatus,
  ResolvedRepo,
  BranchStatsReport,
  OpenRepoTab,
  DiffPayload,
  RepoSession,
  RepoState,
  RepoErrorNotice,
  RestoreLoss,
  RepoStatusViewState,
  InternalState,
  RepoStoreDeps,
} from "../repos/storeTypes";
import { createProjectionCache, emptyProjected, project } from "../repos/projection";
import { parsePopoutQuery } from "../windowing/popout";

export type {
  MutationOutcome,
  MutationTarget,
  ResetMode,
  IndexAction,
  IndexFlagKind,
  IndexFlagAction,
  IndexFlaggedFile,
  SelectionKind,
  FileStatus,
  ResolvedRepo,
  BranchStatsReport,
  OpenRepoTab,
  DiffPayload,
  RepoSession,
  RepoState,
  RepoErrorNotice,
  RepoStatusViewState,
  RepoStoreDeps,
};
export type { BranchInfo, TagInfo, ViewTab };
export type { OperationAction, OperationState, RepoOperation };
export interface TagSignOptions {
  sign?: boolean;
  signingKey?: string;
}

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

/**
 * Classifies the active repository's status surface so subscribing views share
 * one precedence order and never render clean or empty copy while a read is
 * loading, failed, or stalled.
 *
 * Precedence:
 * 1. `error` whenever `state.error` is non-null (overrides `stale` and `loading`).
 * 2. `loading` during unhydrated loads without an error (or while `isLoading` is true).
 * 3. `stale` when `state.statusUnavailableSince !== null`.
 * 4. `dirty` when `state.statuses.length > 0`.
 * 5. `clean` only when hydrated (or no repository is open) with no error, no
 *    staleness, and zero statuses.
 */
export function deriveRepoStatusViewState(
  state: Pick<
    RepoState,
    "error" | "isLoading" | "hasHydrated" | "statusUnavailableSince" | "statuses" | "currentPath"
  >,
): RepoStatusViewState {
  if (state.error !== null) return "error";
  if (state.isLoading || (state.currentPath !== null && !state.hasHydrated)) return "loading";
  if (state.statusUnavailableSince !== null) return "stale";
  if (state.statuses.length > 0) return "dirty";
  return "clean";
}

export function createRepoStore(deps: RepoStoreDeps = {}) {
  const invokeFn = deps.invoke ?? (invoke as InvokeFn);
  const storage = deps.storage === undefined ? browserStorage() : deps.storage;
  const persistWorkspace = deps.persistWorkspace ?? true;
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
    errorNotice: null,
  };
  let errorNoticeSeq = 0;

  function nextErrorNotice(message: string): RepoErrorNotice {
    errorNoticeSeq += 1;
    return { id: errorNoticeSeq, message };
  }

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
  /** On-demand tag signature verdicts keyed by repo path -> tag name. */
  const tagSignaturesByRepo = writable<Record<string, Record<string, CommitSignatureCheck | null>>>({});
  /** In-flight tag signature checks keyed by repo path -> tag name. */
  const verifyingTagsByRepo = writable<Record<string, Record<string, boolean>>>({});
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
    if (!persistWorkspace || persistSuspended > 0) return;
    if (persistTimer !== null || typeof setTimeout === "undefined") return;
    persistTimer = setTimeout(() => flushPersist(), PERSIST_DEBOUNCE_MS);
  }

  function flushPersist(force = false) {
    if (persistTimer !== null) {
      clearTimeout(persistTimer);
      persistTimer = null;
    }
    if (!persistWorkspace || persistSuspended > 0) return;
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
    const previous = internal.sessions[session.id];
    internal.sessions[session.id] = session;
    if (
      internal.workspace.activeId === session.id &&
      session.error !== null &&
      session.error !== (previous?.error ?? null)
    ) {
      internal = { ...internal, errorNotice: nextErrorNotice(session.error) };
    }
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

  function patchIsNoop(session: RepoSession, patch: Partial<RepoSession>): boolean {
    for (const key of Object.keys(patch) as (keyof RepoSession)[]) {
      const incoming = patch[key];
      if (incoming === session[key]) continue;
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
    putSession({ ...session, ...patch });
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

  function clearErrorNotice(id?: number): void {
    const current = internal.errorNotice;
    if (!current) return;
    if (id !== undefined && current.id !== id) return;
    internal = { ...internal, errorNotice: null };
    publish();
  }

  function emitErrorNotice(message: string): void {
    mirrorUserFacingError("repo", message);
    internal = { ...internal, errorNotice: nextErrorNotice(message) };
    publish();
  }

  function setError(error: string | null): void {
    if (error === null) {
      clearErrorNotice();
      return;
    }
    emitErrorNotice(error);
  }

  const publishContentRevision = (path: string, revision: string) => {
    contentRevisions.update((revisions) => ({
      ...Object.fromEntries(
        Object.values(internal.sessions)
          .filter((session) => revisions[session.path] !== undefined)
          .map((session) => [session.path, revisions[session.path]]),
      ),
      [path]: revision,
    }));
  };
  let watchedContentChanges = 0;

  const hydration = createHydrationController({
    invoke: invokeFn,
    sessionById: (id) => internal.sessions[id],
    applyToSession,
    sessionBook,
    onContentRevision: publishContentRevision,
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
    onContentChanged: (path) => publishContentRevision(path, `watched:${++watchedContentChanges}`),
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
      if (workspaceError !== null) {
        mirrorUserFacingError("repo", workspaceError);
        internal = {
          ...internal,
          workspaceError,
          errorNotice: nextErrorNotice(workspaceError),
        };
        return;
      }
      internal = {
        ...internal,
        workspaceError: null,
        ...(internal.errorNotice?.message === internal.workspaceError
          ? { errorNotice: null }
          : {}),
      };
    },
    setSessions: (sessions) => {
      internal = { ...internal, sessions };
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
    reloadCommitDetails: (commitId, parentIndex, repoPath) =>
      graph.reloadDetailsForParent?.(commitId, parentIndex, repoPath) ?? Promise.resolve(),
  });

  mutationRunner = createMutationRunner({
    activeSession,
    sessionById: (id) => internal.sessions[id],
    activeId: () => internal.workspace.activeId,
    resolveTarget,
    applyToSession,
    notifyError: emitErrorNotice,
    refresh,
    selectFileDiff: viewNav.selectFileDiff,
    markEchoSuccess: watchCoordinator.markEchoSuccess,
    replayDroppedEchoes: watchCoordinator.replayDroppedEchoes,
    requestTrust: (path) => requestRepositoryTrust(path, "Trust Repository", invokeFn),
  });

  const { beginMutation, runMutating } = mutationRunner;

  /** The secret scan refused the push: the one failure "Push anyway" answers. */
  const secretScanRefused = (err: unknown) => ipcErrorKind(err) === "secret_scan_blocked";

  /**
   * A push the secret scan refused, offered once more past the scan. The
   * toast carries the refusal (shape, commit, path and line, never a value);
   * its "Push anyway" button is the only caller of `again`, which pushes the
   * repository that was refused, not whichever tab is active by then, past the
   * findings that toast showed. No member takes the override from a caller, so
   * no other path can send it.
   */
  function offerPushPastSecretScan(
    outcome: MutationOutcome,
    again: (shown: ShownFindings) => Promise<MutationOutcome>,
  ): MutationOutcome {
    const shown = outcome.ok ? null : shownFindings(outcome.cause);
    if (!shown) return outcome;
    // Sticky (duration 0): an action toast otherwise expires, and this one is
    // the only place the refusal's findings are shown.
    toastStore.error(
      outcome.error ?? "Push blocked by the secret scan.",
      {
        label: "Push anyway",
        onClick: async () => {
          const next = await again(shown);
          // Refused again for findings this toast did not show: `again` raised
          // one that does, so this one goes.
          return next.ok || secretScanRefused(next.cause);
        },
      },
      0,
    );
    return { ...outcome, surfaced: true };
  }

  /** A person stopped the fetch, pull or push: a notice, never a fault. */
  const remoteCancelled = (err: unknown) => ipcErrorKind(err) === "remote_cancelled";

  function noteRemoteCancelled<T>(what: string, outcome: MutationOutcome<T>): MutationOutcome<T> {
    if (outcome.ok || !remoteCancelled(outcome.cause)) return outcome;
    // The backend says what the stopped command left behind. It stays up until
    // read: it can name where uncommitted changes went.
    toastStore.info(outcome.error || `${what} cancelled.`, undefined, 0);
    return { ...outcome, surfaced: true };
  }

  function repoFacts(): RepoFacts[] {
    return collectRepoFacts(internal.workspace.tabs, internal.sessions);
  }

  let autoFetchPrefs: AutoFetchPrefs = loadAutoFetchPrefs();

  function keepAutoFetchPrefs(prefs: AutoFetchPrefs): void {
    autoFetchPrefs = prefs;
    try {
      saveAutoFetchPrefs(autoFetchPrefs);
    } catch (error) {
      diagnostics.warn(
        "autoFetch",
        `couldn't save auto-fetch settings: ${formatErrorRaw(error)}`,
      );
    }
  }

  /** Hands on what a move or a repair answered, once auto-fetch follows it. */
  function followedByAutoFetch(answer: unknown): unknown {
    const done = (answer as Guarded<Relocation> | null)?.output;
    const prefs = (done?.moved ?? []).reduce(
      (kept, { from, to }) => movedAutoFetchPrefs(kept, from, to),
      autoFetchPrefs,
    );
    if (prefs !== autoFetchPrefs) keepAutoFetchPrefs(prefs);
    return answer;
  }

  /**
   * After a fetch, pull or push the held GitHub answer describes the branches
   * as they were, so the next read asks again. Runs before the refresh that
   * follows the action, and only when the action worked.
   */
  const dropGitHubContext =
    (path: string) =>
    <T>(value: T): T => {
      invalidateGitHubContext(path);
      return value;
    };

  async function autoFetchRepo(path: string): Promise<AutoFetchOutcome> {
    const result = await invokeFn<unknown>("cmd_auto_fetch", { repoPath: path });
    recordPolicyVerdict(result, path);
    const outcome = parseAutoFetchOutcome(mutationOutput(result));
    if (outcome.status === "fetched") {
      invalidateGitHubContext(path);
      watchCoordinator.markEchoSuccess(path);
      const session = activeSession();
      if (session?.path === path) await refresh(path);
    }
    return outcome;
  }

  function wipInputs(): RepoWipInput[] {
    return repoFacts().map(toWipInput);
  }

  /** The entry's place in the list as it is now, not as it was last hydrated. */
  async function findStashEntry(path: string, oid: string): Promise<StashEntry | undefined> {
    const list = parseStashList(await invokeFn<unknown>("cmd_stash_list", { repoPath: path }));
    return list.entries.find((entry) => entry.oid === oid);
  }

  /** Every file `kind` applies to, or only those of them that `only` names. */
  async function runStageBatch(kind: IndexAction, only?: readonly string[]): Promise<MutationOutcome> {
    const session = activeSession();
    if (!session) return { ok: false, error: "No active repository" };
    const named = only && new Set(only);
    const files = session.statuses.filter(
      (file) =>
        (kind === "unstage" ? file.is_staged : hasUnstagedChanges(file)) &&
        (!named || named.has(file.path)),
    );
    if (files.length === 0) return { ok: true };
    if (kind === "stage" && files.some((file) => file.is_conflicted)) {
      return {
        ok: false,
        error: named
          ? "Some of these files have conflicts. Resolve them, then stage each resolved file explicitly."
          : "Resolve conflicts before staging all files. Stage each resolved file explicitly.",
      };
    }
    const filePaths = indexSelectionPaths(files, kind);
    const activity = named ? kind : `${kind}-all`;
    const finishActivity = beginMutation(session.path, activity);
    try {
      const outcome = await runMutating(
        activity,
        `${filePaths.length} paths`,
        (path) => invokeFn("cmd_change_index", { repoPath: path, filePaths, action: kind }),
        { session, trackActivity: false, ...WORKTREE_ONLY },
      );
      if (outcome.ok) {
        const verb =
          kind === "stage"
            ? "Staged"
            : kind === "unstage"
              ? "Unstaged"
              : "Marked intent to add for";
        announcePolite(`${verb} ${files.length} ${files.length === 1 ? "file" : "files"}`);
      } else {
        await refresh(session.path, "status");
        if (!outcome.surfaced && internal.workspace.activeId === session.id) {
          emitErrorNotice(outcome.error ?? "Index update failed");
        }
      }
      return outcome;
    } finally {
      finishActivity();
    }
  }

  const store = {
    subscribe,
    currentPath: derived({ subscribe }, (state) => state.currentPath),
    statuses: field((state) => state.statuses),
    flaggedFiles: field((state) => state.flaggedFiles),
    branches: field((state) => state.branches),
    tags: field((state) => state.tags),
    openTabs: field((state) => state.openTabs),
    currentBranch: field((state) => state.currentBranch),
    watch: field((state) => state.watch),
    operation: field((state) => state.operation),
    statusUnavailableSince: field((state) => state.statusUnavailableSince),
    isLoading: field((state) => state.isLoading),
    repoStatusViewState: field(deriveRepoStatusViewState),
    conflictedCount: field((state) => state.conflictedCount),
    stagedCount: field((state) => state.stagedCount),
    commitDraft: commitDrafts,
    mutationActivity: mutationRunner.mutationActivity,
    captureTarget: (): MutationTarget | null => {
      const session = activeSession();
      return session ? { tabId: session.id, path: session.path } : null;
    },
    targetIsActive: (target: MutationTarget | null): boolean => {
      const session = activeSession();
      return Boolean(target && session && resolveTarget(target) === session);
    },
    contentRevisions: { subscribe: contentRevisions.subscribe },
    errorNotice: field((state) => state.errorNotice),
    clearErrorNotice,
    setError,
    trustRepo: (path: string) => requestRepositoryTrust(path, "Trust Repository", invokeFn),
    retainedSessionRecords: (): number => sessionBook.size(),
    ...tabActions,
    refresh,
    hydrateFacet: async (repoPath?: string, facet: HydrationFacet = "all") =>
      refresh(repoPath, facet),
    loadFileStatusFacet: hydration.loadFileStatusFacet,
    loadBranchGraphFacet: hydration.loadBranchGraphFacet,
    loadMetadataFacet: hydration.loadMetadataFacet,
    onPolledChange: statusPoller.onPolledChange,
    handleRepoChanged: watchCoordinator.handleRepoChanged,
    markRepoGone: watchCoordinator.markRepoGone,
    flushPersistedWorkspace: () => {
      flushPersist(true);
    },
    ...viewNav,
    stageFile: async (filePath: string) => {
      const outcome = await runMutating(
        "stage",
        filePath,
        (path) => invokeFn("cmd_stage_file", { repoPath: path, filePath }),
        WORKTREE_ONLY,
      );
      if (outcome.ok) announcePolite(`Staged ${filePath}`);
      return outcome;
    },
    unstageFile: async (filePath: string) => {
      const session = activeSession();
      if (!session) return { ok: false, error: "No active repository" };
      const file = session.statuses.find(
        (entry) => entry.path === filePath && entry.is_staged,
      );
      const filePaths = file ? indexSelectionPaths([file], "unstage") : [filePath];
      const outcome = await runMutating(
        "unstage",
        filePath,
        (path) =>
          filePaths.length > 1
            ? invokeFn("cmd_change_index", { repoPath: path, filePaths, action: "unstage" })
            : invokeFn("cmd_unstage_file", { repoPath: path, filePath }),
        { session, ...WORKTREE_ONLY },
      );
      if (outcome.ok) announcePolite(`Unstaged ${filePath}`);
      return outcome;
    },
    /** Registers an untracked file with `git add -N` so individual hunks can be staged. */
    intentToAddFile: async (filePath: string) => {
      const outcome = await runMutating(
        "intent-to-add",
        filePath,
        (path) => invokeFn("cmd_intent_to_add", { repoPath: path, filePath }),
        WORKTREE_ONLY,
      );
      if (outcome.ok) announcePolite(`Marked ${filePath} as intent to add`);
      return outcome;
    },
    /** Sets or clears the Git index executable bit (`+x` / `-x`) for a tracked file. */
    setExecutableMode: async (filePath: string, executable: boolean) => {
      const outcome = await runMutating(
        executable ? "chmod-plus-x" : "chmod-minus-x",
        filePath,
        (path) => invokeFn("cmd_set_executable_mode", { repoPath: path, filePath, executable }),
        WORKTREE_ONLY,
      );
      if (outcome.ok) {
        announcePolite(
          executable
            ? `Marked ${filePath} as executable`
            : `Removed executable mode from ${filePath}`,
        );
      }
      return outcome;
    },
    /** Lists tracked files carrying `--assume-unchanged` or `--skip-worktree` and caches them on the session. */
    listIndexFlaggedFiles: async (repoPath?: string): Promise<IndexFlaggedFile[]> => {
      const session = repoPath
        ? Object.values(internal.sessions).find((item) => sameRepo(item.path, repoPath, options))
        : activeSession();
      if (!session) return [];
      const flaggedFiles = await invokeFn<IndexFlaggedFile[]>("cmd_list_index_flagged_files", {
        repoPath: session.path,
      });
      applyToSession(session.id, session.generation, { flaggedFiles });
      return flaggedFiles;
    },
    /**
     * Applies an index flag mutation (`--assume-unchanged`, `--skip-worktree`, or
     * their `--no-*` clears) to `filePaths`, then refreshes both working-tree
     * status and the flagged-files list so newly surfaced edits appear immediately.
     */
    setIndexFlag: async (
      filePaths: readonly string[],
      action: IndexFlagAction,
    ): Promise<MutationOutcome<number>> => {
      const session = activeSession();
      if (!session) return { ok: false, error: "No active repository" };
      const paths = [...filePaths];
      if (paths.length === 0) return { ok: true, output: 0 };
      const outcome = await runMutating<number>(
        "index-flag",
        `${paths.length} ${paths.length === 1 ? "path" : "paths"}`,
        (path) =>
          invokeFn("cmd_set_index_flag", {
            repoPath: path,
            filePaths: paths,
            action,
          }),
        { session, ...WORKTREE_ONLY },
      );
      try {
        const flaggedFiles = await invokeFn<IndexFlaggedFile[]>(
          "cmd_list_index_flagged_files",
          { repoPath: session.path },
        );
        applyToSession(session.id, session.generation, { flaggedFiles });
      } catch {
        // Keep the mutation outcome intact even if the follow-up flag listing fails.
      }
      if (outcome.ok) {
        announcePolite(
          `Updated index flag (${action}) for ${paths.length} ${paths.length === 1 ? "file" : "files"}`,
        );
      }
      return outcome;
    },
    stageSelectivePatch: async (filePatch: FilePatch, isStaging: boolean, indexId: string) => {
      if (isStaging) {
        return runMutating(
          "stage-patch",
          filePatch.new_path,
          (path) => invokeFn("cmd_stage_selective_patch", { repoPath: path, filePatch, indexId }),
          WORKTREE_ONLY,
        );
      } else {
        return runMutating(
          "unstage-patch",
          filePatch.new_path,
          (path) => invokeFn("cmd_unstage_selective_patch", { repoPath: path, filePatch, indexId }),
          WORKTREE_ONLY,
        );
      }
    },
    /** Takes selected lines out of the file, if its content is still `worktreeId`. Answers the undo token. */
    discardSelectivePatch: async (filePatch: FilePatch, worktreeId: string, target?: MutationTarget | null) =>
      runMutating<string>(
        "discard-patch",
        filePatch.new_path,
        (path) => invokeFn("cmd_discard_selective_patch", { repoPath: path, filePatch, worktreeId }),
        { target, ...WORKTREE_ONLY },
      ),
    undoSelectiveDiscard: async (undoToken: string, target?: MutationTarget | null) =>
      runMutating(
        "undo-discard-patch",
        "discarded lines",
        (path) => invokeFn("cmd_undo_selective_discard", { repoPath: path, undoToken }),
        { target, ...WORKTREE_ONLY },
      ),
    stageAll: () => runStageBatch("stage"),
    unstageAll: () => runStageBatch("unstage"),
    /** Stages those of `filePaths` that have something to stage, in one index write. */
    stageFiles: (filePaths: readonly string[]) => runStageBatch("stage", filePaths),
    unstageFiles: (filePaths: readonly string[]) => runStageBatch("unstage", filePaths),
    discardChanges: async (filePath: string, target?: MutationTarget | null) =>
      runMutating(
        "discard",
        filePath,
        (path) => invokeFn("cmd_discard_changes", { repoPath: path, filePath }),
        { target, ...WORKTREE_ONLY },
      ),
    /** What discarding the target checkout's unstaged changes, or only `filePath`, would take. */
    previewDiscard: async (
      newOnly: boolean,
      target: MutationTarget,
      filePath?: string,
    ): Promise<DiscardPlan> => {
      const session = resolveTarget(target);
      if (!session) throw new Error(REPOSITORY_CHANGED);
      return invokeFn<DiscardPlan>("cmd_preview_discard", {
        repoPath: session.path,
        newOnly,
        ...(filePath === undefined ? {} : { filePath }),
      });
    },
    /**
     * Discards exactly the files of a preview, into one stash entry. The whole
     * repository is read again afterwards, for the stash list.
     */
    discardChangesBatch: async (shown: DiscardFile[], target?: MutationTarget | null) =>
      runMutating<Discarded>(
        "discard",
        shown.length === 1 ? shown[0].path : `${shown.length} files`,
        (path) =>
          invokeFn("cmd_discard_changes_batch", {
            repoPath: path,
            files: shown.map(({ path, token }) => ({ path, token })),
          }),
        { target },
      ),
    /** Pops the stash entry a discard made, wherever it stands in the list by now. */
    undoDiscard: async (stashOid: string, target: MutationTarget): Promise<MutationOutcome> => {
      const session = resolveTarget(target);
      if (!session) return { ok: false, error: REPOSITORY_CHANGED, refused: true, surfaced: false };
      let entry: StashEntry | undefined;
      try {
        entry = await findStashEntry(session.path, stashOid);
      } catch (err) {
        return { ok: false, error: formatErrorRaw(err), surfaced: false };
      }
      if (!entry) {
        return {
          ok: false,
          error: "The stash entry of this discard is no longer in the Stash list.",
          surfaced: false,
        };
      }
      const { index, oid, selector } = entry;
      return runMutating(
        "undo-discard",
        selector,
        (path) =>
          invokeFn("cmd_stash_action", { repoPath: path, action: "pop", index, expectedOid: oid }),
        { target },
      );
    },
    /** Adds one rule to the checkout's `.gitignore`; the output is false when it was there. */
    addToGitignore: async (pattern: string, target?: MutationTarget | null) =>
      runMutating<boolean>(
        "gitignore",
        pattern,
        (path) => invokeFn("cmd_add_to_gitignore", { repoPath: path, pattern }),
        { target, ...WORKTREE_ONLY },
      ),
    restoreFileFromCommit: async (
      commitId: string,
      filePath: string,
      parent: boolean = false,
      target?: MutationTarget | null,
      confirmed: string | null = null,
    ) =>
      runMutating(
        "restore",
        filePath,
        async (path) => {
          const result = await invokeFn("cmd_restore_file_from_commit", {
            repoPath: path,
            commitId,
            filePath,
            parent,
            confirmed,
          });
          const loss = mutationOutput<RestoreLoss | null>(result);
          if (loss) throw new RestoreNeedsConfirmation(loss);
          return result;
        },
        {
          target,
          ...WORKTREE_ONLY,
          expected: (err) => err instanceof RestoreNeedsConfirmation,
        },
      ),
    /** The text of the file `commit.template` names; null when there is none. */
    commitTemplate: (repoPath: string) =>
      invokeFn<string | null>("cmd_commit_template", { repoPath }),
    // `shown` is what the secret scan's refusal of this commit
    // (`secret_scan_blocked`) showed the person who then chose "Commit anyway";
    // nothing else passes it.
    commit: async (
      message: string,
      amend: boolean = false,
      shown: ShownFindings | null = null,
      noVerify: boolean = false,
      sessionContext?: CommitSessionContext | null,
      target?: { fixupTarget?: string | null; fixupMode?: "amend" | "reword" | null; squashTarget?: string | null } | null,
      options?: CommitOptions | null,
    ) => {
      const fixupTarget = target?.fixupTarget ?? undefined;
      const fixupMode = target?.fixupMode ?? undefined;
      const squashTarget = target?.squashTarget ?? undefined;
      const label = message.trim()
        ? message.split("\n")[0].slice(0, 80)
        : fixupTarget
          ? `${fixupMode ? `fixup=${fixupMode}!` : "fixup!"} ${fixupTarget.slice(0, 8)}`
          : squashTarget
            ? `squash! ${squashTarget.slice(0, 8)}`
            : amend
              ? "amend (--no-edit)"
              : "";
      const toastTarget = store.captureTarget();
      const outcome = await runMutating("commit", label, (path) =>
        invokeFn("cmd_commit", {
          repoPath: path,
          message,
          amend,
          ...(shown ? { shownFindings: shown } : {}),
          noVerify,
          ...(sessionContext ? { sessionContext } : {}),
          ...(fixupTarget ? { fixupTarget } : {}),
          ...(fixupMode ? { fixupMode } : {}),
          ...(squashTarget ? { squashTarget } : {}),
          ...commitOptionArgs(options),
        }),
      );
      if (outcome.ok) {
        const summary = label ? `Committed: ${label}` : "Commit created";
        announcePolite(summary);
        offerOpUndoToast(summary, toastTarget, outcome.opSeq);
      }
      return outcome;
    },
    quickCommit: async (
      message: string,
      shown: ShownFindings | null = null,
      noVerify: boolean = false,
      sessionContext?: CommitSessionContext | null,
      options?: CommitOptions | null,
    ) => {
      const label = message.split("\n")[0].slice(0, 80);
      const toastTarget = store.captureTarget();
      const outcome = await runMutating("commit", label, (path) =>
        invokeFn("cmd_quick_commit", {
          repoPath: path,
          message,
          ...(shown ? { shownFindings: shown } : {}),
          noVerify,
          ...(sessionContext ? { sessionContext } : {}),
          ...commitOptionArgs(options),
        }),
      );
      if (outcome.ok) {
        const summary = label ? `Committed: ${label}` : "Commit created";
        announcePolite(summary);
        offerOpUndoToast(summary, toastTarget, outcome.opSeq);
      }
      return outcome;
    },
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
    createOrphanBranch: async (
      branchName: string,
      target?: MutationTarget | null,
    ): Promise<MutationOutcome<CheckoutOutcome>> =>
      runMutating<CheckoutOutcome>(
        "branch-orphan",
        branchName,
        (path) => invokeFn("cmd_create_orphan_branch", { repoPath: path, branchName }),
        { target },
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
    /** `upstream` is a full `refs/remotes/…` ref; null stops tracking. */
    setUpstream: async (branchName: string, upstream: string | null, target?: MutationTarget | null) =>
      runMutating(
        "branch-set-upstream",
        upstream ? `${branchName} → ${upstream}` : branchName,
        (path) => invokeFn("cmd_set_upstream", { repoPath: path, branchName, upstream }),
        { target, facet: "branches" },
      ),
    forceMoveBranch: async (
      branchName: string,
      targetRef: string,
      target?: MutationTarget | null,
    ): Promise<MutationOutcome<string>> =>
      runMutating<string>(
        "branch-force-move",
        `${branchName} → ${targetRef}`,
        (path) =>
          invokeFn("cmd_force_move_branch", { repoPath: path, branchName, target: targetRef }),
        { target, facet: "branches" },
      ),
    deleteBranch: async (
      branchName: string,
      force: boolean = false,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) => {
      const toastTarget = target ?? store.captureTarget();
      const outcome = await runMutating(
        force ? "branch-delete-force" : "branch-delete",
        branchName,
        (path) => invokeFn("cmd_delete_branch", { repoPath: path, branchName, force }),
        { target, facet: "branches", expected: handled ? () => true : undefined },
      );
      if (outcome.ok) {
        // No toast here: the caller's `offerBranchUndo` is the one owner of
        // Undo for a deleted branch, and says it once for a whole cleanup.
        void refreshLatestOp(toastTarget);
      }
      return outcome;
    },
    stashAction: async (action: StashAction, entry: StashEntry, options: StashActionOptions = {}) =>
      runMutating(`stash-${action}`, entry.selector, (path) =>
        invokeFn("cmd_stash_action", {
          repoPath: path,
          action,
          index: entry.index,
          expectedOid: entry.oid,
          ...options,
        }),
      ),
    /** Clears the list exactly as `entries` showed it, after a backup. */
    stashClear: async (entries: readonly StashEntry[], target?: MutationTarget | null) =>
      runMutating<StashesCleared>(
        "stash-clear",
        "all stashes",
        (path) =>
          invokeFn("cmd_stash_clear", { repoPath: path, expectedOids: entries.map((entry) => entry.oid) }),
        { target },
      ),
    stashBringBack: async (reference: string) =>
      runMutating<StashesBroughtBack>("stash-bring-back", reference, (path) =>
        invokeFn("cmd_stash_bring_back", { repoPath: path, reference }),
      ),
    stashBackups: async (): Promise<StashBackups> => {
      const session = activeSession();
      if (!session) throw new Error("No repository is open.");
      return invokeFn<StashBackups>("cmd_stash_backups", { repoPath: session.path });
    },
    stashShow: async (oid: string): Promise<DiffPayload> => {
      const session = activeSession();
      if (!session) throw new Error("No repository is open.");
      return invokeFn<DiffPayload>("cmd_stash_show", { repoPath: session.path, oid });
    },
    // `mainline` is the 1-based parent a merge commit is replayed against.
    cherryPick: async (
      commits: string[],
      noCommit = false,
      recordOrigin = false,
      mainline?: number,
      repository?: MutationTarget | null,
    ) => {
      const toastTarget = repository ?? store.captureTarget();
      const outcome = await runMutating(
        "cherry-pick",
        commits.join(", "),
        (path) =>
          invokeFn("cmd_cherry_pick", {
            repoPath: path,
            commits,
            noCommit,
            recordOrigin,
            ...(mainline === undefined ? {} : { mainline }),
          }),
        { target: repository },
      );
      if (outcome.ok) {
        const summary =
          commits.length === 1
            ? `Cherry-picked ${commits[0].slice(0, 8)}`
            : `Cherry-picked ${commits.length} commits`;
        offerOpUndoToast(summary, toastTarget, outcome.opSeq);
      }
      return outcome;
    },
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
            ...(mainline === undefined ? {} : { mainline }),
          }),
        { target: repository },
      ),
    bisectStart: async (bad: string, good: string, repository?: MutationTarget | null) =>
      runMutating<string>(
        "bisect-start",
        `${good}..${bad}`,
        (path) => invokeFn("cmd_bisect_start", { repoPath: path, bad, good }),
        { target: repository },
      ),
    resetTo: async (
      mode: ResetMode,
      target: string,
      repository?: MutationTarget | null,
    ) => {
      const toastTarget = repository ?? store.captureTarget();
      const outcome = await runMutating(
        `reset-${mode}`,
        target,
        (path) => invokeFn("cmd_reset", { repoPath: path, mode, target }),
        { target: repository },
      );
      if (outcome.ok) {
        offerOpUndoToast(`Reset (${mode}) to ${target.slice(0, 12)}`, toastTarget, outcome.opSeq);
      }
      return outcome;
    },
    setCommitNote: async (
      commitId: string,
      note: string,
      repository?: MutationTarget | null,
    ) =>
      runMutating(
        "set-commit-note",
        commitId,
        (path) => invokeFn("cmd_set_commit_note", { repoPath: path, commitId, note }),
        { target: repository },
      ),
    removeCommitNote: async (
      commitId: string,
      repository?: MutationTarget | null,
    ) =>
      runMutating(
        "remove-commit-note",
        commitId,
        (path) => invokeFn("cmd_remove_commit_note", { repoPath: path, commitId }),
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
    /** The local tags a fetch from `remote` with "Prune tags" would delete. Asks the remote. */
    pruneTagsPreview: async (remote: string): Promise<PruneTagsPreview> => {
      const session = activeSession();
      if (!session) throw new Error("No repository is open.");
      return parsePruneTagsPreview(
        await invokeFn<unknown>("cmd_fetch_prune_tags_preview", { repoPath: session.path, remote }),
      );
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
    lfsStatus: async (): Promise<LfsStatusReport> => {
      const session = activeSession();
      if (!session) {
        return {
          installed: false,
          version: null,
          rules: [],
          files: [],
          files_truncated: false,
          total_files: 0,
        };
      }
      const raw = await invokeFn<unknown>("cmd_lfs_status", { repoPath: session.path });
      return parseLfsStatusReport(raw);
    },
    lfsTrack: async (pattern: string, lockable = false) =>
      runMutating("lfs-track", pattern, (path) =>
        invokeFn("cmd_lfs_track", { repoPath: path, pattern, lockable }),
      ),
    lfsUntrack: async (pattern: string) =>
      runMutating("lfs-untrack", pattern, (path) =>
        invokeFn("cmd_lfs_untrack", { repoPath: path, pattern }),
      ),
    lfsListLocks: async (filterPath?: string): Promise<LfsLocksReport> => {
      const session = activeSession();
      if (!session) {
        return {
          installed: false,
          locks: [],
          truncated: false,
          total: 0,
        };
      }
      const raw = await invokeFn<unknown>("cmd_lfs_list_locks", {
        repoPath: session.path,
        ...(filterPath ? { path: filterPath } : {}),
      });
      return parseLfsLocksReport(raw);
    },
    lfsLock: async (filePath: string) =>
      runMutating("lfs-lock", filePath, (path) =>
        invokeFn("cmd_lfs_lock", { repoPath: path, path: filePath }),
      ),
    lfsUnlock: async (options: { path?: string; id?: string; force?: boolean }) =>
      runMutating(
        options.force ? "lfs-force-unlock" : "lfs-unlock",
        options.path ?? options.id ?? "lock",
        (path) =>
          invokeFn("cmd_lfs_unlock", {
            repoPath: path,
            path: options.path ?? null,
            id: options.id ?? null,
            force: options.force ?? false,
          }),
      ),
    createTag: async (
      tagName: string,
      commitId?: string,
      message?: string,
      target?: MutationTarget | null,
      signOptions?: TagSignOptions,
    ) => {
      const sign = signOptions?.sign === true;
      const signingKey = signOptions?.signingKey?.trim() || undefined;
      return runMutating(
        "tag",
        tagName,
        (path) => {
          tagSignaturesByRepo.update((byRepo) => {
            if (!byRepo[path] || !(tagName in byRepo[path])) return byRepo;
            const next = { ...byRepo[path] };
            delete next[tagName];
            return { ...byRepo, [path]: next };
          });
          return invokeFn("cmd_create_tag", {
            repoPath: path,
            tagName,
            commitId: commitId ?? null,
            message: message ?? null,
            ...(sign ? { sign: true } : {}),
            ...(signingKey ? { signingKey } : {}),
          });
        },
        { target },
      );
    },
    deleteTag: async (tagName: string, target?: MutationTarget | null) =>
      runMutating(
        "tag-delete",
        tagName,
        (path) => {
          tagSignaturesByRepo.update((byRepo) => {
            if (!byRepo[path] || !(tagName in byRepo[path])) return byRepo;
            const next = { ...byRepo[path] };
            delete next[tagName];
            return { ...byRepo, [path]: next };
          });
          return invokeFn("cmd_delete_tag", { repoPath: path, tagName });
        },
        { target },
      ),
    tagSignatures: derived(
      [field((state) => state.currentPath), tagSignaturesByRepo],
      ([$path, $byRepo]): Record<string, CommitSignatureCheck | null> =>
        $path ? ($byRepo[$path] ?? {}) : {},
    ),
    verifyingTags: derived(
      [field((state) => state.currentPath), verifyingTagsByRepo],
      ([$path, $byRepo]): Record<string, boolean> =>
        $path ? ($byRepo[$path] ?? {}) : {},
    ),
    verifyTagSignature: async (tagName: string): Promise<CommitSignatureCheck | null> => {
      const session = activeSession();
      if (!session) return null;
      const path = session.path;
      verifyingTagsByRepo.update((byRepo) => ({
        ...byRepo,
        [path]: { ...(byRepo[path] ?? {}), [tagName]: true },
      }));
      try {
        const check = await invokeFn<CommitSignatureCheck>("cmd_verify_tag_signature", {
          repoPath: path,
          tagName,
        });
        tagSignaturesByRepo.update((byRepo) => ({
          ...byRepo,
          [path]: { ...(byRepo[path] ?? {}), [tagName]: check },
        }));
        return check;
      } catch {
        tagSignaturesByRepo.update((byRepo) => ({
          ...byRepo,
          [path]: { ...(byRepo[path] ?? {}), [tagName]: null },
        }));
        return null;
      } finally {
        verifyingTagsByRepo.update((byRepo) => {
          const repoMap = { ...(byRepo[path] ?? {}) };
          delete repoMap[tagName];
          return { ...byRepo, [path]: repoMap };
        });
      }
    },
    // `repoPath` on create, move and delete names a checkout shown without
    // being the tab in front (the explorer over another worktree); it wins
    // over `target`.
    createFile: async (filePath: string, target?: MutationTarget | null, repoPath?: string | null) =>
      runMutating(
        "create",
        filePath,
        (path) => invokeFn("cmd_create_file", { repoPath: path, filePath }),
        {
          target,
          repoPath,
          expected: (err) => {
            const refusal = readFileWriteError(err);
            return refusal?.code === "already_exists" && refusal.path === filePath;
          },
        },
      ),
    movePath: async (from: string, to: string, target?: MutationTarget | null, repoPath?: string | null) =>
      runMutating(
        "move",
        `${from} → ${to}`,
        (path) => invokeFn("cmd_move_path", { repoPath: path, from, to }),
        { target, repoPath },
      ),
    deletePath: async (filePath: string, target?: MutationTarget | null, repoPath?: string | null) =>
      runMutating<DeleteOutcome>(
        "delete",
        filePath,
        (path) => invokeFn("cmd_delete_path", { repoPath: path, path: filePath }),
        { target, repoPath },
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
    restackBranch: async (
      request: { branch: string; onto: string },
      agreed: AgreedRestack,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating<StackRestack>(
        "restack",
        `${request.branch} onto ${request.onto}`,
        (path) =>
          invokeFn("cmd_restack", {
            repoPath: path,
            branch: request.branch,
            onto: request.onto,
            agreed,
          }),
        { target, expected: handled ? () => true : undefined },
      ),
    undoPostLandRestack: async (
      id: string,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating<RestackRecord>(
        "restack-undo",
        `restack ${id}`,
        (path) => invokeFn("cmd_undo_post_land_restack", { repoPath: path, id }),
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
    moveWorktree: async (
      sourcePath: string,
      destinationPath: string,
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating<Relocation>(
        "worktree-move",
        `${sourcePath} → ${destinationPath}`,
        async (path) =>
          followedByAutoFetch(
            await invokeFn("cmd_move_worktree", { repoPath: path, sourcePath, destinationPath }),
          ),
        {
          target,
          expected: handled ? () => true : undefined,
          // The tab this was asked in may be the worktree that is gone from there.
          skipRefresh: target?.path === sourcePath,
        },
      ),
    repairWorktree: async (
      request: { moved: MovedByHand | null; getsGitFile: string[] },
      target?: MutationTarget | null,
      handled: boolean = false,
    ) =>
      runMutating<Relocation>(
        "worktree-repair",
        request.moved ? request.moved.now_at : "worktree links",
        async (path) =>
          followedByAutoFetch(
            await invokeFn("cmd_repair_worktree", {
              repoPath: path,
              moved: request.moved,
              getsGitFile: request.getsGitFile,
            }),
          ),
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
                (kind === "fetch"
                  ? invokeFn("cmd_fetch", { repoPath: path })
                  : invokeFn("cmd_pull", { repoPath: path })
                ).then(dropGitHubContext(path)),
              { target: mutationTarget, skipRefresh: true, expected: remoteCancelled },
            );
            if (!outcome.ok && remoteCancelled(outcome.cause)) {
              return { skip: outcome.error || `${kind === "fetch" ? "Fetch" : "Pull"} cancelled.` };
            }
            if (!outcome.ok) throw new Error(outcome.error ?? `${kind} failed`);
          },
          runOptions,
        );
        await mapItems(
          report.results.filter((result) => result.status === "ok"),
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
    listRebaseCommits: async (ontoCommit: string): Promise<RebaseRangeCommit[]> => {
      const session = activeSession();
      if (!session) return [];
      return invokeFn<RebaseRangeCommit[]>("cmd_list_rebase_commits", {
        repoPath: session.path,
        ontoCommit,
      });
    },
    rebaseInteractive: async (
      ontoCommit: string,
      steps: RebaseStep[],
      updateRefs: boolean = false,
    ) => {
      const toastTarget = store.captureTarget();
      const outcome = await runMutating<RebaseOutcome>("rebase", ontoCommit, (path) =>
        invokeFn("cmd_rebase_interactive", {
          repoPath: path,
          ontoCommit,
          steps,
          ...(updateRefs ? { updateRefs } : {}),
        }),
      );
      if (outcome.ok && outcome.output?.status === "completed") {
        offerOpUndoToast("Rebase completed", toastTarget, outcome.opSeq);
      }
      return outcome;
    },
    mergeBranch: async (branchName: string, mode: MergeMode = "default") => {
      const toastTarget = store.captureTarget();
      const outcome = await runMutating(mode === "squash" ? "merge-squash" : "merge", branchName, (path) =>
        invokeFn("cmd_merge_branch", { repoPath: path, branchName, mode }),
      );
      if (outcome.ok) {
        offerOpUndoToast(
          mode === "squash" ? `Squash-merged ${branchName}` : `Merged ${branchName}`,
          toastTarget,
          outcome.opSeq,
        );
      }
      return outcome;
    },
    fetch: async (remote?: string, target?: MutationTarget | null, options?: FetchOptions) =>
      noteRemoteCancelled("Fetch", await runMutating(
        "fetch",
        remote ?? "origin",
        (path) =>
          invokeFn("cmd_fetch", {
            repoPath: path,
            remote,
            ...(options ? { options } : {}),
          }).then(dropGitHubContext(path)),
        { target, expected: remoteCancelled },
      )),
    pull: async (
      remote?: string,
      branch?: string,
      rebase?: boolean,
      target?: MutationTarget | null,
      options: PullOptions = {},
    ): Promise<MutationOutcome<string>> => {
      const outcome = await runMutating<string>(
        rebase ? "pull-rebase" : "pull",
        [remote, branch].filter(Boolean).join(" ") || "upstream",
        (path) =>
          invokeFn("cmd_pull", { repoPath: path, remote, branch, rebase, ...options }).then(dropGitHubContext(path)),
        { target, expected: remoteCancelled },
      );
      if (outcome.ok && options.autostash && outcome.output?.endsWith(AUTOSTASH_KEPT)) {
        toastStore.warning(AUTOSTASH_KEPT, undefined, 0);
      }
      return noteRemoteCancelled("Pull", outcome);
    },
    pullRebaseConfig: async (): Promise<string | null> => {
      const session = activeSession();
      if (!session) return null;
      const value = await invokeFn<unknown>("cmd_pull_rebase_config", {
        repoPath: session.path,
      });
      return typeof value === "string" ? value : null;
    },
    listRepoConfig: async (): Promise<ConfigEntry[]> => {
      const session = activeSession();
      if (!session) return [];
      const raw = await invokeFn<unknown>("cmd_list_repo_config", {
        repoPath: session.path,
      });
      return parseConfigEntries(raw);
    },
    setRepoConfig: async (key: string, value: string) =>
      runMutating(
        "config-set",
        key,
        (path) => invokeFn("cmd_set_repo_config", { repoPath: path, key, value }),
        { skipRefresh: true },
      ),
    unsetRepoConfig: async (key: string) =>
      runMutating(
        "config-unset",
        key,
        (path) => invokeFn("cmd_unset_repo_config", { repoPath: path, key }),
        { skipRefresh: true },
      ),
    readGitExclude: async (): Promise<string> => {
      const session = activeSession();
      if (!session) return "";
      const raw = await invokeFn<unknown>("cmd_read_git_exclude", {
        repoPath: session.path,
      });
      return typeof raw === "string" ? raw : "";
    },
    writeGitExclude: async (content: string) =>
      runMutating(
        "git-exclude",
        ".git/info/exclude",
        (path) => invokeFn("cmd_write_git_exclude", { repoPath: path, content }),
      ),
    sparseCheckoutStatus: async (): Promise<SparseCheckoutStatus> => {
      const session = activeSession();
      if (!session) return { ...EMPTY_SPARSE_STATUS, paths: [] };
      const raw = await invokeFn<unknown>("cmd_sparse_checkout_status", {
        repoPath: session.path,
      });
      return parseSparseCheckoutStatus(raw);
    },
    sparseCheckoutSet: async (paths: string[]) =>
      runMutating<SparseCheckoutStatus>(
        "sparse-checkout-set",
        paths.length > 0 ? paths.join(", ") : "root files only",
        (path) => invokeFn("cmd_sparse_checkout_set", { repoPath: path, paths }),
      ),
    sparseCheckoutAdd: async (paths: string[]) =>
      runMutating<SparseCheckoutStatus>(
        "sparse-checkout-add",
        paths.join(", "),
        (path) => invokeFn("cmd_sparse_checkout_add", { repoPath: path, paths }),
      ),
    sparseCheckoutDisable: async () =>
      runMutating<SparseCheckoutStatus>(
        "sparse-checkout-disable",
        "full checkout",
        (path) => invokeFn("cmd_sparse_checkout_disable", { repoPath: path }),
      ),
    cancelHooks: async (): Promise<number> => {
      const session = activeSession();
      if (!session) return 0;
      const stopped = await invokeFn<unknown>("cmd_cancel_git_hooks", {
        repoPath: session.path,
      });
      return typeof stopped === "number" ? stopped : 0;
    },
    /** Stops the fetch, pull or push in flight here; a commit's hooks keep running. */
    cancelRemote: async (): Promise<number> => {
      const session = activeSession();
      if (!session) return 0;
      const stopped = await invokeFn<unknown>("cmd_cancel_git_hooks", {
        repoPath: session.path,
        remote: true,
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
    setAutoFetch: (path: string, setting: AutoFetchSetting) =>
      keepAutoFetchPrefs(withAutoFetchSetting(autoFetchPrefs, path, setting)),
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
      /** What the person agreed to: the push is refused when `branch` goes anywhere else by now. */
      confirmed?: PushDestination,
      options?: PushOptions,
    ): Promise<MutationOutcome> => {
      const session = target === undefined ? activeSession() : undefined;
      const refused: MutationTarget | null =
        target !== undefined ? target : session ? { tabId: session.id, path: session.path } : null;
      const run = async (
        shown: ShownFindings | null,
        at: MutationTarget | null | undefined,
      ): Promise<MutationOutcome> => {
        const outcome = await runMutating(
          force ? "push-force" : "push",
          [remote, branch].filter(Boolean).join(" ") || "upstream",
          (path) =>
            invokeFn("cmd_push", {
              repoPath: path,
              remote,
              branch,
              force,
              ...(options ? { options } : {}),
              ...(shown ? { shownFindings: shown } : {}),
              ...(confirmed ? { confirmed } : {}),
            }).then(dropGitHubContext(path)),
          {
            target: at,
            expected: (err) => remoteCancelled(err) || secretScanRefused(err),
          },
        );
        return offerPushPastSecretScan(noteRemoteCancelled("Push", outcome), (seen) => run(seen, refused));
      };
      return run(null, target);
    },
    reportIssue: async (
      title: string,
      body: string,
      labels: string[],
      target: { repository: string; repoPath?: string },
    ): Promise<MutationOutcome<string>> => {
      const create = (path: string) =>
        invokeFn("cmd_github_create_issue", { repoPath: path, title, body, labels, repository: target.repository }).catch((error: unknown) => {
          throw explainRefusal(error, changePage(target.repository, { kind: "issue" }));
        });
      const label = title.slice(0, 80);
      if (target.repoPath === undefined) return runMutating<string>("issue-report", label, create);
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
    pushTag: async (
      remote: string,
      tagName: string,
      target?: MutationTarget | null,
    ): Promise<MutationOutcome> => {
      const session = target === undefined ? activeSession() : undefined;
      const refused: MutationTarget | null =
        target !== undefined ? target : session ? { tabId: session.id, path: session.path } : null;
      const run = async (
        shown: ShownFindings | null,
        at: MutationTarget | null | undefined,
      ): Promise<MutationOutcome> => {
        const outcome = await runMutating(
          "tag-push",
          `${remote} ${tagName}`,
          (path) =>
            invokeFn("cmd_push_tag", {
              repoPath: path,
              remote,
              tagName,
              ...(shown ? { shownFindings: shown } : {}),
            }).then(dropGitHubContext(path)),
          {
            target: at,
            expected: (err) => remoteCancelled(err) || secretScanRefused(err),
          },
        );
        return offerPushPastSecretScan(noteRemoteCancelled("Push", outcome), (seen) => run(seen, refused));
      };
      return run(null, target);
    },
    deleteRemoteTag: async (
      remote: string,
      tagName: string,
      target?: MutationTarget | null,
    ): Promise<MutationOutcome> =>
      noteRemoteCancelled(
        "Delete",
        await runMutating(
          "tag-delete-remote",
          `${remote} ${tagName}`,
          (path) =>
            invokeFn("cmd_delete_remote_tag", { repoPath: path, remote, tagName }).then(dropGitHubContext(path)),
          { target, expected: remoteCancelled },
        ),
      ),
    // `shown` only from the release pane's "Publish anyway" button, under the
    // `secret_scan_blocked` refusal of this tag's push it is taken from.
    publishRelease: async (
      tag: string,
      message: string,
      shown: ShownFindings | null = null,
      signOptions?: TagSignOptions,
    ) => {
      const sign = signOptions?.sign === true;
      const signingKey = signOptions?.signingKey?.trim() || undefined;
      return runMutating<ReleasePublishResult>("release-publish", tag, (path) =>
        invokeFn("cmd_publish_release", {
          repoPath: path,
          tag,
          message,
          ...(shown ? { shownFindings: shown } : {}),
          ...(sign ? { sign: true } : {}),
          ...(signingKey ? { signingKey } : {}),
        }),
      );
    },
    stashSave: async (
      message?: string,
      stashOptions?: StashSaveOptions,
      target?: MutationTarget | null,
    ) =>
      runMutating(
        "stash",
        message ?? "",
        (path) =>
          invokeFn("cmd_stash_save", { repoPath: path, message, options: stashOptions }),
        { target },
      ),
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
    // `seq` names the operation a toast is about; without it, the latest one.
    undoLastOp: async (target?: MutationTarget | null, seq?: number): Promise<MutationOutcome<OpUndoOutcome>> =>
      runOpUndoOrRedo("undo", target, seq),
    redoLastOp: async (target?: MutationTarget | null, seq?: number): Promise<MutationOutcome<OpUndoOutcome>> =>
      runOpUndoOrRedo("redo", target, seq),
  };

  function refreshLatestOp(target: MutationTarget | null): Promise<void> {
    const session = target ? resolveTarget(target) : activeSession();
    if (!session) return Promise.resolve();
    const { id, generation, path } = session;
    return invokeFn<LatestOpSnapshot | null>("cmd_latest_op_snapshot", { repoPath: path })
      .then((value) => {
        const latestOp = value && typeof value.seq === "number" ? value : null;
        applyToSession(id, generation, { latestOp });
      })
      .catch(() => {});
  }

  /**
   * Says `summary`, with an Undo (or Redo) for snapshot `seq` and no other. The
   * toast outlives the moment it was true in: a later operation, here or by an
   * agent, makes another snapshot the latest. Without a `seq` it offers nothing.
   */
  function offerOpUndoToast(
    summary: string,
    target: MutationTarget | null,
    seq: number | undefined,
    label: "Undo" | "Redo" = "Undo",
  ): void {
    if (seq === undefined) {
      toastStore.success(summary);
      return;
    }
    toastStore.success(summary, {
      label,
      onClick: async () => {
        const done = await (label === "Undo" ? store.undoLastOp(target, seq) : store.redoLastOp(target, seq));
        if (!done.ok && done.error && !done.surfaced) {
          toastStore.error(done.error);
        }
        return done.ok;
      },
    });
  }

  async function runOpUndoOrRedo(
    kind: "undo" | "redo",
    target?: MutationTarget | null,
    seq?: number,
  ): Promise<MutationOutcome<OpUndoOutcome>> {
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
    const resolvedTarget: MutationTarget = { tabId: session.id, path: session.path };
    let latest: LatestOpSnapshot | null;
    try {
      latest = await invokeFn<LatestOpSnapshot | null>("cmd_latest_op_snapshot", {
        repoPath: session.path,
      });
    } catch (err: unknown) {
      return {
        ok: false as const,
        error: describeError(err, "repo"),
        cause: err,
        surfaced: false,
      };
    }
    if (seq !== undefined && latest?.seq !== seq) {
      return {
        ok: false as const,
        error: "Another Git operation ran since, so nothing was changed.",
        surfaced: false,
      };
    }
    // The latest snapshot of an undo goes back to before that undo: only Redo
    // may use it, or a second Undo would apply the operation again.
    if (!latest || latest.is_redo !== (kind === "redo")) {
      return {
        ok: false as const,
        error: kind === "redo" ? "Nothing to redo." : "No Git operation to undo.",
        surfaced: false,
      };
    }
    const verb = kind === "redo" ? "Redo" : "Undo";
    if (latest.changed_since.length > 0) {
      const confirmed = await askConfirm({
        title: `${verb} ${latest.label}?`,
        message: describeRefsSince(latest),
        confirmLabel: `${verb} anyway`,
        destructive: true,
      });
      if (!confirmed) {
        return { ok: false as const, surfaced: true };
      }
    }
    const actionKind = kind === "redo" ? "redo-op" : "undo-op";
    const plan: OpUndoPlan = {
      seq: latest.seq,
      expected_refs: latest.expected_refs,
      confirm_dirty: false,
      reviewed_since: latest.changed_since,
    };
    let outcome = await runMutating<OpUndoOutcome>(
      actionKind,
      latest.label,
      (path) => invokeFn("cmd_undo_op_snapshot", { repoPath: path, plan }),
      { target: resolvedTarget, expected: isDirtyWorktreeUndoRefusal },
    );
    if (!outcome.ok && isDirtyWorktreeUndoRefusal(outcome.cause)) {
      const confirmed = await askConfirm({
        title: `${verb} ${latest.label}?`,
        message:
          "The working tree has uncommitted changes that would be overwritten. Allow this operation to discard uncommitted changes?",
        confirmLabel: `${verb} anyway`,
        destructive: true,
      });
      if (!confirmed) {
        return { ok: false as const, surfaced: true };
      }
      outcome = await runMutating<OpUndoOutcome>(
        actionKind,
        latest.label,
        (path) =>
          invokeFn("cmd_undo_op_snapshot", {
            repoPath: path,
            plan: { ...plan, confirm_dirty: true },
          }),
        { target: resolvedTarget },
      );
    }
    if (outcome.ok) {
      const summary = [`${kind === "redo" ? "Redid" : "Undid"} ${latest.label}`, ...(outcome.output?.kept ?? [])].join(". ");
      announcePolite(summary);
      offerOpUndoToast(summary, resolvedTarget, outcome.output?.pre_undo_seq, kind === "redo" ? "Undo" : "Redo");
    }
    return outcome;
  }

  return store;
}

// A detached popout opens one repository; it reads the saved workspace but
// never writes it back over the main window's.
const isPopoutWindow =
  typeof window !== "undefined" && parsePopoutQuery(window.location?.search ?? "") !== null;

export const repoStore = createRepoStore({ persistWorkspace: !isPopoutWindow });
/** `repoStore.currentPath`, importable as a store of its own. */
export const currentRepoPath = repoStore.currentPath;
/** `repoStore.repoStatusViewState`, importable as a store of its own. */
export const repoStatusViewState = repoStore.repoStatusViewState;
