// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const { askConfirmMock } = vi.hoisted(() => ({
  askConfirmMock: vi.fn(async () => true),
}));

vi.mock("../stores/modalStore", () => ({
  askConfirm: askConfirmMock,
}));

import { createCommitDraftStore } from "../stores/commitDraftStore";
import { createSession, createProjectionCache } from "./projection";
import { createSessionBook } from "./sessionBook";
import type { InternalState, RepoSession } from "./storeTypes";
import { createTabActions, openRefusalMessage } from "./tabActions";
import { emptyWorkspace, openTab, setTabGroup } from "./tabModel";
import { sameRepo, type PathIdentityOptions } from "./paths";

const OPTIONS: PathIdentityOptions = { caseInsensitive: false };

function buildHarness(paths: readonly { path: string; group?: string | null }[], terminalCounts: Record<string, number> = {}, invokeImpl?: (command: string, args?: unknown) => Promise<unknown>) {
  let internal: InternalState = {
    workspace: emptyWorkspace(),
    sessions: {},
    workspaceError: null,
  };
  for (const item of paths) {
    const opened = openTab(internal.workspace, item.path, OPTIONS, { activate: true });
    if (!opened.ok) throw new Error(`openTab failed for ${item.path}`);
    let ws = opened.workspace;
    if (item.group) {
      ws = setTabGroup(ws, opened.id, item.group);
    }
    internal = {
      ...internal,
      workspace: ws,
      sessions: {
        ...internal.sessions,
        [opened.id]: createSession({ id: opened.id, path: item.path, pinned: false }),
      },
    };
  }

  const sessionBook = createSessionBook((a, b) => sameRepo(a, b, OPTIONS));
  for (const tab of internal.workspace.tabs) {
    sessionBook.familyUnknown.add(tab.id);
    sessionBook.snapshotRuns.set(tab.id, 1);
  }

  const unwatch = vi.fn(async (_path: string) => {});
  const forgetRepository = vi.fn();
  const stop = vi.fn();
  const ensure = vi.fn();
  const evict = vi.fn();
  const showRepo = vi.fn();
  const syncFilterFromSession = vi.fn();
  const revealGraph = vi.fn();
  const publish = vi.fn();
  const commitEdit = vi.fn();
  const flushPersist = vi.fn();
  let openEpoch = 0;

  const actions = createTabActions({
    invoke: (invokeImpl ?? (async () => null)) as never,
    storage: null,
    options: OPTIONS,
    graph: {
      showRepo,
      loadGraph: vi.fn(async () => {}),
      evict,
    },
    terminals: {
      countFor: (repoPath) => terminalCounts[repoPath] ?? 0,
    },
    projection: createProjectionCache(),
    sessionBook,
    commitDrafts: createCommitDraftStore(),
    watchCoordinator: {
      noteTabActivated: vi.fn(async () => {}),
      admitWatch: vi.fn(() => ({ admitted: true, evicted: null })),
      hasWatch: vi.fn(() => true),
      acquireWatch: vi.fn(async () => {}),
      unwatch,
      refreshOwedFor: vi.fn(() => false),
      onActivated: vi.fn(),
    },
    hydration: {
      resolvePath: vi.fn(async (p) => ({ path: p, name: p, is_bare: false, common_dir: null })),
      resolvedFields: vi.fn((_id, r) => ({
        path: r.path,
        name: r.name,
        isBare: r.is_bare,
        commonDir: r.common_dir ?? null,
      })),
      snapshotIsFresh: vi.fn(() => false),
      hydrate: vi.fn(async () => {}),
    },
    statusPoller: {
      ensure,
      stop,
      rearm: vi.fn(),
      resetDuration: vi.fn(),
    },
    getInternal: () => internal,
    setWorkspaceError: (workspaceError) => {
      internal = { ...internal, workspaceError };
    },
    setSessions: (sessions) => {
      internal = { ...internal, sessions };
    },
    replaceWorkspace: (workspace) => {
      internal = { ...internal, workspace };
    },
    putSession: (session) => {
      internal = {
        ...internal,
        sessions: { ...internal.sessions, [session.id]: session },
      };
    },
    activeSession: () => {
      const id = internal.workspace.activeId;
      return id ? internal.sessions[id] : undefined;
    },
    applyToSession: (id, generation, patchOrFn) => {
      const live = internal.sessions[id];
      if (!live || live.generation !== generation) return false;
      const patch = typeof patchOrFn === "function" ? patchOrFn(live) : patchOrFn;
      internal = {
        ...internal,
        sessions: { ...internal.sessions, [id]: { ...live, ...patch } },
      };
      return true;
    },
    bumped: (session: RepoSession) => ({
      ...session,
      generation: session.generation + 1,
      statsPending: false,
    }),
    resolveTarget: () => null,
    syncFilterFromSession,
    revealGraph,
    publish,
    holdPublish: () => () => {},
    commitEdit,
    flushPersist,
    suspendPersist: () => () => {},
    resetLoadedWorkspace: () => {},
    getOpenEpoch: () => openEpoch,
    bumpOpenEpoch: () => ++openEpoch,
    setError: vi.fn(),
    forgetRepository,
  });

  return {
    actions,
    getInternal: () => internal,
    sessionBook,
    unwatch,
    forgetRepository,
    stop,
    ensure,
    evict,
    syncFilterFromSession,
    revealGraph,
    publish,
    commitEdit,
    flushPersist,
  };
}

