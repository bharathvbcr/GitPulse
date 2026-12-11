import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createThemeStore } from "../stores/themeStore";
import { createKeymapStore } from "../stores/keymapStore";
import { createRepoStore } from "../stores/repoStore";
import {
  STORAGE_KEY_WORKSPACE,
  loadPersistedWorkspace,
  memoryStorage,
} from "../repos/persist";
import { createSessionRegistry, sessionsByRepo } from "../terminal/sessionRegistry";
import { setTerminalSessionLimit, DEFAULT_TERMINAL_SESSIONS } from "../terminal/sessionLimit";
import { quitRisks } from "../terminal/quitGuard";
import {
  attachEditorDraftSync,
  clearEditorDraftRegistryForTests,
  hasUnsavedEditorDrafts,
  recordEditorDrafts,
  unsavedEditorDrafts,
} from "../files/editorDraftRegistry";
import { clearOpenDocumentsForTests, editDocument } from "../files/openDocuments";
import { createWindowSyncBridge, type BroadcastChannelLike } from "./syncBridge";

function createMockBroadcastHub() {
  const channels = new Map<string, Set<{ listener: ((e: { data: unknown }) => void) | null }>>();
  return {
    factory(name: string): BroadcastChannelLike {
      const entry = { listener: null as ((e: { data: unknown }) => void) | null };
      let group = channels.get(name);
      if (!group) {
        group = new Set();
        channels.set(name, group);
      }
      group.add(entry);
      return {
        postMessage(message: unknown) {
          const cloned = structuredClone(message);
          for (const peer of [...(channels.get(name) ?? [])]) {
            if (peer === entry) continue;
            peer.listener?.({ data: cloned });
          }
        },
        addEventListener(_type, listener) {
          entry.listener = listener;
        },
        removeEventListener(_type, listener) {
          if (entry.listener === listener) entry.listener = null;
        },
        close() {
          channels.get(name)?.delete(entry);
          entry.listener = null;
        },
      };
    },
  };
}

function createFakeWindow(search = "") {
  const listeners = new Map<string, Set<(event: unknown) => void>>();
  const store = new Map<string, string>();
  const localStorageMock = {
    getItem: vi.fn((key: string) => (store.has(key) ? store.get(key)! : null)),
    setItem: vi.fn((key: string, value: string) => {
      store.set(key, value);
    }),
    removeItem: vi.fn((key: string) => {
      store.delete(key);
    }),
  };
  const win = {
    location: { search },
    localStorage: localStorageMock,
    matchMedia: () => ({
      matches: true,
      addEventListener: () => {},
      removeEventListener: () => {},
    }),
    addEventListener: (type: string, cb: (event: unknown) => void) => {
      const set = listeners.get(type) ?? new Set();
      set.add(cb);
      listeners.set(type, set);
    },
    removeEventListener: (type: string, cb: (event: unknown) => void) => {
      listeners.get(type)?.delete(cb);
    },
    dispatchStorage(key: string, newValue: string | null) {
      for (const cb of [...(listeners.get("storage") ?? [])]) {
        cb({ key, newValue });
      }
    },
  };
  return { win, localStorageMock, store };
}

afterEach(() => {
  setTerminalSessionLimit(DEFAULT_TERMINAL_SESSIONS);
  clearOpenDocumentsForTests();
  clearEditorDraftRegistryForTests();
});

describe("Cross-window storage sync (themeStore & keymapStore)", () => {
  it("updates themeStore from storage events without writing back to localStorage", () => {
    const origWindow = globalThis.window;
    const origStorage = globalThis.localStorage;
    const { win, localStorageMock } = createFakeWindow("?popout=diff");
    Object.defineProperty(globalThis, "window", { value: win, configurable: true });
    Object.defineProperty(globalThis, "localStorage", { value: localStorageMock, configurable: true });

    try {
      const store = createThemeStore();
      expect(get(store)).toBe("dark");
      localStorageMock.setItem.mockClear();

      win.dispatchStorage("gitpulse_theme_preference", "light");

      expect(get(store)).toBe("light");
      expect(get(store.preferenceState)).toBe("light");
      expect(localStorageMock.setItem).not.toHaveBeenCalled();
    } finally {
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
      Object.defineProperty(globalThis, "localStorage", { value: origStorage, configurable: true });
    }
  });

  it("updates keymapStore from storage events without writing back to localStorage", () => {
    const origWindow = globalThis.window;
    const origStorage = globalThis.localStorage;
    const { win, localStorageMock } = createFakeWindow("?popout=terminal");
    Object.defineProperty(globalThis, "window", { value: win, configurable: true });
    Object.defineProperty(globalThis, "localStorage", { value: localStorageMock, configurable: true });

    try {
      const store = createKeymapStore();
      const initialRev = get(store).revision;
      localStorageMock.setItem.mockClear();

      const updatedPayload = JSON.stringify({
        preset: "vim-triage",
        leaderKey: "Ctrl+G",
        keys: {
          version: 2,
          global: { "Mod+Shift+P": "palette.open" },
          terminal: {},
          tasks: {},
          diff: {},
          views: {},
          leader: {},
        },
      });
      win.dispatchStorage("waylode.keymap.v1", updatedPayload);

      const next = get(store);
      expect(next.preset).toBe("vim-triage");
      expect(next.leaderKey).toBe("Ctrl+G");
      expect(next.keys.global["Mod+Shift+P"]).toBe("palette.open");
      expect(next.revision).toBe(initialRev + 1);
      expect(localStorageMock.setItem).not.toHaveBeenCalled();
    } finally {
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
      Object.defineProperty(globalThis, "localStorage", { value: origStorage, configurable: true });
    }
  });
});

