// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import * as tauriEvent from "@tauri-apps/api/event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { dispatchNativeMenu as _dispatchNativeMenu } from "./nativeActions";
import { subscribeNativeShell, syncRecentMenu, takePendingOpen } from "./nativeShell";
import { terminalDropZones } from "../terminal/dropZoneRegistry";

type NativeListener = (event: any) => unknown;

const dispatchNativeMenu = vi.mocked(_dispatchNativeMenu);
const invokeMock = vi.fn();
const isTauriMock = vi.fn();
const unlistenMenu = vi.fn();
const unlistenOpenRepo = vi.fn();
const unlistenOpenError = vi.fn();
const unlistenDrag = vi.fn();

let menuListener: NativeListener | null = null;
let openRepoListener: NativeListener | null = null;
let openErrorListener: NativeListener | null = null;
let dragDropListener: ((event: { payload: unknown }) => Promise<void> | void) | null = null;

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (channel: string, listener: NativeListener) => {
    if (channel === "gitpulse-menu") {
      menuListener = listener;
      return unlistenMenu;
    }
    if (channel === "gitpulse-open-repo") {
      openRepoListener = listener;
      return unlistenOpenRepo;
    }
    if (channel === "gitpulse-open-error") {
      openErrorListener = listener;
      return unlistenOpenError;
    }
    return () => {};
  }),
}));
vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    onDragDropEvent: async (
      listener: (event: { payload: unknown }) => Promise<void> | void,
    ) => {
      dragDropListener = listener;
      return unlistenDrag;
    },
  }),
}));
vi.mock("../platform", async (original) => ({
  ...(await original<typeof import("../platform")>()),
  isTauri: () => isTauriMock(),
}));
vi.mock("./nativeActions", () => ({
  dispatchNativeMenu: vi.fn(),
}));

function buildHandlers() {
  return {
    canDispatch: vi.fn(() => true),
    activateRepo: vi.fn(),
    focusAgent: vi.fn(),
    clearRecents: vi.fn(),
    checkUpdates: vi.fn(),
    stageAll: vi.fn(),
    unstageAll: vi.fn(),
    createBranch: vi.fn(),
    renameBranch: vi.fn(),
    operationContinue: vi.fn(),
    operationAbort: vi.fn(),
    operationSkip: vi.fn(),
    copyRepoPath: vi.fn(),
    copyBranch: vi.fn(),
    copyCommit: vi.fn(),
    revealRepo: vi.fn(),
    openRemote: vi.fn(),
    open: vi.fn(),
    clone: vi.fn(),
    settings: vi.fn(),
    refresh: vi.fn(),
    toggleTheme: vi.fn(),
    themeSystem: vi.fn(),
    themeLight: vi.fn(),
    themeDark: vi.fn(),
    setTab: vi.fn(),
    shortcuts: vi.fn(),
    diagnostics: vi.fn(),
    documentation: vi.fn(),
    releaseNotes: vi.fn(),
    reportIssue: vi.fn(),
    setupTools: vi.fn(),
    enterSafeMode: vi.fn(),
    openWalkthrough: vi.fn(),
    openPermissions: vi.fn(),
    zoomIn: vi.fn(),
    zoomOut: vi.fn(),
    resetZoom: vi.fn(),
    fleet: vi.fn(),
    agents: vi.fn(),
    terminalDock: vi.fn(),
    fetch: vi.fn(),
    pull: vi.fn(),
    push: vi.fn(),
    stash: vi.fn(),
    stashPop: vi.fn(),
    rebase: vi.fn(),
    quickCommit: vi.fn(),
    undoOp: vi.fn(),
    redoOp: vi.fn(),
    palette: vi.fn(),
    focusFilter: vi.fn(),
    openRecent: vi.fn(),
    openRepo: vi.fn(),
    openDropped: vi.fn(),
    closeRepoTab: vi.fn(),
    nextRepoTab: vi.fn(),
    prevRepoTab: vi.fn(),
    reopenRepoTab: vi.fn(),
    jumpRepoTab: vi.fn(),
    openError: vi.fn(),
    setDropActive: vi.fn(),
  };
}