describe("createTabActions", () => {
  beforeEach(() => {
    askConfirmMock.mockReset();
    askConfirmMock.mockResolvedValue(true);
  });

  it("formats open refusal messages consistently", () => {
    expect(openRefusalMessage("invalid")).toBe("Invalid repository path");
    expect(openRefusalMessage("capacity")).toContain("Too many open repositories");
  });

  it("converges closeTab onto shared retireClosedTabs lifecycle", async () => {
    const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }]);
    const secondId = h.getInternal().workspace.tabs[1].id;
    const firstGen = h.getInternal().sessions[h.getInternal().workspace.tabs[0].id].generation;

    await h.actions.closeTab(secondId);

    expect(h.getInternal().workspace.tabs).toHaveLength(1);
    expect(Object.keys(h.getInternal().sessions)).toHaveLength(1);
    expect(h.stop).toHaveBeenCalledTimes(1);
    expect(h.ensure).toHaveBeenCalledTimes(1);
    expect(h.commitEdit).toHaveBeenCalledWith(["/repo/b"]);
    expect(h.unwatch).toHaveBeenCalledWith("/repo/b");
    expect(h.forgetRepository).toHaveBeenCalledWith("/repo/b");
    expect(h.evict).toHaveBeenCalledWith("/repo/b");
    expect(h.getInternal().sessions[h.getInternal().workspace.activeId!].generation).toBe(
      firstGen + 1,
    );
    expect(h.sessionBook.familyUnknown.has(secondId)).toBe(false);
    expect(h.publish).toHaveBeenCalled();
    expect(h.flushPersist).toHaveBeenCalled();
  });

  it("cancels close routes when terminal-loss confirmation is declined", async () => {
    askConfirmMock.mockResolvedValueOnce(false);
    const h = buildHarness(
      [{ path: "/repo/a" }, { path: "/repo/b" }],
      { "/repo/a": 2 },
    );
    const firstId = h.getInternal().workspace.tabs[0].id;

    await h.actions.closeTab(firstId);

    expect(askConfirmMock).toHaveBeenCalledTimes(1);
    expect(h.getInternal().workspace.tabs).toHaveLength(2);
    expect(h.stop).not.toHaveBeenCalled();
    expect(h.unwatch).not.toHaveBeenCalled();
  });

  it("converges closeOtherTabs, closeTabsToTheRight, and closeGroup through retireClosedTabs", async () => {
    const h1 = buildHarness([
      { path: "/repo/a" },
      { path: "/repo/b" },
      { path: "/repo/c" },
    ]);
    const keepId = h1.getInternal().workspace.tabs[1].id;
    await h1.actions.closeOtherTabs(keepId);
    expect(h1.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/b"]);
    expect(Object.keys(h1.getInternal().sessions)).toEqual([keepId]);
    expect(h1.unwatch).toHaveBeenCalledWith("/repo/a");
    expect(h1.unwatch).toHaveBeenCalledWith("/repo/c");

    const h2 = buildHarness([
      { path: "/repo/a" },
      { path: "/repo/b" },
      { path: "/repo/c" },
    ]);
    await h2.actions.closeTabsToTheRight(h2.getInternal().workspace.tabs[0].id);
    expect(h2.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/a"]);
    expect(h2.unwatch).toHaveBeenCalledWith("/repo/b");
    expect(h2.unwatch).toHaveBeenCalledWith("/repo/c");

    const h3 = buildHarness([
      { path: "/repo/a", group: "grp" },
      { path: "/repo/b", group: "grp" },
      { path: "/repo/c" },
    ]);
    await h3.actions.closeGroup("grp");
    expect(h3.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/c"]);
    expect(Object.keys(h3.getInternal().sessions)).toHaveLength(1);
    expect(h3.unwatch).toHaveBeenCalledWith("/repo/a");
    expect(h3.unwatch).toHaveBeenCalledWith("/repo/b");
  });

  describe("a tab opened while the terminal-loss dialog is up", () => {
    type Harness = ReturnType<typeof buildHarness>;

    /** Runs `close` with a dialog held open, opens `/repo/new` behind it, then answers `answer`. */
    async function closeWithTabOpenedBehindDialog(
      h: Harness,
      close: () => Promise<void>,
      answer: boolean,
      opened: { group?: string } = {},
    ): Promise<void> {
      let answerDialog: (yes: boolean) => void = () => {};
      askConfirmMock.mockImplementationOnce(
        () => new Promise<boolean>((resolve) => { answerDialog = resolve; }),
      );
      const closing = close();
      await Promise.resolve();
      expect(askConfirmMock).toHaveBeenCalledTimes(1);
      expect(await h.actions.openRepo("/repo/new", { activate: false, ...opened })).toBe(true);
      answerDialog(answer);
      await closing;
    }

    /** Every tab that left the workspace must have had its watch and graph cache released. */
    function expectNoTabLeftUnreleased(h: Harness, everOpened: readonly string[]): void {
      const open = new Set(h.getInternal().workspace.tabs.map((tab) => tab.path));
      for (const path of everOpened) {
        if (open.has(path)) continue;
        expect(h.unwatch, `${path} left without its watch released`).toHaveBeenCalledWith(path);
        expect(h.evict, `${path} left with its graph cache`).toHaveBeenCalledWith(path);
      }
      expect(Object.keys(h.getInternal().sessions).sort()).toEqual(
        h.getInternal().workspace.tabs.map((tab) => tab.id).sort(),
      );
    }

    const EVER = ["/repo/a", "/repo/b", "/repo/c", "/repo/new"];

    it("closeOtherTabs closes only the tabs the dialog listed and releases each", async () => {
      const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }, { path: "/repo/c" }], { "/repo/b": 1 });
      const keepId = h.getInternal().workspace.tabs[0].id;
      await closeWithTabOpenedBehindDialog(h, () => h.actions.closeOtherTabs(keepId), true);
      expect(h.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/a", "/repo/new"]);
      expect(h.getInternal().workspace.activeId).toBe(keepId);
      expectNoTabLeftUnreleased(h, EVER);
    });

    it("closeTabsToTheRight closes only the tabs the dialog listed and releases each", async () => {
      const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }, { path: "/repo/c" }], { "/repo/c": 1 });
      const anchorId = h.getInternal().workspace.tabs[0].id;
      await closeWithTabOpenedBehindDialog(h, () => h.actions.closeTabsToTheRight(anchorId), true);
      expect(h.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/a", "/repo/new"]);
      expect(h.getInternal().workspace.activeId).toBe(anchorId);
      expectNoTabLeftUnreleased(h, EVER);
    });

    it("closeGroup closes only the tabs the dialog listed and releases each", async () => {
      const h = buildHarness(
        [{ path: "/repo/a", group: "grp" }, { path: "/repo/b", group: "grp" }, { path: "/repo/c" }],
        { "/repo/a": 1 },
      );
      await closeWithTabOpenedBehindDialog(h, () => h.actions.closeGroup("grp"), true, { group: "grp" });
      expect(h.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/c", "/repo/new"]);
      expectNoTabLeftUnreleased(h, EVER);
    });

    it("asks nothing and closes nothing for a tab id that is not open", async () => {
      const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }], { "/repo/a": 1, "/repo/b": 1 });
      await h.actions.closeOtherTabs("no-such-tab");
      await h.actions.closeTabsToTheRight("no-such-tab");
      expect(askConfirmMock).not.toHaveBeenCalled();
      expect(h.getInternal().workspace.tabs).toHaveLength(2);
    });

    it("closes nothing when the dialog is declined", async () => {
      const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }, { path: "/repo/c" }], { "/repo/b": 1 });
      const keepId = h.getInternal().workspace.tabs[0].id;
      await closeWithTabOpenedBehindDialog(h, () => h.actions.closeOtherTabs(keepId), false);
      expect(h.getInternal().workspace.tabs.map((t) => t.path)).toEqual(
        ["/repo/a", "/repo/b", "/repo/c", "/repo/new"],
      );
      expect(h.unwatch).not.toHaveBeenCalled();
    });

    it("skips a tab that was closed behind the dialog and does not close the survivor it was keeping", async () => {
      const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }, { path: "/repo/c" }], { "/repo/b": 1 });
      const [aId, bId] = h.getInternal().workspace.tabs.map((t) => t.id);
      let answerDialog: (yes: boolean) => void = () => {};
      askConfirmMock.mockImplementationOnce(
        () => new Promise<boolean>((resolve) => { answerDialog = resolve; }),
      );
      const closing = h.actions.closeOtherTabs(aId);
      await Promise.resolve();
      await h.actions.closeTab(bId);
      answerDialog(true);
      await closing;
      expect(h.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/a"]);
      expectNoTabLeftUnreleased(h, ["/repo/a", "/repo/b", "/repo/c"]);
      expect(h.unwatch.mock.calls.filter(([p]) => p === "/repo/b")).toHaveLength(1);
    });

    it("aborts when the tab being kept was closed behind the dialog", async () => {
      const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }, { path: "/repo/c" }], { "/repo/b": 1 });
      const [aId] = h.getInternal().workspace.tabs.map((t) => t.id);
      let answerDialog: (yes: boolean) => void = () => {};
      askConfirmMock.mockImplementationOnce(
        () => new Promise<boolean>((resolve) => { answerDialog = resolve; }),
      );
      const closing = h.actions.closeOtherTabs(aId);
      await Promise.resolve();
      await h.actions.closeTab(aId);
      answerDialog(true);
      await closing;
      expect(h.getInternal().workspace.tabs.map((t) => t.path)).toEqual(["/repo/b", "/repo/c"]);
    });
  });
});

