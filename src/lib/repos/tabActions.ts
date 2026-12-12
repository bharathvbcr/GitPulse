import { get } from "svelte/store";
import type { createCommitDraftStore } from "../stores/commitDraftStore";
import type { InvokeFn } from "../stores/graphStore";
import { harnessStore } from "../stores/harnessStore";
import { interfaceStore } from "../stores/interfaceStore";
import { askConfirm as defaultAskConfirm } from "../stores/modalStore";
import { describeError } from "../ui/copy/describeFailure";
import { sanitizeHistoryList, type HistoryList } from "../views/historyList";
import { collapsedInactiveGroups, explicitlyExpandedGroups } from "./groupState";
import {
  repositoryTrustRefused,
  type createHydrationController,
} from "./hydration";
import { identityKey, sameRepo, type PathIdentityOptions } from "./paths";
import {
  emptyWorkspace,
  loadPersistedWorkspace,
  type StorageLike,
  type ViewTab,
} from "./persist";
import {
  createSession,
  project,
  type createProjectionCache,
} from "./projection";
import { familyFromCommonDir } from "./repoFamily";
import { requestRepositoryTrust as defaultRequestTrust, revokeCopy, type TrustPreview } from "./repositoryTrust";
import type { createSessionBook } from "./sessionBook";
import { expandedStacks, lastUsedCheckouts } from "./stackState";
import type { createStatusPoller } from "./statusPoller";
import type {
  InternalState,
  MutationTarget,
  RepoSession,
  RepoStoreDeps,
  ResolvedRepo,
} from "./storeTypes";
import {
  activationStops,
  canMoveUnit,
  cycleStop,
  jumpTargetIndex,
  moveUnit,
  moveUnitToEdge,
  unitForTab,
} from "./stripNav";
import { type TabColor } from "./tabColors";
import {
  computeTabLayout,
  normalizeGroupName,
  type GroupingOptions,
  type StackingOptions,
} from "./tabGroups";
import {
  activateTab as activateWorkspaceTab,
  arrangeTabs as arrangeWorkspaceTabs,
  closeTab as closeWorkspaceTab,
  collapseAllGroups as collapseWorkspaceAllGroups,
  collapseInactiveGroups as collapseWorkspaceInactiveGroups,
  expandAllGroups as expandWorkspaceAllGroups,
  groupByParentFolder as groupWorkspaceByParentFolder,
  isGroupCollapsed as isWorkspaceGroupCollapsed,
  MAX_OPEN_TABS,
  moveTabTo as moveWorkspaceTabTo,
  openTab as openWorkspaceTab,
  parentFolderGroup,
  pinTab as pinWorkspaceTab,
  removeRecent as removeWorkspaceRecent,
  renameGroup as renameWorkspaceGroup,
  restoreGroupColors,
  setGroupCollapsed as setWorkspaceGroupCollapsed,
  setGroupColor as setWorkspaceGroupColor,
  setTabColor as setWorkspaceTabColor,
  setTabGroup as setWorkspaceTabGroup,
  toggleGroupCollapsed as toggleWorkspaceGroupCollapsed,
  ungroupTabs as ungroupWorkspaceTabs,
  type TabRecord,
  type WorkspaceTabs,
} from "./tabModel";
import { confirmTerminalLoss } from "./terminalLoss";
import type { createWatchCoordinator } from "./watchCoordinator";
import { WATCH_PARKED } from "./watchState";
import {
  createBackgroundWarmingController,
  selectWarmingQueue,
  type WarmStepGuard,
  type WarmStepResult,
} from "./backgroundWarming";

/** What a person reads when a tab cannot be opened at all. */
export function openRefusalMessage(reason: "invalid" | "capacity"): string {
  return reason === "capacity"
    ? `Too many open repositories (max ${MAX_OPEN_TABS}). Close a tab to open another.`
    : "Invalid repository path";
}

export type TabSessionPatch =
  | Partial<RepoSession>
  | ((current: RepoSession) => Partial<RepoSession>);

export interface TabActionsDeps {
  invoke: InvokeFn;
  storage: StorageLike | null;
  options: PathIdentityOptions;
  graph: NonNullable<RepoStoreDeps["graph"]>;
  terminals: NonNullable<RepoStoreDeps["terminals"]>;
  projection: ReturnType<typeof createProjectionCache>;
  sessionBook: ReturnType<typeof createSessionBook>;
  commitDrafts: ReturnType<typeof createCommitDraftStore>;
  watchCoordinator: Pick<
    ReturnType<typeof createWatchCoordinator>,
    | "noteTabActivated"
    | "admitWatch"
    | "hasWatch"
    | "acquireWatch"
    | "unwatch"
    | "refreshOwedFor"
    | "onActivated"
  >;
  hydration: Pick<
    ReturnType<typeof createHydrationController>,
    "resolvePath" | "resolvedFields" | "snapshotIsFresh" | "hydrate"
  > & Partial<Pick<ReturnType<typeof createHydrationController>, "cancelStatus">>;
  statusPoller: Pick<
    ReturnType<typeof createStatusPoller>,
    "ensure" | "stop" | "rearm" | "resetDuration"
  >;
  getInternal(): InternalState;
  setWorkspaceError(error: string | null): void;
  setSessions(sessions: Record<string, RepoSession>): void;
  replaceWorkspace(next: WorkspaceTabs): void;
  putSession(session: RepoSession): void;
  activeSession(): RepoSession | undefined;
  applyToSession(id: string, generation: number, patchOrFn: TabSessionPatch): boolean;
  bumped(session: RepoSession): RepoSession;
  resolveTarget(target: MutationTarget): RepoSession | null;
  syncFilterFromSession(session: RepoSession | undefined): void;
  revealGraph(session: RepoSession | undefined): void;
  publish(): void;
  holdPublish(): () => void;
  commitEdit(closed?: readonly string[]): void;
  flushPersist(force?: boolean): void;
  suspendPersist(): () => void;
  resetLoadedWorkspace(epoch: number): void;
  getOpenEpoch(): number;
  bumpOpenEpoch(): number;
  setError(error: string | null): void;
  askConfirm?: typeof defaultAskConfirm;
  requestRepositoryTrust?: typeof defaultRequestTrust;
  forgetRepository?: (path: string) => void;
  warming?: RepoStoreDeps["warming"];
}

/**
 * Owns repository tab lifecycle (open, activate, close/prune, trust, strip
 * navigation, grouping, recents, workspace restore, and mutation target lookup).
 */
