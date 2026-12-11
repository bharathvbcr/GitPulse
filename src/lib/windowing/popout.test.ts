import { beforeEach, describe, expect, it, vi } from "vitest";

const tauriWindow = vi.hoisted(() => ({
  created: [] as Array<{ label: string; options: Record<string, unknown> }>,
  outcome: { kind: "created" } as { kind: "created" } | { kind: "error"; error: unknown },
}));

vi.mock("@tauri-apps/api/webviewWindow", () => ({
  WebviewWindow: class {
    private readonly handlers = new Map<string, (payload?: unknown) => void>();
    constructor(label: string, options: Record<string, unknown>) {
      tauriWindow.created.push({ label, options });
      // The real window reports its outcome after the listeners are attached.
      queueMicrotask(() => {
        const outcome = tauriWindow.outcome;
        if (outcome.kind === "created") this.handlers.get("tauri://created")?.();
        else this.handlers.get("tauri://error")?.(outcome.error);
      });
    }
    once(event: string, handler: (payload?: unknown) => void): Promise<() => void> {
      this.handlers.set(event, handler);
      return Promise.resolve(() => {});
    }
  },
}));

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Tauri's own WebviewWindow", () => {
  beforeEach(() => {
    tauriWindow.created.length = 0;
    tauriWindow.outcome = { kind: "created" };
  });

  it("opens a sized, titled window at the popout URL once Tauri reports it created", async () => {
    const result = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(tauriWindow.created).toEqual([
      {
        label: result.label,
        options: { url: result.url, title: "Waylode Diff — app", width: 1180, height: 820 },
      },
    ]);
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({ kind: "diff", repoPath: "/work/app" });

    const terminal = await openPopoutWindow("terminal", null, { tauri: true, baseHref: "http://localhost:1420/" });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).not.toBe(result.label);
    expect(tauriWindow.created[1].options).toMatchObject({ title: "Waylode Terminal", width: 960, height: 620 });
  });

  it("reports the window as not opened, with Tauri's reason, when creation fails", async () => {
    tauriWindow.outcome = { kind: "error", error: new Error("a window with that label already exists") };
    const failed = await openPopoutWindow("terminal", "/work/app", { tauri: true, baseHref: "http://localhost/" });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    tauriWindow.outcome = { kind: "error", error: "denied by capability" };
    const refused = await openPopoutWindow("diff", null, { tauri: true, baseHref: "http://localhost/" });
    expect(refused).toMatchObject({ opened: false, mode: "tauri", reason: "denied by capability" });
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
  });

  it("registers created popout metadata with Rust via registerWindow", async () => {
    const registered: Array<{ label: string; kind: string; title: string; repoPath: string | null }> = [];
    const result = await openPopoutWindow("diff", "/code/waylode", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      registerWindow: (entry) => {
        registered.push(entry);
      },
    });
    expect(result.opened).toBe(true);
    expect(registered).toEqual([
      {
        label: result.label,
        kind: "diff",
        title: "Waylode Diff — waylode",
        repoPath: "/code/waylode",
      },
    ]);
  });
});

import { buildPopoutCommands } from "../palette/catalog";
import { dispatchNativeMenu, type NativeMenuHandlers } from "../desktop/nativeActions";

describe("popout command palette & window action dispatch", () => {
  it("builds popout-scoped Open Windows and Window Actions entries", () => {
    const focused: string[] = [];
    let redocked = false;
    const items = buildPopoutCommands({
      kind: "diff",
      repoPath: "/code/waylode",
      currentWindowLabel: "waylode-popout-diff-1",
      openWindows: [
        { label: "main", kind: "main", title: "Waylode — Main Window", repoPath: "/code/waylode", focused: false },
        { label: "waylode-popout-diff-1", kind: "diff", title: "Detached Diff — waylode", repoPath: "/code/waylode", focused: true },
        { label: "waylode-popout-terminal-2", kind: "terminal", title: "Detached Terminal — waylode", repoPath: "/code/waylode", focused: false },
      ],
      onFocusWindow: (label) => { focused.push(label); },
      onRedock: () => { redocked = true; },
      onFind: () => {},
      onRefresh: () => {},
      onToggleTheme: () => {},
      onZoomIn: () => {},
      onZoomOut: () => {},
      onResetZoom: () => {},
    });

    const openWindowItems = items.filter((item) => item.category === "Open Windows");
    expect(openWindowItems).toHaveLength(3);
    expect(openWindowItems[1].badge).toBe("Current");
    expect(openWindowItems[1].disabledReason).toBeTruthy();
    expect(openWindowItems[0].disabledReason).toBeUndefined();

    openWindowItems[0].action();
    expect(focused).toEqual(["main"]);

    const redockItem = items.find((item) => item.id === "popout:redock");
    expect(redockItem?.shortcut).toBe("⌘⇧D");
    redockItem?.action();
    expect(redocked).toBe(true);

    expect(items.some((item) => item.id === "popout:find")).toBe(true);
    expect(items.some((item) => item.id === "popout:refresh")).toBe(true);
  });

  it("routes focus-window, redock-focused-window, and detach-active-pane in dispatchNativeMenu", () => {
    const calls: string[] = [];
    const handlers = {
      focusWindow: (label: string) => calls.push(`focus:${label}`),
      redockFocusedWindow: () => calls.push("redock"),
      detachActivePane: () => calls.push("detach"),
    } as unknown as NativeMenuHandlers;

    expect(dispatchNativeMenu({ id: "focus-window", path: "waylode-popout-diff-1" }, handlers)).toBe(true);
    expect(dispatchNativeMenu({ id: "focus-window" }, handlers)).toBe(false);
    expect(dispatchNativeMenu({ id: "redock-focused-window" }, handlers)).toBe(true);
    expect(dispatchNativeMenu({ id: "detach-active-pane" }, handlers)).toBe(true);
    expect(calls).toEqual(["focus:waylode-popout-diff-1", "redock", "detach"]);
  });
});
