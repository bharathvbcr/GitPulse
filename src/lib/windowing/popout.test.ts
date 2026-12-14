import { beforeEach, describe, expect, it, vi } from "vitest";

const tauriWindow = vi.hoisted(() => ({
  created: [] as Array<{ label: string; options: Record<string, unknown> }>,
  outcome: { kind: "created" } as { kind: "created" } | { kind: "error"; error: unknown },
  invocations: [] as Array<{ command: string; args?: Record<string, unknown> }>,
  invokeImpl: async (_command: string, _args?: Record<string, unknown>): Promise<unknown> => ({}),
}));

vi.mock("../ipc/invoke", () => ({
  invoke: (command: string, args?: Record<string, unknown>) => {
    tauriWindow.invocations.push({ command, args });
    return tauriWindow.invokeImpl(command, args);
  },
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
  buildPopoutUrl,
  claimTerminalHandoff,
  openPopoutWindow,
  parsePopoutQuery,
  popoutTerminalWindow,
  popoutWindowTitle,
  redockTerminalWindow,
  windowScopedSplitStorageKey,
} from "./popout";

describe("popout window through Tauri's own WebviewWindow", () => {
  beforeEach(() => {
    tauriWindow.created.length = 0;
    tauriWindow.invocations.length = 0;
    tauriWindow.outcome = { kind: "created" };
    tauriWindow.invokeImpl = async () => ({});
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

  it("parses opaque handoff tokens without changing legacy query shape when absent", () => {
    expect(parsePopoutQuery("?popout=terminal&handoff=tok-abc&repo=%2Fwork%2Fapp")).toEqual({
      kind: "terminal",
      repoPath: "/work/app",
      handoffToken: "tok-abc",
    });
    expect(parsePopoutQuery("?popout=terminal&repo=%2Fwork%2Fapp")).toEqual({
      kind: "terminal",
      repoPath: "/work/app",
    });
  });

  it("scopes split layout storage keys by Tauri window label while preserving main compatibility", () => {
    expect(windowScopedSplitStorageKey(null, "waylode-popout-terminal-1")).toBeNull();
    expect(windowScopedSplitStorageKey("/work/app", null)).toBe("gitpulse.terminal.splitLayout:/work/app");
    expect(windowScopedSplitStorageKey("/work/app", "main")).toBe("gitpulse.terminal.splitLayout:/work/app");
    expect(windowScopedSplitStorageKey("/work/app", "waylode-popout-terminal-1")).toBe(
      "gitpulse.terminal.splitLayout:waylode-popout-terminal-1:/work/app",
    );
    expect(windowScopedSplitStorageKey("/work/app", "waylode-popout-terminal-2")).not.toBe(
      windowScopedSplitStorageKey("/work/app", "waylode-popout-terminal-1"),
    );
  });

  it("coordinates atomic popout, single-use handoff claim, and redock via backend IPC", async () => {
    tauriWindow.invokeImpl = async (command) => {
      if (command === "cmd_window_popout_terminal") {
        return {
          window_label: "waylode-popout-terminal-1",
          handoff_token: "tok-xyz",
          detached_session_ids: ["s-1"],
        };
      }
      if (command === "cmd_window_claim_handoff") {
        return {
          window_label: "waylode-popout-terminal-1",
          source_window: "main",
          repo_path: "/work/app",
          sessions: [{ session_id: "s-1", repo_path: "/work/app", launcher: "shell", title: "zsh" }],
        };
      }
      if (command === "cmd_window_redock_terminal") {
        return {
          target_window: "main",
          redocked_session_ids: ["s-1"],
        };
      }
      return {};
    };

    const popped = await popoutTerminalWindow({
      repoPath: "/work/app",
      sessions: [{ session_id: "s-1", repo_path: "/work/app", launcher: "shell", title: "zsh" }],
    });
    expect(popped).toEqual({
      window_label: "waylode-popout-terminal-1",
      handoff_token: "tok-xyz",
      detached_session_ids: ["s-1"],
    });

    const claimed = await claimTerminalHandoff("tok-xyz");
    expect(claimed.window_label).toBe("waylode-popout-terminal-1");
    expect(claimed.sessions).toHaveLength(1);
    expect(claimed.sessions[0].session_id).toBe("s-1");

    const redocked = await redockTerminalWindow({ sessionIds: ["s-1"], closeWindow: true });
    expect(redocked).toEqual({
      target_window: "main",
      redocked_session_ids: ["s-1"],
    });

    expect(tauriWindow.invocations.map((entry) => entry.command)).toEqual([
      "cmd_window_popout_terminal",
      "cmd_window_claim_handoff",
      "cmd_window_redock_terminal",
    ]);
  });
});