describe("revoking trust says what it does for the repository's scope", () => {
  const preview = (scope: string, extra: Record<string, unknown> = {}) => ({
    path: "/code/app",
    git_dir: "/code/app/.git",
    common_dir: "/code/app/.git",
    identity: "id",
    scope,
    worktrees: 1,
    ...extra,
  });

  async function revoke(answer: unknown) {
    const calls: string[] = [];
    const harness = buildHarness([{ path: "/code/app" }], {}, async (command) => {
      calls.push(command);
      return command === "cmd_repository_trust" ? answer : null;
    });
    askConfirmMock.mockReset();
    askConfirmMock.mockResolvedValue(true);
    const id = harness.getInternal().workspace.tabs[0].id;
    await harness.actions.revokeTrust(id);
    const asked = askConfirmMock.mock.calls as unknown as Array<[{ message: string; confirmLabel: string }]>;
    return { calls, ask: asked[0]?.[0] };
  }

  it("says a trusted folder stops covering the repository and that Git reads stop too", async () => {
    const { calls, ask } = await revoke(preview("folder"));
    expect(ask?.message).toMatch(/covered by a trusted folder/);
    expect(ask?.message).toMatch(/always ask/);
    expect(ask?.message).toMatch(/Git and Waylode's read tools stop working/);
    expect(calls).toEqual(["cmd_repository_trust", "cmd_revoke_repository_trust"]);
  });

  it("says the automatic allowance of an inert repository ends", async () => {
    const { ask } = await revoke(preview("inert"));
    expect(ask?.message).toMatch(/nothing in its Git setup runs code/);
    expect(ask?.message).toMatch(/automatic allowance ends/);
  });

  it("keeps the repository wording, and adds that Git reads stop", async () => {
    const { ask } = await revoke(preview("repository"));
    expect(ask?.message).toMatch(/every worktree of it/);
    expect(ask?.message).toMatch(/Git and Waylode's read tools stop working/);
  });

  it("does not record a second revocation for a repository that already asks every time", async () => {
    const { calls, ask } = await revoke(preview("none", { always_ask: true }));
    expect(ask?.confirmLabel).toBe("Close Tab");
    expect(ask?.message).toMatch(/already revoked/);
    expect(calls).not.toContain("cmd_revoke_repository_trust");
  });

  it("revokes nothing and closes nothing when the scope cannot be read", async () => {
    const calls: string[] = [];
    const harness = buildHarness([{ path: "/code/app" }], {}, async (command) => {
      calls.push(command);
      throw new Error("unreadable");
    });
    await harness.actions.revokeTrust(harness.getInternal().workspace.tabs[0].id);
    expect(calls).toEqual(["cmd_repository_trust"]);
    expect(harness.getInternal().workspace.tabs).toHaveLength(1);
  });
});

describe("deferred background-tab hydration on restoreWorkspace", () => {
  function memoryStorage(): {
    getItem(key: string): string | null;
    setItem(key: string, value: string): void;
    removeItem(key: string): void;
  } {
    const map = new Map<string, string>();
    return {
      getItem: (key) => map.get(key) ?? null,
      setItem: (key, value) => map.set(key, value),
      removeItem: (key) => map.delete(key),
    };
  }

  async function buildRestoreHarness(
    tabPaths: readonly string[],
    activePath: string,
    opts: {
      hydrateImpl?: (id: string, path: string, generation: number) => Promise<void>;
      acquireWatchImpl?: (id: string, path: string, active: boolean) => Promise<void>;
    } = {},
  ) {
    const { savePersistedWorkspace, WORKSPACE_VERSION } = await import("./persist");
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      tabs: tabPaths.map((path) => ({
        path,
        pinned: false,
        viewTab: "work" as const,
        terminalOpen: false,
        searchQuery: "",
        selectedBranch: null,
      })),
      activePath,
      recents: [...tabPaths],
      lastClosed: [],
    });

    let internal: InternalState = {
      workspace: emptyWorkspace(),
      sessions: {},
      workspaceError: null,
    };
    const sessionBook = createSessionBook((a, b) => sameRepo(a, b, OPTIONS));
    let openEpoch = 0;
    const hydrateCalls: string[] = [];
    const watchCalls: string[] = [];

    const actions = createTabActions({
      invoke: (async () => null) as never,
      storage,
      options: OPTIONS,
      graph: { showRepo: vi.fn(), loadGraph: vi.fn(async () => {}), evict: vi.fn() },
      terminals: { countFor: () => 0 },
      projection: createProjectionCache(),
      sessionBook,
      commitDrafts: createCommitDraftStore(),
      watchCoordinator: {
        noteTabActivated: vi.fn(async () => {}),
        admitWatch: vi.fn(() => ({ admitted: true, evicted: null })),
        hasWatch: vi.fn(() => true),
        acquireWatch: vi.fn(async (id: string, path: string, active: boolean) => {
          watchCalls.push(path);
          if (opts.acquireWatchImpl) {
            await opts.acquireWatchImpl(id, path, active);
          }
        }),
        unwatch: vi.fn(async () => {}),
        refreshOwedFor: vi.fn(() => false),
        onActivated: vi.fn(),
      },
      hydration: {
        resolvePath: vi.fn(async (p: string) => ({
          path: p,
          name: p,
          is_bare: false,
          common_dir: null,
        })),
        resolvedFields: vi.fn((_id, r) => ({
          path: r.path,
          name: r.name,
          isBare: r.is_bare,
          commonDir: r.common_dir ?? null,
        })),
        snapshotIsFresh: vi.fn(() => false),
        hydrate: vi.fn(async (id: string, path: string, generation: number) => {
          hydrateCalls.push(path);
          if (opts.hydrateImpl) {
            await opts.hydrateImpl(id, path, generation);
          }
          const live = internal.sessions[id];
          if (live && live.generation === generation) {
            internal = {
              ...internal,
              sessions: {
                ...internal.sessions,
                [id]: { ...live, hasHydrated: true, isLoading: false },
              },
            };
          }
        }),
      },
      statusPoller: {
        ensure: vi.fn(),
        stop: vi.fn(),
        rearm: vi.fn(),
        resetDuration: vi.fn(),
      },
      getInternal: () => internal,
      setWorkspaceError: (workspaceError) => {
        internal = { ...internal, workspaceError };
      },
      setSessions: (sessions) => {
        internal = { ...internal, sessions };
      },
      replaceWorkspace: (workspace) => {
        internal = { ...internal, workspace };
      },
      putSession: (session) => {
        internal = {
          ...internal,
          sessions: { ...internal.sessions, [session.id]: session },
        };
      },
      activeSession: () => {
        const id = internal.workspace.activeId;
        return id ? internal.sessions[id] : undefined;
      },
      applyToSession: (id, generation, patchOrFn) => {
        const live = internal.sessions[id];
        if (!live || live.generation !== generation) return false;
        const patch = typeof patchOrFn === "function" ? patchOrFn(live) : patchOrFn;
        internal = {
          ...internal,
          sessions: { ...internal.sessions, [id]: { ...live, ...patch } },
        };
        return true;
      },
      bumped: (session: RepoSession) => ({
        ...session,
        generation: session.generation + 1,
        statsPending: false,
      }),
      resolveTarget: () => null,
      syncFilterFromSession: vi.fn(),
      revealGraph: vi.fn(),
      publish: vi.fn(),
      holdPublish: () => () => {},
      commitEdit: vi.fn(),
      flushPersist: vi.fn(),
      suspendPersist: () => () => {},
      resetLoadedWorkspace: () => {},
      getOpenEpoch: () => openEpoch,
      bumpOpenEpoch: () => ++openEpoch,
      setError: vi.fn(),
      forgetRepository: vi.fn(),
    });

    return { actions, getInternal: () => internal, hydrateCalls, watchCalls };
  }

  it("resolves restoreWorkspace right after the active tab while background hydration promises stay unresolved", async () => {
    const bgResolvers: Array<() => void> = [];
    const h = await buildRestoreHarness(
      ["/repo/active", "/repo/bg-1", "/repo/bg-2", "/repo/bg-3"],
      "/repo/active",
      {
        hydrateImpl: async (_id, path) => {
          if (path === "/repo/active") return;
          await new Promise<void>((resolve) => {
            bgResolvers.push(resolve);
          });
        },
      },
    );

    await h.actions.restoreWorkspace();

    // Only the active tab hydrated before restoreWorkspace resolved.
    expect(h.hydrateCalls).toEqual(["/repo/active"]);
    expect(h.watchCalls).toEqual(["/repo/active"]);
    expect(h.getInternal().workspace.tabs).toHaveLength(4);

    // Start post-ready background hydration; background promises remain pending until released.
    const bgWork = h.actions.hydrateBackgroundTabs();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(bgResolvers).toHaveLength(3);
    for (const release of bgResolvers) release();
    await bgWork;
    expect(new Set(h.hydrateCalls)).toEqual(
      new Set(["/repo/active", "/repo/bg-1", "/repo/bg-2", "/repo/bg-3"]),
    );
  });

  it("bounds background hydration concurrency to DEFAULT_FAN_OUT", async () => {
    const { DEFAULT_FAN_OUT } = await import("../async/pool");
    let inFlight = 0;
    let peak = 0;
    const paths = Array.from({ length: 10 }, (_, i) => `/repo/t${i}`);
    const h = await buildRestoreHarness(paths, paths[0], {
      hydrateImpl: async (_id, path) => {
        if (path === paths[0]) return;
        inFlight += 1;
        peak = Math.max(peak, inFlight);
        await new Promise<void>((resolve) => setTimeout(resolve, 5));
        inFlight -= 1;
      },
    });

    await h.actions.restoreWorkspace();
    await h.actions.hydrateBackgroundTabs();

    expect(peak).toBeGreaterThan(1);
    expect(peak).toBeLessThanOrEqual(DEFAULT_FAN_OUT);
    expect(h.hydrateCalls).toHaveLength(paths.length);
  });

  it("promotes an unhydrated background tab immediately on switch with zero duplicate IPCs", async () => {
    const h = await buildRestoreHarness(
      ["/repo/active", "/repo/bg-1", "/repo/bg-2"],
      "/repo/active",
    );

    await h.actions.restoreWorkspace();
    expect(h.hydrateCalls).toEqual(["/repo/active"]);

    // User immediately clicks /repo/bg-1 before post-ready background hydration starts.
    const bg1Id = h.getInternal().workspace.tabs.find((t) => t.path === "/repo/bg-1")!.id;
    await h.actions.activateTab(bg1Id);
    expect(h.hydrateCalls).toEqual(["/repo/active", "/repo/bg-1"]);

    // Post-ready background hydration runs later and must NOT re-hydrate /repo/bg-1.
    await h.actions.hydrateBackgroundTabs();
    expect(h.hydrateCalls.filter((p) => p === "/repo/bg-1")).toHaveLength(1);
    expect(h.watchCalls.filter((p) => p === "/repo/bg-1")).toHaveLength(1);
    expect(h.hydrateCalls.filter((p) => p === "/repo/bg-2")).toHaveLength(1);
  });

  it("cancels queued background hydration when a background tab is closed", async () => {
    const h = await buildRestoreHarness(
      ["/repo/active", "/repo/bg-1", "/repo/bg-2"],
      "/repo/active",
    );

    await h.actions.restoreWorkspace();
    const bg1Id = h.getInternal().workspace.tabs.find((t) => t.path === "/repo/bg-1")!.id;
    await h.actions.closeTab(bg1Id);

    await h.actions.hydrateBackgroundTabs();
    expect(h.hydrateCalls).not.toContain("/repo/bg-1");
    expect(h.watchCalls).not.toContain("/repo/bg-1");
    expect(h.hydrateCalls).toContain("/repo/bg-2");
  });

  it("starts hydration.hydrate concurrently with noteTabActivated and acquireWatch in activateTab", async () => {
    let releaseNote!: () => void;
    let releaseWatch!: () => void;
    const events: string[] = [];
    const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }]);
    const firstId = h.getInternal().workspace.tabs[0].id;
    const secondId = h.getInternal().workspace.tabs[1].id;
    // Active tab starts as secondId (/repo/b); switch to firstId (/repo/a).
    expect(h.getInternal().workspace.activeId).toBe(secondId);

    // Build a harness with controllable noteTabActivated / acquireWatch / hydrate.
    let internal = h.getInternal();
    const noteTabActivated = vi.fn(async () => {
      events.push("note:start");
      await new Promise<void>((resolve) => {
        releaseNote = resolve;
      });
      events.push("note:end");
    });
    const acquireWatch = vi.fn(async () => {
      events.push("watch:start");
      await new Promise<void>((resolve) => {
        releaseWatch = resolve;
      });
      events.push("watch:end");
    });
    const hydrate = vi.fn(async (_id: string, _path: string, generation: number) => {
      events.push(`hydrate:start:gen${generation}`);
    });

    const actions = createTabActions({
      invoke: (async () => null) as never,
      storage: null,
      options: OPTIONS,
      graph: { showRepo: vi.fn(), loadGraph: vi.fn(async () => {}), evict: vi.fn() },
      terminals: { countFor: () => 0 },
      projection: createProjectionCache(),
      sessionBook: h.sessionBook,
      commitDrafts: createCommitDraftStore(),
      watchCoordinator: {
        noteTabActivated,
        admitWatch: vi.fn(() => ({ admitted: true, evicted: null })),
        hasWatch: vi.fn(() => true),
        acquireWatch,
        unwatch: vi.fn(async () => {}),
        refreshOwedFor: vi.fn(() => false),
        onActivated: vi.fn(),
      },
      hydration: {
        resolvePath: vi.fn(async (p) => ({ path: p, name: p, is_bare: false, common_dir: null })),
        resolvedFields: vi.fn((_id, r) => ({
          path: r.path,
          name: r.name,
          isBare: r.is_bare,
          commonDir: r.common_dir ?? null,
        })),
        snapshotIsFresh: vi.fn(() => false),
        hydrate,
      },
      statusPoller: { ensure: vi.fn(), stop: vi.fn(), rearm: vi.fn(), resetDuration: vi.fn() },
      getInternal: () => internal,
      setWorkspaceError: (workspaceError) => {
        internal = { ...internal, workspaceError };
      },
      setSessions: (sessions) => {
        internal = { ...internal, sessions };
      },
      replaceWorkspace: (workspace) => {
        internal = { ...internal, workspace };
      },
      putSession: (session) => {
        internal = { ...internal, sessions: { ...internal.sessions, [session.id]: session } };
      },
      activeSession: () => {
        const id = internal.workspace.activeId;
        return id ? internal.sessions[id] : undefined;
      },
      applyToSession: (id, generation, patchOrFn) => {
        const live = internal.sessions[id];
        if (!live || live.generation !== generation) return false;
        const patch = typeof patchOrFn === "function" ? patchOrFn(live) : patchOrFn;
        internal = { ...internal, sessions: { ...internal.sessions, [id]: { ...live, ...patch } } };
        return true;
      },
      bumped: (session: RepoSession) => ({
        ...session,
        generation: session.generation + 1,
        statsPending: false,
      }),
      resolveTarget: () => null,
      syncFilterFromSession: vi.fn(),
      revealGraph: vi.fn(),
      publish: vi.fn(),
      holdPublish: () => () => {},
      commitEdit: vi.fn(),
      flushPersist: vi.fn(),
      suspendPersist: () => () => {},
      resetLoadedWorkspace: () => {},
      getOpenEpoch: () => 0,
      bumpOpenEpoch: () => 1,
      setError: vi.fn(),
      forgetRepository: vi.fn(),
    });

    const pending = actions.activateTab(firstId);
    // Let microtasks run without resolving noteTabActivated or acquireWatch.
    await Promise.resolve();
    await Promise.resolve();

    expect(noteTabActivated).toHaveBeenCalledTimes(1);
    expect(acquireWatch).toHaveBeenCalledTimes(1);
    // Fails before fix: serial await blocks hydrate until noteTabActivated & acquireWatch resolve.
    expect(hydrate).toHaveBeenCalledTimes(1);
    expect(events).toContain("note:start");
    expect(events).toContain("watch:start");
    expect(events.some((e) => e.startsWith("hydrate:start:gen"))).toBe(true);

    releaseNote();
    releaseWatch();
    await pending;
  });
});
