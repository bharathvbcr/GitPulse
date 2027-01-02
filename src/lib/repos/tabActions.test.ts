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
    errorNotice: null,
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
      errorNotice: null,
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

  it("scans the background tabs although the active tab's scan failed, and reports the failure", async () => {
    const h = await buildRestoreHarness(
      ["/repo/active", "/repo/bg-1", "/repo/bg-2"],
      "/repo/active",
      {
        hydrateImpl: async (_id, path) => {
          if (path === "/repo/active") throw new Error("active scan failed");
        },
      },
    );
    await h.actions.restoreWorkspace({ deferBackground: true });

    await expect(h.actions.hydrateBackgroundTabs()).rejects.toThrow("active scan failed");
    expect(h.hydrateCalls).toContain("/repo/bg-1");
    expect(h.hydrateCalls).toContain("/repo/bg-2");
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

  it("runs noteTabActivated, acquireWatch, and hydration.hydrate concurrently in activateTab", async () => {
    const h = buildHarness([{ path: "/repo/a" }, { path: "/repo/b" }]);
    const secondId = h.getInternal().workspace.tabs[1].id;
    const firstId = h.getInternal().workspace.tabs[0].id;
    // Start with /repo/b active (openTab activates each opened tab), then switch to /repo/a.
    expect(h.getInternal().workspace.activeId).toBe(secondId);

    let resolveNote!: () => void;
    let resolveWatch!: () => void;
    let hydrateStarted = false;
    const order: string[] = [];

    const noteTabActivated = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          order.push("note:start");
          resolveNote = () => {
            order.push("note:end");
            resolve();
          };
        }),
    );
    const acquireWatch = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          order.push("watch:start");
          resolveWatch = () => {
            order.push("watch:end");
            resolve();
          };
        }),
    );
    const hydrate = vi.fn(async () => {
      hydrateStarted = true;
      order.push("hydrate:start");
    });

    const parallelActions = createTabActions({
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
      statusPoller: {
        ensure: vi.fn(),
        stop: vi.fn(),
        rearm: vi.fn(),
        resetDuration: vi.fn(),
      },
      getInternal: h.getInternal,
      setWorkspaceError: () => {},
      setSessions: () => {},
      replaceWorkspace: (workspace) => {
        h.getInternal().workspace = workspace;
      },
      putSession: (session) => {
        h.getInternal().sessions[session.id] = session;
      },
      activeSession: () => {
        const activeId = h.getInternal().workspace.activeId;
        return activeId ? h.getInternal().sessions[activeId] : undefined;
      },
      applyToSession: (id, generation, patchOrFn) => {
        const live = h.getInternal().sessions[id];
        if (!live || live.generation !== generation) return false;
        const patch = typeof patchOrFn === "function" ? patchOrFn(live) : patchOrFn;
        h.getInternal().sessions[id] = { ...live, ...patch };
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

    const pending = parallelActions.activateTab(firstId);
    // Flush microtasks without resolving noteTabActivated or acquireWatch.
    await Promise.resolve();

    expect(acquireWatch).toHaveBeenCalledTimes(1);
    expect(noteTabActivated).toHaveBeenCalledTimes(1);
    expect(hydrateStarted).toBe(true);
    expect(order).toEqual(["watch:start", "note:start", "hydrate:start"]);

    resolveNote();
    resolveWatch();
    await pending;
  });

  it("hydrates 24 background tabs with badge-only status IPCs (<= 48) and fetches full data on activation", async () => {
    const { get, writable } = await import("svelte/store");
    const { createRepoStore } = await import("../stores/repoStore");
    const { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } = await import("./persist");
    const { WATCH_POOL_SIZE } = await import("./watchPool");

    const paths = Array.from({ length: WATCH_POOL_SIZE + 1 }, (_, i) => `/workspace/repo-${i}`);
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      activePath: paths[0],
      tabs: paths.map((path) => ({
        path,
        pinned: false,
        viewTab: "work" as const,
        terminalOpen: false,
        searchQuery: "",
        selectedBranch: null,
      })),
      recents: paths,
      lastClosed: [],
    });

    const ipcLog: Array<{ cmd: string; repoPath: string }> = [];
    const invoke = async (cmd: string, args?: Record<string, unknown>) => {
      const repoPath = String(args?.repoPath ?? "");
      ipcLog.push({ cmd, repoPath });
      switch (cmd) {
        case "cmd_resolve_repo":
          return { path: repoPath, name: repoPath.split("/").pop() ?? "repo", is_bare: false, common_dir: `${repoPath}/.git` };
        case "cmd_resolve_repo_paths_batch": {
          const repoPaths = Array.isArray(args?.repoPaths) ? (args.repoPaths as string[]) : [];
          return repoPaths.map((p) => ({
            inputPath: p,
            ok: true,
            resolved: {
              path: p,
              name: p.split("/").pop() ?? "repo",
              is_bare: false,
              common_dir: `${p}/.git`,
            },
            error: null,
            errorKind: null,
          }));
        }
        case "cmd_watch_repo":
          return repoPath;
        case "cmd_get_status":
          return [
            {
              path: "dirty.ts",
              status_code: "M ",
              is_staged: false,
              is_conflicted: false,
              additions: 1,
              deletions: 0,
            },
          ];
        case "cmd_list_branches":
          return [{ name: "main", is_head: true, is_remote: false, tip_commit_id: "abc123" }];
        case "cmd_list_tags":
          return { tags: [{ name: "v1.0.0", commit_id: "abc123" }], truncated: false };
        case "cmd_repo_operation":
          return null;
        case "cmd_stash_list":
          return { entries: [], truncated: false };
        case "cmd_branch_stats":
          return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
        default:
          return null;
      }
    };

    const store = createRepoStore({
      invoke: invoke as never,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
    });

    await store.restoreWorkspace({ deferBackground: true });
    ipcLog.length = 0;

    await store.hydrateBackgroundTabs();

    // Exclude any secondary metadata IPCs for the active tab (paths[0]).
    const bgCalls = ipcLog.filter((entry) => entry.repoPath !== paths[0]);
    const bgCommands = new Set(bgCalls.map((entry) => entry.cmd));
    expect(bgCommands).toEqual(
      new Set(["cmd_resolve_repo_paths_batch", "cmd_watch_repo", "cmd_get_status"]),
    );
    expect(bgCalls.filter((e) => e.cmd === "cmd_resolve_repo_paths_batch")).toHaveLength(1);
    expect(bgCalls.length).toBeLessThanOrEqual(49);
    expect(bgCalls.filter((e) => e.cmd === "cmd_list_branches")).toHaveLength(0);
    expect(bgCalls.filter((e) => e.cmd === "cmd_list_tags")).toHaveLength(0);
    expect(bgCalls.filter((e) => e.cmd === "cmd_stash_list")).toHaveLength(0);
    expect(bgCalls.filter((e) => e.cmd === "cmd_repo_operation")).toHaveLength(0);
    expect(bgCalls.filter((e) => e.cmd === "cmd_branch_stats")).toHaveLength(0);

    // Background tab displays its dirty-file badge immediately from status hydration.
    const bgTab = get(store).openTabs.find((tab) => tab.path === paths[1])!;
    expect(bgTab.countsKnown).toBe(true);
    expect(bgTab.changedCount).toBe(1);

    // Switching to that background tab triggers full hydration (branches + metadata).
    ipcLog.length = 0;
    // Until that lands, a status-only read must not pass its empty branch list off as an answer.
    const branchesKnown: boolean[] = [];
    const stop = store.subscribe((state) => {
      if (state.currentPath === paths[1]) branchesKnown.push(state.branchesRead === true || state.branches.length > 0);
    });
    await store.activateTab(bgTab.id);
    stop();
    expect(branchesKnown[0]).toBe(false);
    expect(get(store).branchesRead).toBe(true);
    const activeCmds = new Set(
      ipcLog.filter((entry) => entry.repoPath === paths[1]).map((entry) => entry.cmd),
    );
    expect(activeCmds.has("cmd_list_branches")).toBe(true);
    expect(activeCmds.has("cmd_list_tags")).toBe(true);
    expect(activeCmds.has("cmd_stash_list")).toBe(true);
    expect(activeCmds.has("cmd_repo_operation")).toBe(true);
    expect(get(store).branches).toHaveLength(1);
    expect(get(store).tags).toHaveLength(1);
  });

  it("preserves repository_trust_required error handling during parallel activateTab", async () => {
    const { get, writable } = await import("svelte/store");
    const { createRepoStore } = await import("../stores/repoStore");
    const { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } = await import("./persist");

    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      activePath: "/workspace/trusted",
      tabs: [
        { path: "/workspace/trusted", pinned: false, viewTab: "work", terminalOpen: false, searchQuery: "", selectedBranch: null },
        { path: "/workspace/untrusted", pinned: false, viewTab: "work", terminalOpen: false, searchQuery: "", selectedBranch: null },
      ],
      recents: [],
      lastClosed: [],
    });

    const trustError = () => ({ kind: "repository_trust_required", message: "Repository requires approval" });
    const invoke = async (cmd: string, args?: Record<string, unknown>) => {
      const repoPath = String(args?.repoPath ?? "");
      if (repoPath === "/workspace/untrusted" && cmd !== "cmd_resolve_repo") {
        throw trustError();
      }
      switch (cmd) {
        case "cmd_resolve_repo":
          return { path: repoPath, name: repoPath.split("/").pop() ?? "repo", is_bare: false, common_dir: `${repoPath}/.git` };
        case "cmd_watch_repo":
          return repoPath;
        case "cmd_get_status":
          return [];
        case "cmd_list_branches":
          return [];
        case "cmd_list_tags":
          return { tags: [], truncated: false };
        case "cmd_repo_operation":
          return null;
        case "cmd_stash_list":
          return { entries: [], truncated: false };
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
        default:
          return null;
      }
    };

    const store = createRepoStore({
      invoke: invoke as never,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
    });

    await store.restoreWorkspace({ deferBackground: true });
    const untrustedTab = get(store).openTabs.find((t) => t.path === "/workspace/untrusted")!;
    await store.activateTab(untrustedTab.id);

    const state = get(store);
    const active = state.openTabs.find((t) => t.id === untrustedTab.id)!;
    expect(active.trustRequired).toBe(true);
    expect(state.trustRequired).toBe(true);
  });

  describe("openRepos", () => {
    async function importHarness(answers: Record<string, "ok" | "untrusted" | "gone">, aliases: Record<string, string> = {}, reads: Promise<void> = Promise.resolve()) {
      const { get, writable } = await import("svelte/store");
      const { createRepoStore } = await import("../stores/repoStore");
      const { memoryStorage } = await import("./persist");
      const hydrated: string[] = [];
      const calls: string[] = [];
      const invoke = async (cmd: string, args?: Record<string, unknown>) => {
        const repoPath = String(args?.repoPath ?? "");
        calls.push(cmd);
        switch (cmd) {
          case "cmd_resolve_repo":
            if (answers[repoPath] === "untrusted") throw { kind: "repository_trust_required", message: "Trust required" };
            if (answers[repoPath] === "gone") throw new Error(`Not a Git repository: ${repoPath}`);
            return { path: aliases[repoPath] ?? repoPath, name: repoPath.split("/").pop(), is_bare: false, common_dir: `${repoPath}/.git` };
          case "cmd_watch_repo":
            return repoPath;
          case "cmd_get_status":
            await reads;
            hydrated.push(repoPath);
            return [];
          case "cmd_list_branches":
            return [];
          case "cmd_list_tags":
            return { tags: [], truncated: false };
          case "cmd_stash_list":
            return { entries: [], truncated: false };
          default:
            return null;
        }
      };
      const store = createRepoStore({
        invoke: invoke as never,
        storage: memoryStorage(),
        caseInsensitive: false,
        graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
        filter: {
          subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
          setSearch: () => {},
          selectBranch: () => {},
          clear: () => {},
        },
      });
      return { store, state: () => get(store), hydrated, calls };
    }

    it("opens the chosen repositories together, names the one it could not, and asks for no trust", async () => {
      const h = await importHarness({ "/code/locked": "untrusted", "/code/gone": "gone" });
      const progress: string[] = [];
      const result = await h.store.openRepos(
        [
          { path: "/code/locked", group: "backend" },
          { path: "/code/gone", group: "backend" },
          { path: "/code/api", group: "backend" },
          { path: "/code/web" },
        ],
        (done, total) => progress.push(`${done}/${total}`),
      );

      expect(result.opened).toEqual([
        { path: "/code/locked", needsTrust: true },
        { path: "/code/api", needsTrust: false },
        { path: "/code/web", needsTrust: false },
      ]);
      expect(result.failed).toEqual([{ path: "/code/gone", error: expect.stringContaining("Not a Git repository") }]);
      expect(progress).toEqual(["1/4", "2/4", "3/4", "4/4"]);
      const tabs = h.state().openTabs;
      expect(tabs.map((tab) => [tab.path, tab.group ?? null])).toEqual([
        ["/code/locked", "backend"],
        ["/code/api", "backend"],
        ["/code/web", null],
      ]);
      expect(h.calls.filter((cmd) => cmd.includes("trust"))).toEqual([]);
      // The first one that can be read is shown; the failure is only in the result.
      expect(tabs.find((tab) => tab.id === h.state().activeTabId)?.path).toBe("/code/api");
      expect(h.state().error).toBeNull();
      await vi.waitFor(() => expect(h.hydrated).toContain("/code/web"));
      expect(h.hydrated).not.toContain("/code/locked");
      expect(h.state().openTabs.every((tab) => !tab.isLoading)).toBe(true);
    });

    it("leaves a tab that is already open, and its group, as they are", async () => {
      const h = await importHarness({});
      await h.store.openRepo("/code/api", { group: "mine" });
      const result = await h.store.openRepos([{ path: "/code/api", group: "backend" }]);
      expect(result).toEqual({ opened: [], alreadyOpen: ["/code/api"], failed: [] });
      expect(h.state().openTabs.map((tab) => tab.group)).toEqual(["mine"]);
    });

    it("does not disturb the first read of a tab that is already open", async () => {
      let finishRead = () => {};
      const h = await importHarness({}, {}, new Promise((resolve) => (finishRead = resolve)));
      const opening = h.store.openRepo("/code/api");
      await vi.waitFor(() => expect(h.calls).toContain("cmd_get_status"));
      expect(h.state().isLoading).toBe(true);
      await h.store.openRepos([{ path: "/code/api" }]);
      finishRead();
      await opening;
      expect(h.state().openTabs[0]!.isLoading).toBe(false);
      expect(h.state().isLoading).toBe(false);
    });

    it("counts two spellings of one folder once and still groups it", async () => {
      const h = await importHarness({}, { "/link/api": "/code/api" });
      const result = await h.store.openRepos([{ path: "/link/api" }, { path: "/code/api", group: "backend" }]);
      expect(result).toEqual({ opened: [{ path: "/link/api", needsTrust: false }], alreadyOpen: [], failed: [] });
      expect(h.state().openTabs.map((tab) => [tab.path, tab.group])).toEqual([["/code/api", "backend"]]);
    });

    it("does not pull someone back who opened another repository meanwhile", async () => {
      const h = await importHarness({});
      const run = h.store.openRepos([{ path: "/code/a" }, { path: "/code/b" }]);
      await h.store.openRepo("/code/mine");
      await run;
      const active = h.state().openTabs.find((tab) => tab.id === h.state().activeTabId);
      expect(active?.path).toBe("/code/mine");
    });
  });

  it("reads a restored background tab's branches on first activation, though it was fully loaded just before the restore", async () => {
    const { get, writable } = await import("svelte/store");
    const { createRepoStore } = await import("../stores/repoStore");
    const { memoryStorage } = await import("./persist");
    const invoke = async (cmd: string, args?: Record<string, unknown>) => {
      const repoPath = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          return { path: repoPath, name: repoPath.split("/").pop() ?? "repo", is_bare: false, common_dir: `${repoPath}/.git` };
        case "cmd_resolve_repo_paths_batch":
          return (args?.repoPaths as string[]).map((path) => ({
            inputPath: path,
            ok: true,
            resolved: { path, name: path.split("/").pop() ?? "repo", is_bare: false, common_dir: `${path}/.git` },
            error: null,
            errorKind: null,
          }));
        case "cmd_watch_repo":
          return repoPath;
        case "cmd_get_status":
          return [];
        case "cmd_list_branches":
          return [{ name: `${repoPath}-branch`, is_current: true, is_default: true, is_remote: false, tip_commit_id: "a1" }];
        case "cmd_list_tags":
          return { tags: [], truncated: false };
        case "cmd_stash_list":
          return { entries: [], truncated: false };
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 };
        default:
          return null;
      }
    };
    const store = createRepoStore({
      invoke: invoke as never,
      storage: memoryStorage(),
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
    });

    // A folder opened from the shell while the app starts, then the saved workspace comes back over it.
    await store.openRepo("/workspace/alpha", { activate: true });
    await store.openRepo("/workspace/beta", { activate: false });
    await store.restoreWorkspace({ deferBackground: true });
    await store.hydrateBackgroundTabs();

    const beta = get(store).openTabs.find((tab) => tab.path === "/workspace/beta")!;
    await store.activateTab(beta.id);
    expect(get(store).currentPath).toBe("/workspace/beta");
    expect(get(store).branches.map((branch) => branch.name)).toEqual(["/workspace/beta-branch"]);
  });

  it("batch-resolves deferred background tabs, restores worktree grouping, and skips untrusted or closed tabs", async () => {
    const { get, writable } = await import("svelte/store");
    const { createRepoStore } = await import("../stores/repoStore");
    const { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } = await import("./persist");

    const paths = [
      "/workspace/main-wt",
      "/workspace/other",
      "/workspace/feature-wt",
      "/workspace/untrusted",
      "/workspace/closing",
    ];
    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      activePath: paths[0],
      tabs: paths.map((path) => ({
        path,
        pinned: false,
        viewTab: "work" as const,
        terminalOpen: false,
        searchQuery: "",
        selectedBranch: null,
      })),
      recents: paths,
      lastClosed: [],
    });

    let markBatchStarted!: () => void;
    const batchStarted = new Promise<void>((resolve) => {
      markBatchStarted = resolve;
    });
    let releaseBatch!: () => void;
    const batchReady = new Promise<void>((resolve) => {
      releaseBatch = resolve;
    });
    const ipcCalls: Array<{ cmd: string; repoPath?: string; count?: number }> = [];
    const invoke = async (cmd: string, args?: Record<string, unknown>) => {
      const repoPath = typeof args?.repoPath === "string" ? args.repoPath : undefined;
      ipcCalls.push({
        cmd,
        repoPath,
        count: Array.isArray(args?.repoPaths) ? args.repoPaths.length : undefined,
      });
      switch (cmd) {
        case "cmd_resolve_repo":
          return {
            path: repoPath ?? "",
            name: (repoPath ?? "").split("/").pop() ?? "repo",
            is_bare: false,
            common_dir:
              repoPath === "/workspace/main-wt" || repoPath === "/workspace/feature-wt"
                ? "/workspace/main-wt/.git"
                : `${repoPath ?? ""}/.git`,
          };
        case "cmd_resolve_repo_paths_batch": {
          markBatchStarted();
          await batchReady;
          const repoPaths = Array.isArray(args?.repoPaths) ? (args.repoPaths as string[]) : [];
          return repoPaths.map((p) => {
            if (p === "/workspace/untrusted") {
              return {
                inputPath: p,
                ok: false,
                resolved: null,
                error: "Repository requires approval",
                errorKind: "repository_trust_required",
              };
            }
            return {
              inputPath: p,
              ok: true,
              resolved: {
                path: p,
                name: p.split("/").pop() ?? "repo",
                is_bare: false,
                common_dir:
                  p === "/workspace/feature-wt" ? "/workspace/main-wt/.git" : `${p}/.git`,
              },
              error: null,
              errorKind: null,
            };
          });
        }
        case "cmd_watch_repo":
          return repoPath ?? "";
        case "cmd_get_status":
          return [];
        case "cmd_list_branches":
          return [];
        case "cmd_list_tags":
          return { tags: [], truncated: false };
        case "cmd_repo_operation":
          return null;
        case "cmd_stash_list":
          return { entries: [], truncated: false };
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false };
        default:
          return null;
      }
    };

    const store = createRepoStore({
      invoke: invoke as never,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
    });

    await store.restoreWorkspace({ deferBackground: true });
    ipcCalls.length = 0;

    const hydrationPromise = store.hydrateBackgroundTabs();
    await batchStarted;
    // Close `/workspace/closing` while the batch resolution is in flight.
    const closingTab = get(store).openTabs.find((t) => t.path === "/workspace/closing")!;
    await store.closeTab(closingTab.id);
    releaseBatch();
    await hydrationPromise;

    // Exactly one batched resolve IPC for all 4 deferred background tabs.
    const batchCalls = ipcCalls.filter((c) => c.cmd === "cmd_resolve_repo_paths_batch");
    expect(batchCalls).toHaveLength(1);
    expect(batchCalls[0]?.count).toBe(4);
    expect(ipcCalls.filter((c) => c.cmd === "cmd_resolve_repo")).toHaveLength(0);

    // Worktree family grouping restored: feature-wt is placed beside main-wt.
    const tabPaths = get(store).openTabs.map((t) => t.path);
    expect(tabPaths.indexOf("/workspace/feature-wt")).toBe(tabPaths.indexOf("/workspace/main-wt") + 1);

    // Untrusted tab is marked trustRequired and never watched or hydrated.
    const untrusted = get(store).openTabs.find((t) => t.path === "/workspace/untrusted")!;
    expect(untrusted.trustRequired).toBe(true);
    expect(
      ipcCalls.filter((c) => c.repoPath === "/workspace/untrusted" && (c.cmd === "cmd_watch_repo" || c.cmd === "cmd_get_status")),
    ).toHaveLength(0);

    // Closed tab was never watched or hydrated.
    expect(get(store).openTabs.find((t) => t.path === "/workspace/closing")).toBeUndefined();
    expect(
      ipcCalls.filter((c) => c.repoPath === "/workspace/closing" && (c.cmd === "cmd_watch_repo" || c.cmd === "cmd_get_status")),
    ).toHaveLength(0);
  });

  it("resolves restoreWorkspace({ deferBackground: true }) before status/branch scans finish with active isLoading: true, then populates on hydrateActiveTab", async () => {
    const { get, writable } = await import("svelte/store");
    const { createRepoStore } = await import("../stores/repoStore");
    const { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } = await import("./persist");

    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      activePath: "/workspace/large-repo",
      tabs: [
        {
          path: "/workspace/large-repo",
          pinned: false,
          viewTab: "work",
          terminalOpen: false,
          searchQuery: "",
          selectedBranch: null,
        },
        {
          path: "/workspace/secondary",
          pinned: false,
          viewTab: "work",
          terminalOpen: false,
          searchQuery: "",
          selectedBranch: null,
        },
      ],
      recents: ["/workspace/large-repo", "/workspace/secondary"],
      lastClosed: [],
    });

    let releaseStatus!: () => void;
    let releaseBranches!: () => void;
    const statusGate = new Promise<void>((resolve) => {
      releaseStatus = resolve;
    });
    const branchesGate = new Promise<void>((resolve) => {
      releaseBranches = resolve;
    });
    const ipcCalls: string[] = [];

    const invoke = async (cmd: string, args?: Record<string, unknown>) => {
      const repoPath = String(args?.repoPath ?? "");
      ipcCalls.push(`${cmd}:${repoPath}`);
      switch (cmd) {
        case "cmd_resolve_repo":
          return {
            path: repoPath,
            name: repoPath.split("/").pop() ?? "repo",
            is_bare: false,
            common_dir: `${repoPath}/.git`,
          };
        case "cmd_watch_repo":
          return repoPath;
        case "cmd_get_status":
          await statusGate;
          return [{ path: "src/index.ts", status: "Modified", staged: false }];
        case "cmd_list_branches":
          await branchesGate;
          return [{ name: "main", is_head: true, is_remote: false, tip_commit_id: "abc123" }];
        case "cmd_list_tags":
          return { tags: [], truncated: false };
        case "cmd_repo_operation":
          return null;
        case "cmd_stash_list":
          return { entries: [], truncated: false };
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false };
        default:
          return null;
      }
    };

    const store = createRepoStore({
      invoke: invoke as never,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
    });

    // Boot restore resolves immediately while status and branch gates are still blocked.
    await store.restoreWorkspace({ deferBackground: true });
    expect(get(store).currentPath).toBe("/workspace/large-repo");
    expect(get(store).isLoading).toBe(true);
    expect(ipcCalls.some((c) => c.startsWith("cmd_watch_repo:"))).toBe(false);
    expect(ipcCalls.some((c) => c.startsWith("cmd_get_status:"))).toBe(false);
    expect(ipcCalls.some((c) => c.startsWith("cmd_list_branches:"))).toBe(false);

    // Post-ready active hydration starts watch + boot scans concurrently.
    const activeHydration = store.hydrateActiveTab();
    await new Promise<void>((resolve) => setTimeout(resolve, 0));
    expect(ipcCalls).toContain("cmd_watch_repo:/workspace/large-repo");
    expect(ipcCalls).toContain("cmd_get_status:/workspace/large-repo");
    expect(ipcCalls).toContain("cmd_list_branches:/workspace/large-repo");
    expect(get(store).isLoading).toBe(true);

    releaseStatus();
    releaseBranches();
    await activeHydration;

    const after = get(store);
    expect(after.isLoading).toBe(false);
    expect(after.statuses).toHaveLength(1);
    expect(after.branches).toHaveLength(1);
  });

  it("handles external open-repo replay cleanly without race conditions against restored active tab hydration", async () => {
    const { get, writable } = await import("svelte/store");
    const { createRepoStore } = await import("../stores/repoStore");
    const { memoryStorage, savePersistedWorkspace, WORKSPACE_VERSION } = await import("./persist");

    const storage = memoryStorage();
    savePersistedWorkspace(storage, {
      version: WORKSPACE_VERSION,
      activePath: "/workspace/prior-active",
      tabs: [
        {
          path: "/workspace/prior-active",
          pinned: false,
          viewTab: "work",
          terminalOpen: false,
          searchQuery: "",
          selectedBranch: null,
        },
      ],
      recents: ["/workspace/prior-active"],
      lastClosed: [],
    });

    let releasePriorStatus!: () => void;
    const priorStatusGate = new Promise<void>((resolve) => {
      releasePriorStatus = resolve;
    });

    const invoke = async (cmd: string, args?: Record<string, unknown>) => {
      const repoPath = String(args?.repoPath ?? "");
      switch (cmd) {
        case "cmd_resolve_repo":
          return {
            path: repoPath,
            name: repoPath.split("/").pop() ?? "repo",
            is_bare: false,
            common_dir: `${repoPath}/.git`,
          };
        case "cmd_watch_repo":
          return repoPath;
        case "cmd_get_status":
          if (repoPath === "/workspace/prior-active") {
            await priorStatusGate;
            return [{ path: "prior.ts", status: "Modified", staged: false }];
          }
          return [{ path: "external.ts", status: "Modified", staged: false }];
        case "cmd_list_branches":
          return [
            {
              name: repoPath === "/workspace/external-target" ? "external-branch" : "prior-branch",
              is_head: true,
              is_remote: false,
              tip_commit_id: "abc123",
            },
          ];
        case "cmd_list_tags":
          return { tags: [], truncated: false };
        case "cmd_repo_operation":
          return null;
        case "cmd_stash_list":
          return { entries: [], truncated: false };
        case "cmd_branch_stats":
          return { compared_to: null, updates: [], computed: 0, cached: 0, capped: false };
        default:
          return null;
      }
    };

    const store = createRepoStore({
      invoke: invoke as never,
      storage,
      caseInsensitive: false,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      filter: {
        subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
        setSearch: () => {},
        selectBranch: () => {},
        clear: () => {},
      },
    });

    await store.restoreWorkspace({ deferBackground: true });
    // Start post-ready hydration of prior-active, then immediately replay
    // PendingMainEvent::OpenRepo for /workspace/external-target while prior scan is in flight.
    const priorHydration = store.hydrateActiveTab();
    await store.openRepo("/workspace/external-target");

    // Release the slow prior-active scan after external-target is already open and active.
    releasePriorStatus();
    await priorHydration;
    await store.hydrateBackgroundTabs();

    const state = get(store);
    expect(state.currentPath).toBe("/workspace/external-target");
    expect(state.isLoading).toBe(false);
    expect(state.statuses.map((f) => f.path)).toEqual(["external.ts"]);
    expect(state.branches.map((b) => b.name)).toEqual(["external-branch"]);
  });
});
