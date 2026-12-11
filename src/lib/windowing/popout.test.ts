import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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

import {
  WINDOW_LOCAL_MENU_ACTIONS,
  buildPopoutUrl,
  focusMainWindow,
  isWindowLocalMenuAction,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowTitle,
  redockPopoutWindow,
  resolvePopoutShortcut,
  stepLocalZoom,
} from "./popout";
import { resolveKeymap } from "../keyboard/keymap";
import { DEFAULT_KEYS, KEY_ACTION_CATALOG } from "../stores/keymapStore";
import { buildCommands } from "../palette/catalog";
import { get } from "svelte/store";
import { repoStore } from "../stores/repoStore";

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
});

describe("popout window commands, keyboard scoping, and local zoom", () => {
  it("invokes focus-main and redock Tauri commands cleanly", async () => {
    const calls: Array<{ command: string; args?: Record<string, unknown> }> = [];
    const invokeMock = async <T,>(command: string, args?: Record<string, unknown>): Promise<T> => {
      calls.push({ command, args });
      return undefined as T;
    };

    expect(await focusMainWindow({ tauri: false })).toBe(false);
    expect(await focusMainWindow({ tauri: true, invoke: invokeMock })).toBe(true);
    expect(await redockPopoutWindow("diff", "/work/repo", { tauri: true, invoke: invokeMock })).toBe(true);
    expect(await redockPopoutWindow("terminal", null, { tauri: true, invoke: invokeMock })).toBe(true);

    expect(calls).toEqual([
      { command: "cmd_focus_main_window", args: undefined },
      { command: "cmd_redock_popout_window", args: { kind: "diff", repoPath: "/work/repo" } },
      { command: "cmd_redock_popout_window", args: { kind: "terminal", repoPath: null } },
    ]);

    const failingInvoke = async <T,>(): Promise<T> => {
      throw new Error("window closed");
    };
    expect(await focusMainWindow({ tauri: true, invoke: failingInvoke })).toBe(false);
    expect(await redockPopoutWindow("diff", null, { tauri: true, invoke: failingInvoke })).toBe(false);
  });

  it("resolves popout-scoped shortcuts on macOS and non-macOS while ignoring main-window overlay chords", () => {
    const base = { metaKey: false, ctrlKey: false, altKey: false, shiftKey: false };
    // macOS chords
    expect(resolvePopoutShortcut({ ...base, metaKey: true, shiftKey: true, key: "D", code: "KeyD" }, true)).toBe("redock");
    expect(resolvePopoutShortcut({ ...base, metaKey: true, shiftKey: true, key: "M", code: "KeyM" }, true)).toBe("focus-main");
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "f", code: "KeyF" }, true)).toBe("find");
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "r", code: "KeyR" }, true)).toBe("refresh");
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "=" }, true)).toBe("zoom-in");
    expect(resolvePopoutShortcut({ ...base, metaKey: true, shiftKey: true, key: "+" }, true)).toBe("zoom-in");
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "-" }, true)).toBe("zoom-out");
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "0" }, true)).toBe("zoom-reset");

    // Linux / Windows chords
    expect(resolvePopoutShortcut({ ...base, ctrlKey: true, shiftKey: true, key: "D", code: "KeyD" }, false)).toBe("redock");
    expect(resolvePopoutShortcut({ ...base, ctrlKey: true, shiftKey: true, key: "M", code: "KeyM" }, false)).toBe("focus-main");
    expect(resolvePopoutShortcut({ ...base, ctrlKey: true, key: "f", code: "KeyF" }, false)).toBe("find");
    expect(resolvePopoutShortcut({ ...base, ctrlKey: true, key: "r", code: "KeyR" }, false)).toBe("refresh");
    expect(resolvePopoutShortcut({ ...base, ctrlKey: true, key: "=" }, false)).toBe("zoom-in");
    expect(resolvePopoutShortcut({ ...base, ctrlKey: true, key: "-" }, false)).toBe("zoom-out");
    expect(resolvePopoutShortcut({ ...base, ctrlKey: true, key: "0" }, false)).toBe("zoom-reset");

    // Main-window overlay / surface chords must NOT be intercepted in popouts
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "k", code: "KeyK" }, true)).toBeNull();
    expect(resolvePopoutShortcut({ ...base, shiftKey: true, key: "?" }, true)).toBeNull();
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "," }, true)).toBeNull();
    expect(resolvePopoutShortcut({ ...base, metaKey: true, key: "/" }, true)).toBeNull();
    expect(resolvePopoutShortcut({ ...base, metaKey: true, shiftKey: true, key: "F", code: "KeyF" }, true)).toBeNull();
    expect(resolvePopoutShortcut({ ...base, metaKey: true, shiftKey: true, key: "A", code: "KeyA" }, true)).toBeNull();
    expect(resolvePopoutShortcut({ ...base, altKey: true, shiftKey: true, key: "Z", code: "KeyZ" }, true)).toBeNull();
  });

  it("steps and clamps per-window local zoom without mutating shared preferences", () => {
    expect(stepLocalZoom(1, "in")).toBe(1.05);
    expect(stepLocalZoom(1, "out")).toBe(0.95);
    expect(stepLocalZoom(1.25, "reset")).toBe(1);
    expect(stepLocalZoom(1.5, "in")).toBe(1.5);
    expect(stepLocalZoom(0.75, "out")).toBe(0.75);
  });

  it("partitions window-local native menu actions from main-window actions", () => {
    for (const id of WINDOW_LOCAL_MENU_ACTIONS) {
      expect(isWindowLocalMenuAction(id)).toBe(true);
    }
    for (const id of ["palette", "settings", "shortcuts", "fleet", "agents", "terminal-dock", "fetch", "open"]) {
      expect(isWindowLocalMenuAction(id)).toBe(false);
    }
  });

  it("registers popout commands in palette catalog, keymap specs, and keymapStore", () => {
    const keymapIds = resolveKeymap({}, "macos").map((b) => b.id);
    expect(keymapIds).toContain("window.popout_diff");
    expect(keymapIds).toContain("window.popout_terminal");
    expect(keymapIds).toContain("window.redock");
    expect(keymapIds).toContain("window.focus_main");

    const catalogIds = KEY_ACTION_CATALOG.map((a) => a.id);
    expect(catalogIds).toContain("window.popout_diff");
    expect(catalogIds).toContain("window.popout_terminal");
    expect(catalogIds).toContain("window.redock");
    expect(catalogIds).toContain("window.focus_main");
    expect(DEFAULT_KEYS.global["CmdOrCtrl+Shift+D"]).toBe("window.redock");
    expect(DEFAULT_KEYS.global["CmdOrCtrl+Shift+M"]).toBe("window.focus_main");

    const commands = buildCommands({ ...get(repoStore), currentPath: "/work/app", isLoading: false }, () => {});
    const ids = commands.map((c) => c.id);
    expect(ids).toContain("window:popout-diff");
    expect(ids).toContain("window:popout-terminal");
    expect(ids).toContain("window:redock");
    expect(ids).toContain("window:focus-main");
  });

  it("keeps PopoutShell banner controls, local zoom, and App.svelte popout gating intact", () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const popoutShell = readFileSync(join(here, "..", "components", "PopoutShell.svelte"), "utf8");
    const appSource = readFileSync(join(here, "..", "..", "App.svelte"), "utf8");

    expect(popoutShell).toContain('data-testid="popout-focus-main-btn"');
    expect(popoutShell).toContain('data-testid="popout-redock-btn"');
    expect(popoutShell).toContain("applyUiScale");
    expect(popoutShell).not.toContain("interfaceStore.zoomIn");
    expect(popoutShell).not.toContain("interfaceStore.zoomOut");
    expect(popoutShell).not.toContain("interfaceStore.resetZoom");
    expect(popoutShell).not.toContain("CommandPalette");
    expect(popoutShell).not.toContain("SettingsModal");
    expect(popoutShell).not.toContain("ShortcutsModal");

    // App.svelte returns early in onMount when isPopoutMode is true, gating
    // handleGlobalKeydown and cmd_set_menu_state.
    const onMountIdx = appSource.indexOf("onMount(() => {");
    const gateIdx = appSource.indexOf("if (isPopoutMode)", onMountIdx);
    const keydownIdx = appSource.indexOf("handleGlobalKeydown", onMountIdx);
    const menuSyncIdx = appSource.indexOf("cmd_set_menu_state", onMountIdx);
    expect(gateIdx).toBeGreaterThan(onMountIdx);
    expect(gateIdx).toBeLessThan(keydownIdx);
    expect(gateIdx).toBeLessThan(menuSyncIdx);
  });
});