describe("Cross-window workspace ownership (repoStore)", () => {
  function stubInvoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
    if (command === "cmd_resolve_repo_path") {
      const path = String(args?.path ?? "/repo");
      return Promise.resolve({
        path,
        name: path.split("/").pop() || "repo",
        is_bare: false,
        common_dir: `${path}/.git`,
      }) as Promise<T>;
    }
    if (command === "cmd_get_repo_snapshot" || command === "cmd_get_file_statuses") {
      return Promise.resolve({
        branches: [],
        tags: [],
        statuses: [],
        current_branch: "main",
        default_branch: "main",
        stash_entries: [],
        operation: { kind: "none" },
      }) as Promise<T>;
    }
    return Promise.resolve(null) as Promise<T>;
  }

  it("keeps main as sole writer of gitpulse_workspace_v1 and syncs popout edits over BroadcastChannel", async () => {
    const origWindow = globalThis.window;
    const { win } = createFakeWindow("?popout=diff");
    Object.defineProperty(globalThis, "window", { value: win, configurable: true });

    const hub = createMockBroadcastHub();
    const mainBridge = createWindowSyncBridge({
      windowId: "main-ws",
      role: "main",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });
    const popoutBridge = createWindowSyncBridge({
      windowId: "popout-ws",
      role: "popout",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });

    const shared = memoryStorage();
    const popoutSetSpy = vi.spyOn(shared, "setItem");

    const mockGraph = {
      showRepo: () => {},
      loadGraph: async () => {},
      evict: () => {},
    };

    try {
      const mainStore = createRepoStore({
        invoke: stubInvoke,
        storage: shared,
        isPopout: false,
        syncBridge: mainBridge,
        graph: mockGraph,
      });

      await mainStore.openRepo("/repos/alpha");
      await mainStore.openRepo("/repos/beta");
      mainStore.flushPersistedWorkspace();

      const beforePopout = loadPersistedWorkspace(shared, { caseInsensitive: false });
      expect(beforePopout.tabs.map((t) => t.path)).toEqual(["/repos/alpha", "/repos/beta"]);
      expect(beforePopout.activePath).toBe("/repos/beta");
      const epochBeforePopout = beforePopout.epoch ?? 0;

      // Boot popout store and hydrate from shared storage.
      popoutSetSpy.mockClear();
      const popoutStore = createRepoStore({
        invoke: stubInvoke,
        storage: shared,
        isPopout: true,
        syncBridge: popoutBridge,
        graph: mockGraph,
      });
      await popoutStore.restoreWorkspace();
      popoutStore.flushPersistedWorkspace();

      // Popout MUST NOT write gitpulse_workspace_v1.
      const workspaceWritesByPopout = popoutSetSpy.mock.calls.filter(
        ([key]) => key === STORAGE_KEY_WORKSPACE,
      );
      expect(workspaceWritesByPopout).toHaveLength(0);
      expect(get(popoutStore.openTabs).map((t) => t.path)).toEqual([
        "/repos/alpha",
        "/repos/beta",
      ]);

      // Main mutates active tab and persists; popout receives storage event and updates without clobbering.
      await mainStore.openRepo("/repos/gamma");
      mainStore.flushPersistedWorkspace();
      const afterMain = loadPersistedWorkspace(shared, { caseInsensitive: false });
      expect(afterMain.tabs.map((t) => t.path)).toEqual([
        "/repos/alpha",
        "/repos/beta",
        "/repos/gamma",
      ]);
      expect(afterMain.activePath).toBe("/repos/gamma");
      expect(afterMain.epoch).toBeGreaterThan(epochBeforePopout);

      popoutSetSpy.mockClear();
      win.dispatchStorage(STORAGE_KEY_WORKSPACE, shared.getItem(STORAGE_KEY_WORKSPACE));
      expect(get(popoutStore.openTabs).map((t) => t.path)).toEqual([
        "/repos/alpha",
        "/repos/beta",
        "/repos/gamma",
      ]);
      expect(get(popoutStore).currentPath).toBe("/repos/gamma");
      expect(
        popoutSetSpy.mock.calls.filter(([key]) => key === STORAGE_KEY_WORKSPACE),
      ).toHaveLength(0);

      // Popout initiates a workspace edit (pinning a tab): forwarded to main, main persists.
      const alphaId = get(popoutStore.openTabs).find((t) => t.path === "/repos/alpha")!.id;
      popoutStore.pinTab(alphaId, true);

      const afterForward = loadPersistedWorkspace(shared, { caseInsensitive: false });
      expect(afterForward.tabs.find((t) => t.path === "/repos/alpha")?.pinned).toBe(true);
      expect(afterForward.epoch).toBeGreaterThan(afterMain.epoch ?? 0);
    } finally {
      popoutBridge.destroy();
      mainBridge.destroy();
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });
});

