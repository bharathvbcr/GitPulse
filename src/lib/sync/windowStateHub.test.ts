import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  hydrateWindowStateHub,
  isWindowStateHubActive,
  setWindowStateBridgeForTests,
  syncSetEditorDrafts,
  syncSetKeymap,
  syncSetMaviState,
  syncSetTheme,
  syncTerminalSlot,
  syncUpdateWorkspace,
  WINDOW_STATE_DELTA_EVENT,
  type WindowStateBridge,
  type WindowStateDelta,
  type WindowStateSnapshot,
} from "./windowStateHub";
import {
  clearEditorDraftRegistryForTests,
  hasUnsavedEditorDrafts,
  recordEditorDrafts,
  unsavedEditorDrafts,
} from "../files/editorDraftRegistry";
import {
  createSessionRegistry,
  SessionCapacityError,
  sessionsByRepo,
} from "../terminal/sessionRegistry";
import { quitRisks } from "../terminal/quitGuard";
import { createThemeStore } from "../stores/themeStore";

function createFakeHubBridge(initial?: Partial<WindowStateSnapshot>) {
  let revision = initial?.revision ?? 0;
  let migratedLegacy = initial?.migratedLegacy ?? true;
  let theme = initial?.theme ?? ("system" as const);
  let keymap: unknown = initial?.keymap;
  let workspace: unknown = initial?.workspace;
  let workspaceEpoch = initial?.workspaceEpoch ?? 0;
  let terminalSessions = [...(initial?.terminalSessions ?? [])];
  let editorDrafts = structuredClone(initial?.editorDrafts ?? {});
  let mavi = structuredClone(initial?.mavi ?? {});
  const listeners = new Set<(event: { payload: WindowStateDelta }) => void>();
  const calls: Array<{ cmd: string; args?: Record<string, unknown> }> = [];
  let windowLabel = "main";
  let sessionLimit = 32;

  const emit = (delta: WindowStateDelta) => {
    for (const listener of listeners) {
      listener({ payload: delta });
    }
  };

  const snapshot = (): WindowStateSnapshot => ({
    revision,
    migratedLegacy,
    theme,
    ...(keymap !== undefined ? { keymap } : {}),
    ...(workspace !== undefined ? { workspace } : {}),
    workspaceEpoch,
    terminalSessions: structuredClone(terminalSessions),
    editorDrafts: structuredClone(editorDrafts),
    mavi: structuredClone(mavi),
  });

  const bridge: WindowStateBridge = {
    isActive: () => true,
    windowLabel: async () => windowLabel,
    listen: async (event, handler) => {
      if (event === WINDOW_STATE_DELTA_EVENT) listeners.add(handler);
      return () => listeners.delete(handler);
    },
    call: async <T>(cmd: string, args?: Record<string, unknown>): Promise<T> => {
      calls.push({ cmd, args });
      switch (cmd) {
        case "cmd_sync_snapshot":
          return snapshot() as T;
        case "cmd_sync_migrate_legacy": {
          const payload = (args?.payload ?? {}) as Record<string, unknown>;
          if (!migratedLegacy) {
            migratedLegacy = true;
            if (payload.theme) theme = payload.theme as typeof theme;
            if (payload.keymap) keymap = payload.keymap;
            if (payload.workspace) {
              workspace = payload.workspace;
              workspaceEpoch = Number(payload.workspaceEpoch ?? 1) || 1;
            }
            if (payload.mavi) mavi = payload.mavi as typeof mavi;
            revision += 1;
          }
          return snapshot() as T;
        }
        case "cmd_sync_set_theme": {
          theme = args?.preference as typeof theme;
          revision += 1;
          const delta: WindowStateDelta = { revision, originWindow: windowLabel, theme };
          emit(delta);
          return delta as T;
        }
        case "cmd_sync_set_keymap": {
          keymap = args?.keymap;
          revision += 1;
          const delta: WindowStateDelta = { revision, originWindow: windowLabel, keymap };
          emit(delta);
          return delta as T;
        }
        case "cmd_sync_update_workspace": {
          if (args?.bumpEpoch !== false || workspaceEpoch === 0) workspaceEpoch += 1;
          workspace = { ...(args?.workspace as Record<string, unknown>), epoch: workspaceEpoch };
          revision += 1;
          const delta: WindowStateDelta = {
            revision,
            originWindow: windowLabel,
            workspace,
            workspaceEpoch,
          };
          emit(delta);
          return delta as T;
        }
        case "cmd_sync_terminal_slot": {
          const op = args?.op as Record<string, unknown>;
          if (op.kind === "reserve") {
            const rec = op.record as WindowStateSnapshot["terminalSessions"][number];
            if (terminalSessions.some((s) => s.key === rec.key)) {
              return { status: "alreadyReserved", key: rec.key } as T;
            }
            if (terminalSessions.length >= sessionLimit) {
              return { status: "capacityExceeded", limit: sessionLimit } as T;
            }
            terminalSessions.push(rec);
          } else if (op.kind === "adopt") {
            const rec = op.record as WindowStateSnapshot["terminalSessions"][number];
            terminalSessions.push(rec);
          } else if (op.kind === "release") {
            terminalSessions = terminalSessions.filter((s) => s.key !== op.key);
          } else if (op.kind === "update") {
            const patch = op.patch as Record<string, unknown>;
            terminalSessions = terminalSessions.map((s) =>
              s.key === op.key ? { ...s, ...patch } : s,
            );
          }
          revision += 1;
          const delta: WindowStateDelta = {
            revision,
            originWindow: windowLabel,
            terminalSessions: structuredClone(terminalSessions),
          };
          emit(delta);
          return { status: "ok", delta } as T;
        }
        case "cmd_sync_set_editor_drafts": {
          const repo = String(args?.repo ?? "");
          const owner = String(args?.owner ?? "files");
          const paths = (args?.paths as string[]) ?? [];
          if (paths.length === 0) {
            delete editorDrafts[windowLabel]?.[repo]?.[owner];
          } else {
            editorDrafts[windowLabel] ??= {};
            editorDrafts[windowLabel]![repo] ??= {};
            editorDrafts[windowLabel]![repo]![owner] = [...paths].sort();
          }
          revision += 1;
          const delta: WindowStateDelta = {
            revision,
            originWindow: windowLabel,
            editorDrafts: structuredClone(editorDrafts),
          };
          emit(delta);
          return delta as T;
        }
        case "cmd_sync_set_mavi_state": {
          const patch = (args?.patch ?? {}) as Record<string, unknown>;
          mavi = { ...mavi, ...patch };
          revision += 1;
          const delta: WindowStateDelta = {
            revision,
            originWindow: windowLabel,
            mavi: structuredClone(mavi),
          };
          emit(delta);
          return delta as T;
        }
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    },
  };

  return {
    bridge,
    calls,
    emit,
    setWindowLabel(label: string) {
      windowLabel = label;
    },
    setSessionLimit(limit: number) {
      sessionLimit = limit;
    },
    destroyWindow(label: string) {
      delete editorDrafts[label];
      terminalSessions = terminalSessions.filter((s) => s.windowLabel !== label);
      revision += 1;
      emit({
        revision,
        originWindow: label,
        editorDrafts: structuredClone(editorDrafts),
        terminalSessions: structuredClone(terminalSessions),
      });
    },
  };
}

afterEach(() => {
  setWindowStateBridgeForTests(null);
  clearEditorDraftRegistryForTests();
  vi.unstubAllGlobals();
});

describe("WindowStateHub frontend sync", () => {
  it("hydrates theme, keymap, workspace, terminals, drafts, and Mavi in one snapshot round trip", async () => {
    const fake = createFakeHubBridge({
      revision: 5,
      migratedLegacy: true,
      theme: "light",
      workspaceEpoch: 4,
      terminalSessions: [
        {
          key: "popout-term-1",
          windowLabel: "waylode-popout-terminal-1",
          repoPath: "/repos/alpha",
          label: "Claude",
          launcher: "claude",
          status: "running",
          sessionId: "term-popout-1",
        },
      ],
      editorDrafts: {
        "waylode-popout-diff-1": {
          "/repos/alpha": { documents: ["src/app.ts"] },
        },
      },
    });
    setWindowStateBridgeForTests(fake.bridge);

    const theme = createThemeStore();
    const registry = createSessionRegistry({ syncWithHub: true });

    const snap = await hydrateWindowStateHub();
    expect(snap?.revision).toBe(5);
    expect(fake.calls.filter((c) => c.cmd === "cmd_sync_snapshot")).toHaveLength(1);
    expect(theme.preference()).toBe("light");
    expect(hasUnsavedEditorDrafts()).toBe(true);
    expect(unsavedEditorDrafts()).toEqual([{ repo: "/repos/alpha", paths: ["src/app.ts"] }]);

    // Terminal sessions from popout appear in main-window projections, badges, and quitRisks.
    const sessions = get(registry);
    expect(sessions).toHaveLength(1);
    expect(sessionsByRepo(sessions).get("/repos/alpha")).toBe(1);
    const risks = await quitRisks(sessions, {
      invoke: vi.fn().mockResolvedValue([]),
    });
    expect(risks).toEqual([{ label: "Claude", repoPath: "/repos/alpha" }]);
  });

  it("migrates legacy localStorage keys once on first launch", async () => {
    const store = new Map<string, string>([
      ["gitpulse_theme_preference", "dark"],
      ["waylode.keymap.v1", JSON.stringify({ preset: "vim-triage", leaderKey: "Ctrl+Space" })],
      [
        "gitpulse_workspace_v1",
        JSON.stringify({ version: 1, epoch: 7, tabs: [{ path: "/repos/one" }], activePath: "/repos/one" }),
      ],
      ["gitpulse.mavi.threads.v1", JSON.stringify([{ key: "t1" }])],
    ]);
    vi.stubGlobal("localStorage", {
      getItem: (k: string) => store.get(k) ?? null,
      setItem: (k: string, v: string) => store.set(k, v),
      removeItem: (k: string) => store.delete(k),
    });

    const fake = createFakeHubBridge({ revision: 0, migratedLegacy: false });
    setWindowStateBridgeForTests(fake.bridge);

    const snap = await hydrateWindowStateHub();
    expect(snap?.migratedLegacy).toBe(true);
    expect(snap?.theme).toBe("dark");
    expect(snap?.workspaceEpoch).toBe(7);
    expect(fake.calls.filter((c) => c.cmd === "cmd_sync_migrate_legacy")).toHaveLength(1);
  });

  it("enforces the 32-session cap atomically across windows via SessionCapacityError", async () => {
    const existing = Array.from({ length: 31 }, (_, i) => ({
      key: `existing-${i}`,
      windowLabel: "main",
      repoPath: "/repos/app",
      label: "Shell",
      launcher: "shell",
      status: "running",
    }));
    const fake = createFakeHubBridge({ revision: 1, terminalSessions: existing });
    setWindowStateBridgeForTests(fake.bridge);
    await hydrateWindowStateHub();

    const registry = createSessionRegistry({ syncWithHub: true });
    const [first, second] = await Promise.allSettled([
      registry.reserveAsync({
        key: "win-1-slot",
        repoPath: "/repos/app",
        label: "Shell",
        status: "starting",
        close: async () => {},
      }),
      registry.reserveAsync({
        key: "win-2-slot",
        repoPath: "/repos/app",
        label: "Shell",
        status: "starting",
        close: async () => {},
      }),
    ]);

    const fulfilled = [first, second].filter((r) => r.status === "fulfilled");
    const rejected = [first, second].filter((r) => r.status === "rejected");
    expect(fulfilled).toHaveLength(1);
    expect(rejected).toHaveLength(1);
    expect((rejected[0] as PromiseRejectedResult).reason).toBeInstanceOf(SessionCapacityError);
    expect(((rejected[0] as PromiseRejectedResult).reason as SessionCapacityError).limit).toBe(32);
  });

  it("immediately clears closed popout drafts from hasUnsavedEditorDrafts on WindowEvent::Destroyed delta", async () => {
    const fake = createFakeHubBridge({
      revision: 1,
      editorDrafts: {
        "waylode-popout-diff-1": {
          "/repos/app": { documents: ["README.md"] },
        },
      },
    });
    setWindowStateBridgeForTests(fake.bridge);
    await hydrateWindowStateHub();

    expect(hasUnsavedEditorDrafts()).toBe(true);
    expect(unsavedEditorDrafts()).toEqual([{ repo: "/repos/app", paths: ["README.md"] }]);

    // Rust broadcasts cleanup delta on WindowEvent::Destroyed for the popout.
    fake.destroyWindow("waylode-popout-diff-1");

    expect(hasUnsavedEditorDrafts()).toBe(false);
    expect(unsavedEditorDrafts()).toEqual([]);
  });

  it("forwards typed mutations through hub commands and advances revisions monotonically", async () => {
    const fake = createFakeHubBridge({ revision: 1 });
    setWindowStateBridgeForTests(fake.bridge);
    await hydrateWindowStateHub();

    const d1 = await syncSetTheme("light");
    const d2 = await syncSetKeymap({ preset: "vim-triage" });
    const d3 = await syncUpdateWorkspace({ version: 1, tabs: [] }, true);
    const d4 = await syncSetEditorDrafts("/repos/app", "documents", ["a.ts"]);
    const d5 = await syncSetMaviState({ panes: { keys: [null], focused: 0 } });
    const slotRes = await syncTerminalSlot({
      kind: "reserve",
      record: {
        key: "k1",
        windowLabel: "main",
        repoPath: "/repos/app",
        label: "Shell",
        status: "running",
      },
    });

    expect(d1?.revision).toBe(2);
    expect(d2?.revision).toBe(3);
    expect(d3?.revision).toBe(4);
    expect(d3?.workspaceEpoch).toBe(1);
    expect(d4?.revision).toBe(5);
    expect(d5?.revision).toBe(6);
    expect(slotRes?.status).toBe("ok");

    recordEditorDrafts("/repos/app", ["b.ts"], "files");
    expect(hasUnsavedEditorDrafts()).toBe(true);
  });

  it("stays inactive under mocked __TAURI_INTERNALS__ until hydrateWindowStateHub() boots the hub", async () => {
    const g = globalThis as unknown as {
      window?: {
        __TAURI_INTERNALS__?: { invoke: ReturnType<typeof vi.fn>; transformCallback: (cb: unknown) => unknown };
        __TAURI_EVENT_PLUGIN_INTERNALS__?: { unregisterListener: () => void };
      };
    };
    const prevWindow = g.window;
    const invokeSpy = vi.fn(async (cmd: string) => {
      if (cmd.startsWith("plugin:event|")) return 1;
      if (cmd === "cmd_sync_snapshot") {
        return {
          revision: 0,
          migratedLegacy: true,
          theme: "dark",
          workspaceEpoch: 0,
          terminalSessions: [],
          editorDrafts: {},
          mavi: {},
        };
      }
      throw new Error(`Unexpected command: ${cmd}`);
    });
    g.window = {
      __TAURI_INTERNALS__: {
        invoke: invokeSpy,
        transformCallback: (cb: unknown) => cb,
      },
      __TAURI_EVENT_PLUGIN_INTERNALS__: {
        unregisterListener: () => {},
      },
    };
    try {
      setWindowStateBridgeForTests(null);
      expect(isWindowStateHubActive()).toBe(false);
      expect(await syncUpdateWorkspace({ version: 1, tabs: [] }, true)).toBeNull();
      expect(invokeSpy).not.toHaveBeenCalled();

      const snap = await hydrateWindowStateHub();
      expect(isWindowStateHubActive()).toBe(true);
      expect(snap?.revision).toBe(0);
      expect(invokeSpy.mock.calls.some(([cmd]) => cmd === "cmd_sync_snapshot")).toBe(true);
    } finally {
      setWindowStateBridgeForTests(null);
      if (prevWindow === undefined) {
        delete g.window;
      } else {
        g.window = prevWindow;
      }
    }
  });
});