describe("native shell integration", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    dispatchNativeMenu.mockClear();
    invokeMock.mockReset();
    isTauriMock.mockReset().mockReturnValue(true);
    menuListener = null;
    openRepoListener = null;
    openErrorListener = null;
    dragDropListener = null;
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("no-ops all shell commands outside Tauri", async () => {
    isTauriMock.mockReturnValue(false);
    invokeMock.mockResolvedValue("ignored");

    await expect(takePendingOpen()).resolves.toBeNull();
    await expect(syncRecentMenu(["/tmp/repo"])).resolves.toBeUndefined();
    const unsubscribe = await subscribeNativeShell(buildHandlers());
    expect(menuListener).toBeNull();
    expect(dragDropListener).toBeNull();
    expect(invokeMock).not.toHaveBeenCalled();
    expect(unsubscribe).toBeTypeOf("function");
  });

  it("forwards Tauri pending-open failures as a null result", async () => {
    invokeMock.mockRejectedValue(new Error("native offline"));
    await expect(takePendingOpen()).resolves.toBeNull();
    expect(invokeMock).toHaveBeenCalledWith("cmd_take_pending_open");
  });

  it("forwards recent-repo updates to the native command", async () => {
    invokeMock.mockResolvedValue(undefined);
    await syncRecentMenu(["/tmp/repo"]);
    expect(invokeMock).toHaveBeenCalledWith("cmd_set_recent_menu", { paths: ["/tmp/repo"] });
  });

  it("wires native listeners and dispatches shell commands", async () => {
    invokeMock.mockResolvedValue("/repo/actual");
    const handlers = buildHandlers();
    const unsubscribe = await subscribeNativeShell(handlers);

    expect(menuListener).not.toBeNull();
    expect(openRepoListener).not.toBeNull();
    expect(openErrorListener).not.toBeNull();
    expect(dragDropListener).not.toBeNull();

    menuListener?.({ payload: { id: "open" } });
    expect(dispatchNativeMenu).toHaveBeenCalledWith({ id: "open" }, handlers);

    openRepoListener?.({ payload: { path: "/repo/open-repo-path" } });
    expect(handlers.openRepo).toHaveBeenCalledWith("/repo/open-repo-path");

    openErrorListener?.({ payload: "bad command" });
    expect(handlers.openError).toHaveBeenCalledWith("bad command");

    unsubscribe();
    expect(unlistenMenu).toHaveBeenCalledTimes(1);
    expect(unlistenOpenRepo).toHaveBeenCalledTimes(1);
    expect(unlistenOpenError).toHaveBeenCalledTimes(1);
    expect(unlistenDrag).toHaveBeenCalledTimes(1);
  });

  const kinds = (known: Record<string, { kind: string; canonical?: string }>) =>
    invokeMock.mockImplementation(async (command: string, payload?: { path?: string }) => {
      if (command !== "cmd_resolve_path_target") return "ok";
      const entry = known[payload?.path ?? ""];
      if (!entry) throw new Error("cannot inspect");
      return { exists: true, targetKind: entry.kind, canonicalPath: entry.canonical ?? payload?.path };
    });

  it("hands everything dropped outside a pane on, by the name Git knows it by", async () => {
    kinds({ "/tmp/a.ts": { kind: "file", canonical: "/private/tmp/a.ts" }, "/tmp/link": { kind: "file", canonical: "/x/real.ts" } });
    const handlers = buildHandlers();
    await subscribeNativeShell(handlers);

    const paths = ["/tmp/a.ts", "/tmp/link"];
    await dragDropListener?.({ payload: { type: "enter", paths } });
    await dragDropListener?.({ payload: { type: "over" } });
    await dragDropListener?.({ payload: { type: "drop", paths } });
    expect(handlers.setDropActive.mock.calls).toEqual([[true], [true], [false]]);
    expect(handlers.openDropped).toHaveBeenCalledWith(["/private/tmp/a.ts", "/tmp/link"]);

    // What cannot be inspected is still handed on; opening it reports why it failed.
    await dragDropListener?.({ payload: { type: "enter", paths: ["/denied"] } });
    await dragDropListener?.({ payload: { type: "drop", paths: ["", "/denied"] } });
    expect(handlers.openDropped).toHaveBeenLastCalledWith(["/denied"]);
  });

  function paneZone(onDrop = vi.fn(() => true)) {
    const onHover = vi.fn();
    const unregister = terminalDropZones.register({
      id: "pane-1",
      getRect: () => ({ left: 100, top: 100, width: 300, height: 200 }),
      isVisible: () => true,
      canSplitEdges: () => false,
      onHover,
      onDrop,
    });
    return { onDrop, onHover, unregister };
  }

  it("gives a drop inside a zone to the zone, told whether it is a file or a folder", async () => {
    kinds({ "/repo/src/a.ts": { kind: "file" }, "/repo/src": { kind: "directory" } });
    const { onDrop, unregister } = paneZone();
    try {
      const handlers = buildHandlers();
      await subscribeNativeShell(handlers);
      for (const [path, isFile] of [["/repo/src/a.ts", true], ["/repo/src", false]] as const) {
        await dragDropListener?.({ payload: { type: "enter", paths: [path], position: { x: 250, y: 200 } } });
        await dragDropListener?.({ payload: { type: "drop", paths: [path], position: { x: 250, y: 200 } } });
        expect(onDrop).toHaveBeenLastCalledWith([path], "center", isFile);
      }
      expect(handlers.openDropped).not.toHaveBeenCalled();
      // The veil is for the rest of the window, so a drag over a pane never raises it.
      expect(handlers.setDropActive).not.toHaveBeenCalledWith(true);
    } finally {
      unregister();
    }
  });

  it("tells the page a drag is over it, until after the drop is handed over", async () => {
    kinds({ "/a": { kind: "file" } });
    const seen: boolean[] = [];
    const stop = terminalDropZones.drag.subscribe((value) => seen.push(value !== null));
    let duringDrop: boolean | null = null;
    const { unregister } = paneZone(
      vi.fn(() => {
        duringDrop = seen.at(-1) ?? null;
        return true;
      }),
    );
    try {
      await subscribeNativeShell(buildHandlers());
      await dragDropListener?.({ payload: { type: "enter", paths: ["/a"], position: { x: 1, y: 1 } } });
      await dragDropListener?.({ payload: { type: "leave" } });
      await dragDropListener?.({ payload: { type: "over", position: { x: 1, y: 1 } } });
      await dragDropListener?.({ payload: { type: "drop", paths: ["/a"], position: { x: 250, y: 200 } } });
      expect(seen).toEqual([false, true, false, true, false]);
      expect(duringDrop).toBe(true);
    } finally {
      unregister();
      stop();
    }
  });

  it("lets go of the zone at the drop, and still delivers there once the files are known", async () => {
    let answer: (target: unknown) => void = () => {};
    invokeMock.mockImplementation((command: string) =>
      command === "cmd_resolve_path_target" ? new Promise((resolve) => (answer = resolve)) : Promise.resolve("ok"),
    );
    const { onDrop, onHover, unregister } = paneZone();
    try {
      await subscribeNativeShell(buildHandlers());
      await dragDropListener?.({ payload: { type: "enter", paths: ["/a"], position: { x: 250, y: 200 } } });
      const dropped = dragDropListener?.({ payload: { type: "drop", paths: ["/a"], position: { x: 250, y: 200 } } });
      // A held dock springs open on hover alone, and would move the target under a slow lookup.
      expect(onHover).toHaveBeenLastCalledWith(null, [], false);
      expect(onDrop).not.toHaveBeenCalled();
      answer({ exists: true, targetKind: "file", canonicalPath: "/a", folderPath: "/", fileName: "a", gitRoot: null, relativeToGitRoot: null });
      await dropped;
      expect(onDrop).toHaveBeenCalledWith(["/a"], "center", true);
    } finally {
      unregister();
    }
  });

  it("does nothing with a drop that carries no path on disk", async () => {
    const handlers = buildHandlers();
    await subscribeNativeShell(handlers);
    await dragDropListener?.({ payload: { type: "enter", paths: ["https://example.com/a.png"] } });
    await dragDropListener?.({ payload: { type: "drop", paths: ["https://example.com/a.png"] } });
    expect(handlers.openDropped).not.toHaveBeenCalled();
    expect(handlers.setDropActive).not.toHaveBeenCalled();
  });

  it("disposes already-mounted listeners when registration fails", async () => {
    const registrationFailure = new Error("listener setup failed");
    vi.spyOn(tauriEvent, "listen").mockImplementation(async (channel: string, listener: NativeListener) => {
      if (channel === "gitpulse-open-error") throw registrationFailure;
      if (channel === "gitpulse-menu") {
        menuListener = listener;
        return unlistenMenu;
      }
      if (channel === "gitpulse-open-repo") {
        openRepoListener = listener;
        return unlistenOpenRepo;
      }
      return () => {};
    });

    const handlers = buildHandlers();
    await expect(subscribeNativeShell(handlers)).rejects.toBe(registrationFailure);
    expect(unlistenMenu).toHaveBeenCalledTimes(1);
    expect(unlistenOpenRepo).toHaveBeenCalledTimes(1);
    expect(unlistenOpenError).not.toHaveBeenCalled();
    expect(unlistenDrag).toHaveBeenCalledTimes(1);
  });

  it("registers native event listeners and drag-drop handler concurrently", async () => {
    const started: string[] = [];
    const resolvers: Array<() => void> = [];
    vi.spyOn(tauriEvent, "listen").mockImplementation(
      (channel: string) =>
        new Promise<() => void>((resolve) => {
          started.push(channel);
          resolvers.push(() => resolve(() => {}));
        }),
    );

    const pending = subscribeNativeShell(buildHandlers());
    expect(started).toEqual(["gitpulse-menu", "gitpulse-open-repo", "gitpulse-open-error"]);
    for (const resolve of resolvers) resolve();
    const stop = await pending;
    stop();
  });
});