describe("Cross-window terminal sessions, limits, badges, and quitRisks", () => {
  it("merges remote popout terminals as read-only, counts them in badges/limits/quitRisks, and clears on bye", async () => {
    const hub = createMockBroadcastHub();
    const mainBridge = createWindowSyncBridge({
      windowId: "main-term",
      role: "main",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });
    const popoutBridge = createWindowSyncBridge({
      windowId: "popout-term",
      role: "popout",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });

    const mainRegistry = createSessionRegistry(mainBridge);
    const popoutRegistry = createSessionRegistry(popoutBridge);

    setTerminalSessionLimit(2);

    const localSlot = mainRegistry.reserve({
      key: "local-1",
      repoPath: "/repos/app",
      label: "Shell",
      launcher: "shell",
      status: "running",
      sessionId: "pty-local-1",
      close: async () => {},
    });

    const remoteSlot = popoutRegistry.reserve({
      key: "popout-1",
      repoPath: "/repos/app",
      label: "Claude",
      launcher: "claude",
      status: "running",
      sessionId: "pty-remote-1",
      close: async () => {},
    });

    const combined = get(mainRegistry);
    expect(combined).toHaveLength(2);
    const remoteEntry = combined.find((r) => r.sessionId === "pty-remote-1");
    expect(remoteEntry?.windowId).toBe("popout-term");
    expect(remoteEntry?.readOnly).toBe(true);

    // Repository terminal badge counts both local and remote sessions.
    expect(sessionsByRepo(combined, { caseInsensitive: false }).get("/repos/app")).toBe(2);

    // Global session limit (2) blocks a third reservation in main.
    expect(() =>
      mainRegistry.reserve({
        key: "local-2",
        repoPath: "/repos/app",
        label: "Shell 2",
        launcher: "shell",
        status: "running",
        close: async () => {},
      }),
    ).toThrow(/All 2 terminal sessions are in use/);

    // quitRisks evaluates the combined list and flags the remote Claude agent.
    const risks = await quitRisks(combined, {
      invoke: async <T>(cmd: string): Promise<T> => {
        if (cmd === "cmd_terminal_sessions") return [] as T;
        if (cmd === "cmd_terminal_context") return { process: "zsh", busy: false } as T;
        return null as T;
      },
    });
    expect(risks).toEqual([{ label: "Claude", repoPath: "/repos/app" }]);

    // Closing the popout window clears its remote sessions from main.
    popoutBridge.announceBye();
    expect(get(mainRegistry)).toHaveLength(1);
    expect(sessionsByRepo(get(mainRegistry), { caseInsensitive: false }).get("/repos/app")).toBe(1);

    remoteSlot.release();
    localSlot.release();
    popoutBridge.destroy();
    mainBridge.destroy();
  });
});

describe("Cross-window unsaved editor drafts", () => {
  it("syncs unsaved draft paths from popout to main and clears them when popout closes", () => {
    const hub = createMockBroadcastHub();
    const mainBridge = createWindowSyncBridge({
      windowId: "main-drafts",
      role: "main",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });
    const popoutBridge = createWindowSyncBridge({
      windowId: "popout-drafts",
      role: "popout",
      channelFactory: hub.factory,
      bindWindowLifecycle: false,
      heartbeatIntervalMs: 0,
    });

    const detachMain = attachEditorDraftSync(mainBridge);

    try {
      expect(hasUnsavedEditorDrafts()).toBe(false);

      // Simulate popout broadcasting an unsaved draft (metadata/paths only).
      popoutBridge.post({
        type: "drafts:update",
        repo: "/repos/app",
        paths: ["src/main.ts"],
      });

      expect(hasUnsavedEditorDrafts()).toBe(true);
      expect(unsavedEditorDrafts()).toEqual([{ repo: "/repos/app", paths: ["src/main.ts"] }]);

      // Popout closes -> remote draft entry cleared.
      popoutBridge.announceBye();
      expect(hasUnsavedEditorDrafts()).toBe(false);
      expect(unsavedEditorDrafts()).toEqual([]);

      // Also verify openDocuments.editDocument broadcasts drafts:update without file contents.
      const seenMessages: unknown[] = [];
      popoutBridge.subscribe((msg) => seenMessages.push(msg));
      editDocument("/repos/app", "README.md", "edited content", "original content");
      expect(seenMessages).toContainEqual(
        expect.objectContaining({
          type: "drafts:update",
          senderId: "main-drafts",
          repo: "/repos/app",
          paths: ["README.md"],
        }),
      );
      // Ensure raw file buffer content is never sent over BroadcastChannel.
      expect(JSON.stringify(seenMessages)).not.toContain("edited content");
    } finally {
      recordEditorDrafts("/repos/app", [], "documents");
      detachMain();
      popoutBridge.destroy();
      mainBridge.destroy();
    }
  });
});