export function createTabActions(deps: TabActionsDeps) {
  const {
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
    statusPoller,
  } = deps;
  const { familyUnknown } = sessionBook;
  const askConfirmFn = deps.askConfirm ?? defaultAskConfirm;
  const requestTrustFn = deps.requestRepositoryTrust ?? defaultRequestTrust;
  const forgetRepositoryFn =
    deps.forgetRepository ?? ((path: string) => harnessStore.forgetRepository(path));

  let shortcutLocked = false;
  /** Tabs seeded as parked shells during restore that have not yet resolved via `cmd_resolve_repo`. */
  const unresolvedTabs = new Set<string>();
  type ShellResolveOutcome =
    | { status: "resolved"; resolved: ResolvedRepo }
    | { status: "trust_required"; message: string }
    | { status: "error"; message: string };
  /** Deduplicates concurrent `cmd_resolve_repo` calls for the same tab (e.g. warming preempted by activation). */
  const inflightResolves = new Map<string, Promise<ShellResolveOutcome>>();

  function resolveShell(id: string, rawPath: string): Promise<ShellResolveOutcome> {
    const existing = inflightResolves.get(id);
    if (existing) return existing;
    const flight: Promise<ShellResolveOutcome> = hydration
      .resolvePath(rawPath)
      .then((resolved): ShellResolveOutcome => ({ status: "resolved", resolved }))
      .catch((err: unknown): ShellResolveOutcome => {
        const message = describeError(err, "repo");
        if (repositoryTrustRefused(err)) {
          return { status: "trust_required", message };
        }
        return { status: "error", message };
      })
      .finally(() => {
        if (inflightResolves.get(id) === flight) inflightResolves.delete(id);
      });
    inflightResolves.set(id, flight);
    return flight;
  }

  function applyResolvedShell(
    id: string,
    expectedGeneration: number,
    resolved: ResolvedRepo,
  ): RepoSession | null {
    const live = deps.getInternal().sessions[id];
    if (!live || live.generation !== expectedGeneration) return null;
    unresolvedTabs.delete(id);
    const canonicalId = identityKey(resolved.path, options) || id;

    if (canonicalId === id) {
      const fields = hydration.resolvedFields(id, resolved);
      if (fields.path !== live.path) {
        const ws = deps.getInternal().workspace;
        const tabIndex = ws.tabs.findIndex((tab) => tab.id === id);
        if (tabIndex >= 0 && ws.tabs[tabIndex].path !== fields.path) {
          const nextTabs = ws.tabs.slice();
          nextTabs[tabIndex] = { ...nextTabs[tabIndex], path: fields.path };
          deps.replaceWorkspace({ ...ws, tabs: nextTabs });
        }
      }
      deps.applyToSession(id, expectedGeneration, {
        ...fields,
        error: null,
        trustRequired: false,
        missing: false,
      });
      return deps.getInternal().sessions[id] ?? null;
    }

    // The restored path resolved to a different canonical repository identity
    // (e.g. symlink or subdirectory). Rekey this tab/session to `canonicalId`,
    // or merge into an already-open tab for that canonical repository so two
    // tabs never share one repository identity.
    const ws = deps.getInternal().workspace;
    const fields = hydration.resolvedFields(canonicalId, resolved);
    familyUnknown.delete(id);
    unresolvedTabs.delete(canonicalId);
    warming.rekey(id, canonicalId);
    graph.evict(live.path);
    sessionBook.forget(id, live.path);

    const replaceAliasPath = (list: readonly string[], replacement: string | null): string[] => {
      const seen = new Set<string>();
      const out: string[] = [];
      for (const item of list) {
        const itemKey = identityKey(item, options);
        const candidate = itemKey === id ? replacement : item;
        if (!candidate) continue;
        const candidateKey = identityKey(candidate, options);
        if (!candidateKey || seen.has(candidateKey)) continue;
        seen.add(candidateKey);
        out.push(candidate);
      }
      return out;
    };

    const aliasTab = ws.tabs.find((tab) => tab.id === id);
    const existingCanonical = ws.tabs.find((tab) => tab.id === canonicalId);
    const nextSessions = { ...deps.getInternal().sessions };
    delete nextSessions[id];

    if (existingCanonical) {
      const mergedPinned = existingCanonical.pinned || aliasTab?.pinned === true;
      const nextTabs = ws.tabs
        .filter((tab) => tab.id !== id)
        .map((tab) =>
          tab.id === canonicalId
            ? { ...tab, path: fields.path, pinned: mergedPinned }
            : tab,
        );
      const liveGroups = new Set(
        nextTabs
          .map((tab) => normalizeGroupName(tab.group))
          .filter((group): group is string => group !== null),
      );
      const nextActiveId = ws.activeId === id ? canonicalId : ws.activeId;
      let collapsedGroups = (ws.collapsedGroups ?? []).filter((group) => liveGroups.has(group));
      if (nextActiveId === canonicalId && existingCanonical.group && !mergedPinned) {
        collapsedGroups = collapsedGroups.filter((group) => group !== existingCanonical.group);
      }
      const groupColors = (ws.groupColors ?? []).filter((entry) => liveGroups.has(entry.group));
      deps.replaceWorkspace({
        ...ws,
        tabs: nextTabs,
        activeId: nextActiveId,
        recents: replaceAliasPath(ws.recents, null),
        lastClosed: replaceAliasPath(ws.lastClosed, null),
        collapsedGroups,
        groupColors,
      });
      const targetSession = nextSessions[canonicalId];
      if (targetSession) {
        nextSessions[canonicalId] = {
          ...targetSession,
          ...fields,
          pinned: mergedPinned,
          error: null,
          trustRequired: false,
          missing: false,
        };
      } else {
        commitDrafts.move(id, canonicalId);
        nextSessions[canonicalId] = {
          ...live,
          id: canonicalId,
          ...fields,
          pinned: mergedPinned,
          error: null,
          trustRequired: false,
          missing: false,
        };
      }
      deps.setSessions(nextSessions);
      deps.publish();
      return deps.getInternal().sessions[canonicalId] ?? null;
    }

    const nextTabs = ws.tabs.map((tab) =>
      tab.id === id ? { ...tab, id: canonicalId, path: fields.path } : tab,
    );
    commitDrafts.move(id, canonicalId);
    deps.replaceWorkspace({
      ...ws,
      tabs: nextTabs,
      activeId: ws.activeId === id ? canonicalId : ws.activeId,
      recents: replaceAliasPath(ws.recents, fields.path),
      lastClosed: replaceAliasPath(ws.lastClosed, fields.path),
    });
    nextSessions[canonicalId] = {
      ...live,
      id: canonicalId,
      ...fields,
      error: null,
      trustRequired: false,
      missing: false,
    };
    deps.setSessions(nextSessions);
    deps.publish();
    return deps.getInternal().sessions[canonicalId] ?? null;
  }

  async function warmBackgroundTab(
    id: string,
    guard: WarmStepGuard,
  ): Promise<WarmStepResult> {
    if (guard.isCancelled()) return "cancelled";
    if (guard.isPausedByPressure() || guard.isPreempted()) return "paused";

    const initial = deps.getInternal().sessions[id];
    if (
      !initial ||
      deps.getInternal().workspace.activeId === id ||
      initial.hasHydrated ||
      initial.trustRequired ||
      initial.missing ||
      initial.error !== null
    ) {
      return "done";
    }
    let targetId = id;
    let generation = initial.generation;

    if (unresolvedTabs.has(id)) {
      if (guard.isPausedByPressure() || guard.isPreempted()) return "paused";
      if (guard.isCancelled()) return "cancelled";
      const outcome = await resolveShell(id, initial.path);
      if (guard.isCancelled()) return "cancelled";
      const afterResolve = deps.getInternal().sessions[id];
      if (
        !afterResolve ||
        afterResolve.generation !== generation ||
        deps.getInternal().workspace.activeId === id
      ) {
        return "cancelled";
      }
      if (outcome.status === "trust_required") {
        unresolvedTabs.delete(id);
        deps.applyToSession(id, generation, {
          isLoading: false,
          error: outcome.message,
          trustRequired: true,
        });
        return "done";
      }
      if (outcome.status === "error") {
        deps.applyToSession(id, generation, {
          isLoading: false,
          error: outcome.message,
        });
        return "done";
      }
      const applied = applyResolvedShell(id, generation, outcome.resolved);
      if (!applied) return "cancelled";
      targetId = applied.id;
      generation = applied.generation;
    }

    if (guard.isCancelled()) return "cancelled";
    if (guard.isPausedByPressure() || guard.isPreempted()) return "paused";

    const beforeWatch = deps.getInternal().sessions[targetId];
    if (
      !beforeWatch ||
      beforeWatch.generation !== generation ||
      deps.getInternal().workspace.activeId === targetId ||
      beforeWatch.hasHydrated ||
      beforeWatch.trustRequired ||
      beforeWatch.missing ||
      beforeWatch.error !== null
    ) {
      return "done";
    }

    if (!watchCoordinator.admitWatch(targetId, false).admitted) {
      deps.applyToSession(targetId, generation, { watch: WATCH_PARKED, isLoading: false });
      return "done";
    }
    await watchCoordinator.acquireWatch(targetId, beforeWatch.path, false);

    if (guard.isCancelled()) return "cancelled";
    if (guard.isPausedByPressure() || guard.isPreempted()) return "paused";

    const beforeHydrate = deps.getInternal().sessions[targetId];
    if (
      !beforeHydrate ||
      beforeHydrate.generation !== generation ||
      deps.getInternal().workspace.activeId === targetId ||
      beforeHydrate.hasHydrated ||
      beforeHydrate.trustRequired ||
      beforeHydrate.missing ||
      beforeHydrate.error !== null
    ) {
      return "done";
    }

    if (!watchCoordinator.hasWatch(targetId)) {
      deps.applyToSession(targetId, generation, { watch: WATCH_PARKED, isLoading: false });
      return "done";
    }

    await hydration.hydrate(targetId, beforeHydrate.path, generation);
    return "done";
  }

  const warming = createBackgroundWarmingController({
    warmTab: warmBackgroundTab,
    pressure: deps.warming?.pressure,
    scheduleIdle: deps.warming?.scheduleIdle,
    startDelayMs: deps.warming?.startDelayMs,
    stepGapMs: deps.warming?.stepGapMs,
  });

  function familyOfTab(id: string) {
    return familyFromCommonDir(deps.getInternal().sessions[id]?.commonDir, options);
  }

  /**
   * Seats a newly opened checkout with the open checkouts of its repository:
   * in their group, just after the last of them.
   */
  function placeBesideFamily(
    id: string,
    commonDir: string | null | undefined,
    explicitGroup: boolean,
    activate: boolean,
  ): void {
    const family = familyFromCommonDir(commonDir, options);
    if (!family) return;
    let ws = deps.getInternal().workspace;
    const members = ws.tabs.filter(
      (tab) => tab.id !== id && familyOfTab(tab.id)?.key === family.key,
    );
    if (members.length === 0) return;
    if (!explicitGroup) {
      const lastUsedId = lastUsedCheckouts().get(family.key);
      const anchor =
        members.find((tab) => tab.id === lastUsedId) ?? members[members.length - 1];
      const anchorGroup = anchor.group ?? null;
      const current = ws.tabs.find((tab) => tab.id === id);
      if (current && (current.group ?? null) !== anchorGroup) {
        ws = setWorkspaceTabGroup(ws, id, anchorGroup);
        if (activate && anchorGroup) {
          ws = setWorkspaceGroupCollapsed(ws, anchorGroup, false);
        }
      }
    }
    const from = ws.tabs.findIndex((tab) => tab.id === id);
    if (from < 0) return;
    const group = ws.tabs[from].group ?? null;
    let last = -1;
    ws.tabs.forEach((tab, index) => {
      if (tab.id === id || (tab.group ?? null) !== group) return;
      if (familyOfTab(tab.id)?.key === family.key) last = index;
    });
    if (last >= 0) ws = moveWorkspaceTabTo(ws, id, from > last ? last + 1 : last);
    if (ws !== deps.getInternal().workspace) deps.replaceWorkspace(ws);
  }

  function beginShortcut(): boolean {
    if (shortcutLocked) return false;
    shortcutLocked = true;
    queueMicrotask(() => {
      shortcutLocked = false;
    });
    return true;
  }

  function stripStacking(): StackingOptions {
    return {
      enabled: get(interfaceStore).stackWorktreeTabs,
      expanded: get(expandedStacks),
      lastUsed: lastUsedCheckouts(),
      identity: (path: string) => identityKey(path, options),
    };
  }

  function stripGrouping(): GroupingOptions {
    const iface = get(interfaceStore);
    return {
      collapseInactive: iface.collapseInactiveGroupTabs,
      collapsedInactiveGroups: get(collapsedInactiveGroups),
      expandedGroups: get(explicitlyExpandedGroups),
      keepActiveShells: !iface.collapseInactiveIncludeShells,
    };
  }

  function drawnLayout() {
    const projected = project(deps.getInternal(), options, projection);
    return computeTabLayout(
      projected.openTabs,
      projected.collapsedGroups,
      undefined,
      projected.groupColors,
      stripStacking(),
      stripGrouping(),
    );
  }

  async function releaseSession(id: string, path: string | null): Promise<void> {
    warming.remove(id);
    unresolvedTabs.delete(id);
    inflightResolves.delete(id);
    hydration.cancelStatus?.(id);
    sessionBook.forget(id, path);
    if (path === null) return;
    const stillOpen = Object.values(deps.getInternal().sessions).some((other) =>
      sameRepo(other.path, path, options),
    );
    if (!stillOpen) forgetRepositoryFn(path);
    graph.evict(path);
    await watchCoordinator.unwatch(path);
  }

  /**
   * Shared commit/prune/release/activate tail for all four tab-close routes:
   * `closeTab`, `closeOtherTabs`, `closeTabsToTheRight`, and `closeGroup`.
   */
  async function retireClosedTabs(opts: {
    nextWorkspace: WorkspaceTabs;
    closedTabs: readonly { id: string; path: string | null }[];
    closedPaths: readonly string[];
  }): Promise<void> {
    deps.commitEdit(opts.closedPaths);
    deps.replaceWorkspace(opts.nextWorkspace);
    const remaining = new Set(opts.nextWorkspace.tabs.map((tab) => tab.id));
    const sessions: Record<string, RepoSession> = {};
    for (const [key, session] of Object.entries(deps.getInternal().sessions)) {
      if (remaining.has(key)) sessions[key] = session;
    }
    deps.setSessions(sessions);
    statusPoller.stop();
    for (const tab of opts.closedTabs) {
      await releaseSession(tab.id, tab.path);
    }
    const revealed = deps.activeSession();
    if (revealed) {
      deps.putSession(deps.bumped(revealed));
      statusPoller.ensure();
    }
    deps.syncFilterFromSession(deps.activeSession());
    deps.publish();
    deps.revealGraph(deps.activeSession());
    deps.flushPersist();
  }

  async function grantTrust(id: string): Promise<boolean> {
    const current = deps.getInternal().sessions[id];
    if (!current?.trustRequired) return false;
    const trustedPath = await requestTrustFn(current.path, "Trust and Open", invokeFn);
    const live = deps.getInternal().sessions[id];
    if (!live?.trustRequired) return false;
    if (!trustedPath) return false;
    let granted: ReturnType<typeof hydration.resolvedFields>;
    try {
      granted = hydration.resolvedFields(id, await hydration.resolvePath(trustedPath));
    } catch (err: unknown) {
      const message = describeError(err, "repo");
      deps.applyToSession(id, live.generation, {
        isLoading: false,
        error: message,
        trustRequired: repositoryTrustRefused(err) || live.trustRequired,
      });
      return false;
    }
    const latest = deps.getInternal().sessions[id];
    if (!latest) return false;
    const path = granted.path;
    const activation = deps.bumped({ ...latest, ...granted });
    const onScreen = deps.getInternal().workspace.activeId === id;
    deps.putSession({ ...activation, isLoading: true });
    if (onScreen) {
      deps.syncFilterFromSession(activation);
      deps.revealGraph(activation);
    }
    deps.publish();
    await watchCoordinator.acquireWatch(id, path, onScreen);
    if (onScreen) {
      watchCoordinator.onActivated(path);
      await watchCoordinator.noteTabActivated(path);
    }
    await hydration.hydrate(id, path, activation.generation);
    const after = deps.getInternal().sessions[id];
    if (after && after.generation === activation.generation && !after.trustRequired) {
      statusPoller.ensure();
      deps.flushPersist();
    }
    return true;
  }

  async function openRepo(
    rawPath: string,
    extras: {
      allowBroken?: boolean;
      onReady?: (canonicalPath: string) => void;
      activate?: boolean;
      pinned?: boolean;
      group?: string | null;
      color?: TabColor | null;
      keepEpoch?: boolean;
      skipHydrate?: boolean;
      deferTrust?: boolean;
      restore?: {
        viewTab?: ViewTab;
        viewSections?: Record<string, string>;
        historyList?: HistoryList;
        searchQuery?: string;
        selectedBranch?: string | null;
        terminalOpen?: boolean;
      };
    } = {},
  ): Promise<boolean> {
    const requestId =
      extras.activate === false ? deps.getOpenEpoch() : deps.bumpOpenEpoch();
    deps.setWorkspaceError(null);
    let resolved: ResolvedRepo | null = null;
    let deferredTrustMessage: string | null = null;
    try {
      resolved = await hydration.resolvePath(rawPath);
    } catch (err: unknown) {
      const message = describeError(err, "repo");
      const refused = repositoryTrustRefused(err);
      if (refused && !extras.deferTrust) {
        try {
          const trustedPath = await requestTrustFn(rawPath, "Trust and Open", invokeFn);
          if (!trustedPath) return false;
          resolved = await hydration.resolvePath(trustedPath);
        } catch (trustError: unknown) {
          deps.setWorkspaceError(describeError(trustError, "repo"));
          deps.publish();
          return false;
        }
      } else if (refused) {
        deferredTrustMessage = message;
      } else if (!extras.allowBroken) {
        deps.setWorkspaceError(describeError(err, "repo"));
        deps.publish();
        return false;
      }
    }
    const path = resolved?.path ?? rawPath;
    const activate = extras.activate === false ? false : requestId === deps.getOpenEpoch();
    let workspace = deps.getInternal().workspace;
    let carriedSession: RepoSession | undefined;
    let carriedId: string | undefined;
    const rawKey = identityKey(rawPath, options);
    const canonicalKey = identityKey(path, options);
    if (resolved && rawKey && canonicalKey && rawKey !== canonicalKey) {
      const aliases = workspace.tabs.filter(
        (tab) => tab.id !== canonicalKey && identityKey(tab.path, options) === rawKey,
      );
      if (aliases.length > 0) {
        const aliasIds = new Set(aliases.map((tab) => tab.id));
        const aliasPaths = new Map(aliases.map((tab) => [tab.id, tab.path]));
        for (const alias of aliases) {
          if (deps.getInternal().sessions[alias.id]) {
            carriedSession = deps.getInternal().sessions[alias.id];
            carriedId = alias.id;
          }
          graph.evict(alias.path);
        }
        workspace = {
          ...workspace,
          tabs: workspace.tabs.filter((tab) => !aliasIds.has(tab.id)),
          activeId:
            workspace.activeId !== null && aliasIds.has(workspace.activeId)
              ? canonicalKey
              : workspace.activeId,
          recents: workspace.recents.filter(
            (item) => identityKey(item, options) !== rawKey,
          ),
          lastClosed: workspace.lastClosed.filter(
            (item) => identityKey(item, options) !== rawKey,
          ),
        };
        const sessions = { ...deps.getInternal().sessions };
        for (const id of aliasIds) {
          delete sessions[id];
          sessionBook.forget(id, aliasPaths.get(id) ?? null);
        }
        deps.setSessions(sessions);
      }
    }
    const hadCanonical = workspace.tabs.some((tab) => tab.id === canonicalKey);
    const carriedPinned = hadCanonical ? undefined : carriedSession?.pinned;
    const opened = openWorkspaceTab(workspace, path, options, {
      pinned: extras.pinned ?? carriedPinned,
      activate,
      ...(extras.group !== undefined ? { group: extras.group } : {}),
      ...(extras.color !== undefined ? { color: extras.color } : {}),
    });
    if (!opened.ok) {
      deps.setWorkspaceError(openRefusalMessage(opened.reason));
      deps.publish();
      return false;
    }
    if (!extras.keepEpoch && opened.created) deps.commitEdit();
    deps.replaceWorkspace({
      ...opened.workspace,
      lastClosed: opened.workspace.lastClosed.filter(
        (item) => !sameRepo(item, path, options),
      ),
    });
    if (opened.created && !extras.keepEpoch) {
      placeBesideFamily(
        opened.id,
        resolved?.common_dir,
        extras.group !== undefined,
        activate,
      );
    }
    const existing = deps.getInternal().sessions[opened.id];
    const fromResolve = resolved ? hydration.resolvedFields(opened.id, resolved) : null;
    if (!resolved && !existing?.commonDir) familyUnknown.add(opened.id);
    const fallbackError =
      deferredTrustMessage ??
      deps.getInternal().workspaceError ??
      "Repository is unavailable";
    const session = existing
      ? {
          ...deps.bumped(existing),
          path,
          name: fromResolve?.name ?? existing.name,
          isBare: fromResolve?.isBare ?? existing.isBare,
          commonDir: fromResolve ? fromResolve.commonDir : existing.commonDir,
          pinned:
            opened.workspace.tabs.find((tab) => tab.id === opened.id)?.pinned ??
            existing.pinned,
          isLoading: resolved ? !existing.hasHydrated : false,
          error: resolved ? null : fallbackError,
          trustRequired: resolved
            ? false
            : deferredTrustMessage !== null || existing.trustRequired,
        }
      : createSession(
          {
            id: opened.id,
            path,
            pinned: (extras.pinned ?? carriedPinned) === true,
          },
          {
            name: fromResolve?.name,
            isBare: fromResolve?.isBare,
            commonDir: fromResolve?.commonDir ?? null,
            activeTab: extras.restore?.viewTab ?? carriedSession?.activeTab,
            viewSections: extras.restore?.viewSections ?? carriedSession?.viewSections,
            historyList: extras.restore?.historyList ?? carriedSession?.historyList,
            searchQuery: extras.restore?.searchQuery ?? carriedSession?.searchQuery,
            selectedBranch:
              extras.restore?.selectedBranch ?? carriedSession?.selectedBranch,
            terminalOpen: extras.restore?.terminalOpen ?? carriedSession?.terminalOpen,
            isAmending: carriedSession?.isAmending ?? false,
            isLoading: Boolean(resolved),
            error: resolved
              ? null
              : deferredTrustMessage ?? "Repository is unavailable",
            trustRequired: deferredTrustMessage !== null,
          },
        );
    if (!existing && carriedId !== undefined) commitDrafts.move(carriedId, opened.id);
    if (resolved) {
      unresolvedTabs.delete(opened.id);
      warming.remove(opened.id);
    }
    deps.putSession(session);
    const shouldPresent = activate && deps.getInternal().workspace.activeId === opened.id;
    if (shouldPresent) {
      deps.syncFilterFromSession(session);
      graph.showRepo(session.path);
    }
    deps.publish();
    if (!resolved) return true;
    if (extras.skipHydrate && !shouldPresent) return true;
    await watchCoordinator.acquireWatch(opened.id, path, shouldPresent);
    if (shouldPresent && !extras.keepEpoch) {
      await watchCoordinator.noteTabActivated(path);
    }
    await hydration.hydrate(opened.id, path, session.generation);
    const latest = deps.getInternal().sessions[opened.id];
    if (
      shouldPresent &&
      latest &&
      deps.getInternal().workspace.activeId === opened.id
    ) {
      deps.revealGraph(latest);
    }
    if (
      shouldPresent &&
      requestId === deps.getOpenEpoch() &&
      latest &&
      latest.generation === session.generation &&
      !latest.error &&
      latest.activeTab === session.activeTab &&
      latest.viewSections === session.viewSections &&
      latest.selectedFilePath === session.selectedFilePath &&
      latest.selectedCommitId === session.selectedCommitId &&
      latest.selectedDiffPending === session.selectedDiffPending &&
      deps.getInternal().workspace.activeId === opened.id
    ) {
      extras.onReady?.(path);
    }
    statusPoller.ensure();
    deps.flushPersist();
    return true;
  }

  async function activateTab(id: string, extras: { force?: boolean } = {}): Promise<void> {
    deps.bumpOpenEpoch();
    const endPreempt = warming.preempt(id);
    try {
      const current = deps.getInternal().sessions[id];
      if (!extras.force && current?.trustRequired) {
        if (deps.getInternal().workspace.activeId !== id) {
          const next = activateWorkspaceTab(deps.getInternal().workspace, id);
          if (next === deps.getInternal().workspace) return;
          deps.replaceWorkspace(next);
        }
        deps.syncFilterFromSession(current);
        deps.publish();
        await grantTrust(id);
        return;
      }
      if (!extras.force && deps.getInternal().workspace.activeId === id) return;
      if (deps.getInternal().workspace.activeId !== id) {
        const next = activateWorkspaceTab(deps.getInternal().workspace, id);
        if (next === deps.getInternal().workspace) return;
        deps.replaceWorkspace(next);
      }
      const session = deps.getInternal().sessions[id];
      if (!session) {
        deps.publish();
        return;
      }
      if (session.trustRequired) {
        deps.syncFilterFromSession(session);
        deps.publish();
        return;
      }
      deps.syncFilterFromSession(session);
      const activation = deps.bumped(session);
      deps.putSession({ ...activation, isLoading: !session.hasHydrated, error: null });
      deps.publish();
      deps.revealGraph(activation);

      let activeId = id;
      let activePath = activation.path;
      let activeGeneration = activation.generation;
      if (unresolvedTabs.has(id)) {
        const outcome = await resolveShell(id, activation.path);
        const afterResolve = deps.getInternal().sessions[id];
        if (!afterResolve || afterResolve.generation !== activation.generation) return;
        if (deps.getInternal().workspace.activeId !== id) {
          deps.applyToSession(id, activation.generation, { isLoading: false });
          return;
        }
        if (outcome.status === "trust_required") {
          unresolvedTabs.delete(id);
          deps.applyToSession(id, activation.generation, {
            isLoading: false,
            error: outcome.message,
            trustRequired: true,
          });
          if (!extras.force) {
            await grantTrust(id);
          }
          return;
        }
        if (outcome.status === "error") {
          deps.applyToSession(id, activation.generation, {
            isLoading: false,
            error: outcome.message,
          });
          return;
        }
        const applied = applyResolvedShell(id, activation.generation, outcome.resolved);
        if (!applied) return;
        activeId = applied.id;
        activePath = applied.path;
        activeGeneration = applied.generation;
        if (activeId !== id) {
          warming.remove(activeId);
          deps.syncFilterFromSession(applied);
          deps.publish();
          deps.revealGraph(applied);
        } else if (activePath !== activation.path) {
          deps.revealGraph(applied);
        }
      }

      if (deps.getInternal().workspace.activeId !== activeId) {
        deps.applyToSession(activeId, activeGeneration, { isLoading: false });
        return;
      }

      const refreshOwed = watchCoordinator.refreshOwedFor(activePath);
      watchCoordinator.onActivated(activePath);
      statusPoller.resetDuration();
      statusPoller.rearm();
      if (!extras.force) await watchCoordinator.noteTabActivated(activePath);
      if (deps.getInternal().workspace.activeId !== activeId) {
        deps.applyToSession(activeId, activeGeneration, { isLoading: false });
        return;
      }
      await watchCoordinator.acquireWatch(activeId, activePath, true);
      if (deps.getInternal().workspace.activeId !== activeId) {
        deps.applyToSession(activeId, activeGeneration, { isLoading: false });
        return;
      }
      if (
        extras.force ||
        refreshOwed ||
        !hydration.snapshotIsFresh(activeId, activeGeneration)
      ) {
        await hydration.hydrate(activeId, activePath, activeGeneration);
      }
      statusPoller.ensure();
      deps.flushPersist();
    } finally {
      endPreempt();
    }
  }

  async function closeTab(id: string): Promise<void> {
    const session = deps.getInternal().sessions[id];
    if (session && !(await confirmTerminalLoss(terminals, [session.path]))) return;
    const result = closeWorkspaceTab(deps.getInternal().workspace, id);
    if (result.reason === "missing") return;
    await retireClosedTabs({
      nextWorkspace: result.workspace,
      closedTabs: [{ id, path: session?.path ?? null }],
      closedPaths: result.closedPath ? [result.closedPath] : [],
    });
  }

  /**
   * The one path behind "Close Other Tabs", "Close Tabs to the Right" and
   * "Close Group". `pick` names the tabs from the workspace as it is when the
   * person is asked, and the confirmation covers exactly those. The dialog can
   * stay up while the workspace changes (an agent opens a worktree, another
   * route closes a tab), so after it resolves only the tabs that were listed
   * and are still open are closed, each released through `retireClosedTabs`.
   * A tab opened meanwhile was never listed, so it stays open: closing it
   * unasked would lose a terminal nobody agreed to end, and asking again would
   * make the person confirm a list they already answered.
   *
   * `anchorId` is the tab the action is relative to. It is where the active
   * tab goes when the active one closes, and the action is void if it was
   * closed behind the dialog.
   */
  async function closeShownTabs(
    pick: (workspace: WorkspaceTabs) => readonly TabRecord[],
    anchorId: string | null,
  ): Promise<void> {
    const listed = deps.getInternal().workspace;
    if (anchorId !== null && !listed.tabs.some((tab) => tab.id === anchorId)) return;
    const shown = pick(listed);
    if (shown.length === 0) return;
    if (!(await confirmTerminalLoss(terminals, shown.map((tab) => tab.path)))) return;
    const before = deps.getInternal().workspace;
    if (anchorId !== null && !before.tabs.some((tab) => tab.id === anchorId)) return;
    const shownIds = new Set(shown.map((tab) => tab.id));
    let workspace = before;
    const closed: { id: string; path: string }[] = [];
    for (const tab of before.tabs) {
      if (!shownIds.has(tab.id)) continue;
      const result = closeWorkspaceTab(workspace, tab.id);
      if (result.reason === "missing") continue;
      workspace = result.workspace;
      closed.push({ id: tab.id, path: tab.path });
    }
    if (closed.length === 0) return;
    if (anchorId !== null && closed.some((tab) => tab.id === before.activeId)) {
      workspace = activateWorkspaceTab(workspace, anchorId);
    }
    await retireClosedTabs({
      nextWorkspace: workspace,
      closedTabs: closed,
      closedPaths: closed.map((tab) => tab.path),
    });
  }

  function arrangeTabs(
    orderedIds: readonly string[],
    regroup?: { ids: readonly string[]; group: string | null },
  ): boolean {
    let next = deps.getInternal().workspace;
    if (regroup) {
      for (const id of regroup.ids) next = setWorkspaceTabGroup(next, id, regroup.group);
      if (regroup.group) next = setWorkspaceGroupCollapsed(next, regroup.group, false);
    }
    const arranged = arrangeWorkspaceTabs(next, orderedIds);
    const alreadyInOrder =
      orderedIds.length === next.tabs.length &&
      next.tabs.every((tab, i) => tab.id === orderedIds[i]);
    if (arranged === next && !alreadyInOrder) return false;
    if (arranged === deps.getInternal().workspace) return false;
    deps.commitEdit();
    deps.replaceWorkspace(arranged);
    deps.publish();
    deps.flushPersist();
    return true;
  }

  return {
    trustTab: (id: string) => grantTrust(id),
    openRefusal: (rawPath: string): string | null => {
      const probe = openWorkspaceTab(deps.getInternal().workspace, rawPath, options, {
        activate: false,
      });
      return probe.ok ? null : openRefusalMessage(probe.reason);
    },
    familyOf: async (rawPath: string): Promise<string | null> => {
      const key = identityKey(rawPath, options);
      if (!key) return null;
      const open = deps.getInternal().workspace.tabs.find((tab) => tab.id === key);
      if (open) {
        const known = familyFromCommonDir(
          deps.getInternal().sessions[open.id]?.commonDir,
          options,
        );
        if (known) return known.key;
      }
      try {
        const resolved = await hydration.resolvePath(rawPath);
        return familyFromCommonDir(resolved?.common_dir, options)?.key ?? null;
      } catch {
        return null;
      }
    },
    openRepo,
    pickAndOpenRepo: async () => {
      try {
        const folder = await invokeFn<string | null>("cmd_pick_folder");
        if (folder) {
          await openRepo(folder);
        }
      } catch (err: unknown) {
        deps.setWorkspaceError(describeError(err, "repo"));
        deps.publish();
      }
    },
    revokeTrust: async (id: string) => {
      const session = deps.getInternal().sessions[id];
      if (!session) return;
      // Read the scope first: what revoking does depends on whether the person
      // approved this repository, a trusted folder covers it, or nothing was
      // ever asked. An inspection that cannot run says so rather than guessing.
      let copy: ReturnType<typeof revokeCopy>;
      try {
        copy = revokeCopy(await invokeFn<TrustPreview>("cmd_repository_trust", { repoPath: session.path }));
      } catch (error: unknown) {
        deps.setError(describeError(error, "repo"));
        return;
      }
      const approved = await askConfirmFn({
        title: copy.alreadyAsking ? "Already asking every time" : "Revoke repository trust?",
        message: copy.message,
        confirmLabel: copy.alreadyAsking ? "Close Tab" : "Revoke Trust",
        destructive: !copy.alreadyAsking,
      });
      if (!approved) return;
      try {
        if (!copy.alreadyAsking) await invokeFn("cmd_revoke_repository_trust", { repoPath: session.path });
        await closeTab(id);
      } catch (error: unknown) {
        deps.setError(describeError(error, "repo"));
      }
    },
    activateTab,
    closeTab,
    closeActiveTab: async () => {
      if (!beginShortcut()) return;
      const id = deps.getInternal().workspace.activeId;
      if (id) await closeTab(id);
    },
    closeOtherTabs: (id: string) =>
      closeShownTabs(
        (workspace) => workspace.tabs.filter((tab) => tab.id !== id),
        id,
      ),
    closeTabsToTheRight: (id: string) =>
      closeShownTabs((workspace) => {
        const index = workspace.tabs.findIndex((tab) => tab.id === id);
        return index < 0 ? [] : workspace.tabs.slice(index + 1);
      }, id),
    nextTab: async () => {
      if (!beginShortcut()) return;
      const activeId = deps.getInternal().workspace.activeId;
      const next = cycleStop(drawnLayout(), activeId, 1);
      if (next && next !== activeId) {
        await activateTab(next);
      }
    },
    prevTab: async () => {
      if (!beginShortcut()) return;
      const activeId = deps.getInternal().workspace.activeId;
      const next = cycleStop(drawnLayout(), activeId, -1);
      if (next && next !== activeId) {
        await activateTab(next);
      }
    },
    arrangeTabs,
    activateTabAt: async (index: number) => {
      if (!Number.isInteger(index) || index < 0) return;
      const id = activationStops(drawnLayout())[index];
      if (id) await activateTab(id);
    },
    activateTabByDigit: async (digit: number) => {
      const stops = activationStops(drawnLayout());
      const index = jumpTargetIndex(digit, stops.length);
      if (index !== null) await activateTab(stops[index]);
    },
    jumpStopCount: (): number => activationStops(drawnLayout()).length,
    moveTabBy: (id: string, delta: number): boolean => {
      const layout = drawnLayout();
      const unit = unitForTab(layout, id);
      const order = unit ? moveUnit(layout, unit, delta) : null;
      return order ? arrangeTabs(order) : false;
    },
    moveTabToEdge: (id: string, edge: "start" | "end"): boolean => {
      const layout = drawnLayout();
      const unit = unitForTab(layout, id);
      const order = unit ? moveUnitToEdge(layout, unit, edge) : null;
      return order ? arrangeTabs(order) : false;
    },
    canMoveTab: (id: string, delta: -1 | 1): boolean => {
      const layout = drawnLayout();
      const unit = unitForTab(layout, id);
      return unit !== null && canMoveUnit(layout, unit, delta);
    },
    pinTab: (id: string, pinned: boolean) => {
      deps.commitEdit();
      deps.replaceWorkspace(pinWorkspaceTab(deps.getInternal().workspace, id, pinned));
      const session = deps.getInternal().sessions[id];
      if (session) deps.putSession({ ...session, pinned });
      deps.publish();
    },
    setTabGroup: (id: string, group: string | null) => {
      deps.commitEdit();
      deps.replaceWorkspace(setWorkspaceTabGroup(deps.getInternal().workspace, id, group));
      deps.publish();
      deps.flushPersist();
    },
    setTabColor: (id: string, color: TabColor | null) => {
      const next = setWorkspaceTabColor(deps.getInternal().workspace, id, color);
      if (next === deps.getInternal().workspace) return;
      deps.commitEdit();
      deps.replaceWorkspace(next);
      deps.publish();
      deps.flushPersist();
    },
    setGroupColor: (groupName: string, color: TabColor | null) => {
      const next = setWorkspaceGroupColor(
        deps.getInternal().workspace,
        groupName,
        color,
      );
      if (next === deps.getInternal().workspace) return;
      deps.commitEdit();
      deps.replaceWorkspace(next);
      deps.publish();
      deps.flushPersist();
    },
    /**
     * The group "Group all by parent folder" would give this one tab, so the
     * tab menu can offer it by name. Null when the path has no parent folder.
     */
    parentFolderGroupOf: (id: string): string | null => {
      const tab = deps.getInternal().workspace.tabs.find((t) => t.id === id);
      return tab ? parentFolderGroup(tab, familyOfTab(id)?.root) : null;
    },
    groupByParentFolder: () => {
      deps.commitEdit();
      deps.replaceWorkspace(
        groupWorkspaceByParentFolder(
          deps.getInternal().workspace,
          (tab) => familyOfTab(tab.id)?.root,
        ),
      );
      deps.publish();
      deps.flushPersist();
    },
    ungroupTabs: (groupName?: string) => {
      deps.commitEdit();
      deps.replaceWorkspace(ungroupWorkspaceTabs(deps.getInternal().workspace, groupName));
      deps.publish();
      deps.flushPersist();
    },
    closeGroup: (groupName: string) => {
      const group = normalizeGroupName(groupName);
      if (!group) return Promise.resolve();
      return closeShownTabs(
        (workspace) => workspace.tabs.filter((tab) => tab.group === group),
        null,
      );
    },
    renameGroup: (oldName: string, newName: string) => {
      deps.commitEdit();
      deps.replaceWorkspace(
        renameWorkspaceGroup(deps.getInternal().workspace, oldName, newName),
      );
      deps.publish();
      deps.flushPersist();
    },
    toggleGroupCollapsed: (groupName: string) => {
      deps.commitEdit();
      deps.replaceWorkspace(
        toggleWorkspaceGroupCollapsed(deps.getInternal().workspace, groupName),
      );
      deps.publish();
      deps.flushPersist();
    },
    setGroupCollapsed: (groupName: string, collapsed: boolean) => {
      deps.commitEdit();
      deps.replaceWorkspace(
        setWorkspaceGroupCollapsed(deps.getInternal().workspace, groupName, collapsed),
      );
      deps.publish();
      deps.flushPersist();
    },
    isGroupCollapsed: (groupName: string) => {
      return isWorkspaceGroupCollapsed(deps.getInternal().workspace, groupName);
    },
    collapseAllGroups: () => {
      deps.commitEdit();
      deps.replaceWorkspace(collapseWorkspaceAllGroups(deps.getInternal().workspace));
      deps.publish();
      deps.flushPersist();
    },
    collapseInactiveGroups: () => {
      deps.commitEdit();
      deps.replaceWorkspace(
        collapseWorkspaceInactiveGroups(deps.getInternal().workspace),
      );
      deps.publish();
      deps.flushPersist();
    },
    expandAllGroups: () => {
      deps.commitEdit();
      deps.replaceWorkspace(expandWorkspaceAllGroups(deps.getInternal().workspace));
      deps.publish();
      deps.flushPersist();
    },
    reopenLastClosed: async () => {
      const path = deps.getInternal().workspace.lastClosed[0];
      if (!path) return;
      await openRepo(path, { activate: true });
    },
    clearRecents: () => {
      deps.replaceWorkspace({ ...deps.getInternal().workspace, recents: [] });
      deps.publish();
      deps.flushPersist();
    },
    removeRecent: (path: string) => {
      deps.replaceWorkspace(
        removeWorkspaceRecent(deps.getInternal().workspace, path, options),
      );
      deps.publish();
    },
    removeRepo: async (path: string) => {
      const tab = deps.getInternal().workspace.tabs.find((item) =>
        sameRepo(item.path, path, options),
      );
      if (tab) {
        await closeTab(tab.id);
      }
      deps.replaceWorkspace({
        ...deps.getInternal().workspace,
        recents: deps.getInternal().workspace.recents.filter(
          (item) => !sameRepo(item, path, options),
        ),
        lastClosed: deps.getInternal().workspace.lastClosed.filter(
          (item) => !sameRepo(item, path, options),
        ),
      });
      deps.publish();
      deps.flushPersist();
    },
    restoreWorkspace: async () => {
      warming.cancel();
      statusPoller.stop();
      unresolvedTabs.clear();
      inflightResolves.clear();
      const resumePersist = deps.suspendPersist();
      try {
        const persisted = loadPersistedWorkspace(storage, options);
        deps.resetLoadedWorkspace(persisted.epoch ?? 0);
        familyUnknown.clear();

        // Seed all persisted tabs synchronously as parked shells so startup
        // never blocks on resolving or hydrating background repositories.
        let workspace: WorkspaceTabs = {
          ...emptyWorkspace(),
          recents: persisted.recents,
          lastClosed: persisted.lastClosed,
        };
        const sessions: Record<string, RepoSession> = {};
        for (const tab of persisted.tabs) {
          const opened = openWorkspaceTab(workspace, tab.path, options, {
            pinned: tab.pinned,
            activate: false,
            group: tab.group ?? null,
            ...(tab.color ? { color: tab.color } : {}),
          });
          if (!opened.ok) continue;
          workspace = opened.workspace;
          if (!sessions[opened.id]) {
            sessions[opened.id] = createSession(
              {
                id: opened.id,
                path: tab.path,
                pinned: tab.pinned,
              },
              {
                activeTab: tab.viewTab,
                viewSections: tab.viewSections,
                historyList: sanitizeHistoryList(tab.historyList),
                searchQuery: tab.searchQuery,
                selectedBranch: tab.selectedBranch,
                terminalOpen: tab.terminalOpen,
                isLoading: false,
                error: null,
                trustRequired: false,
                watch: WATCH_PARKED,
              },
            );
            unresolvedTabs.add(opened.id);
            familyUnknown.add(opened.id);
          }
        }

        const activeTab = persisted.activePath
          ? workspace.tabs.find((item) =>
              sameRepo(item.path, persisted.activePath ?? "", options),
            )
          : workspace.tabs[0];
        const targetTab = activeTab ?? workspace.tabs[0];
        const activeGroup = targetTab?.group ?? null;
        const collapsedGroups = (persisted.collapsedGroups ?? []).filter(
          (group) => !activeGroup || group !== activeGroup,
        );
        workspace = restoreGroupColors(
          {
            ...workspace,
            recents: persisted.recents,
            lastClosed: persisted.lastClosed,
            collapsedGroups,
          },
          persisted.groupColors,
        );

        deps.replaceWorkspace(workspace);
        deps.setSessions(sessions);

        if (targetTab) {
          await activateTab(targetTab.id, { force: true });
        } else {
          deps.syncFilterFromSession(undefined);
          graph.showRepo(null);
          deps.publish();
        }
        statusPoller.ensure();

        const internalNow = deps.getInternal();
        const queue = selectWarmingQueue({
          tabs: internalNow.workspace.tabs,
          activeId: internalNow.workspace.activeId,
          recents: internalNow.workspace.recents,
          sessions: internalNow.sessions,
          options,
          maxTabs: deps.warming?.maxTabs,
        });
        warming.schedule(queue);
      } finally {
        resumePersist();
      }
    },
    cancelBackgroundWarming: () => {
      warming.cancel();
    },
    targetForPath: async (
      rawPath: string,
      lookup: { open?: boolean } = {},
    ): Promise<MutationTarget | null> => {
      const find = (spelling: string): MutationTarget | null => {
        for (const tab of deps.getInternal().workspace.tabs) {
          const session = deps.getInternal().sessions[tab.id];
          if (!session || !sameRepo(session.path, spelling, options)) continue;
          const target = { tabId: session.id, path: session.path };
          return deps.resolveTarget(target) ? target : null;
        }
        return null;
      };
      const existing = find(rawPath);
      if (existing || lookup.open === false) return existing;
      if (!(await openRepo(rawPath, { activate: false }))) return null;
      return (
        find(rawPath) ??
        find(
          (await hydration.resolvePath(rawPath).catch(() => null))?.path ?? rawPath,
        )
      );
    },
  };
}
