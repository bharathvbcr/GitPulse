import { beforeEach, describe, expect, it, vi } from "vitest";

const tauriInvoke = vi.hoisted(() => ({
  calls: [] as Array<{ command: string; args: Record<string, unknown> }>,
  seq: 0,
  error: null as unknown,
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args: Record<string, unknown>) => {
    tauriInvoke.calls.push({ command, args });
    if (tauriInvoke.error !== null) {
      throw tauriInvoke.error;
    }
    tauriInvoke.seq += 1;
    const kind = String(args.kind ?? "diff");
    const repoPath = typeof args.repoPath === "string" && args.repoPath.trim() ? args.repoPath.trim() : null;
    const params = new URLSearchParams({ popout: kind });
    if (repoPath) params.set("repo", repoPath);
    return {
      label: `waylode-popout-${kind}-${tauriInvoke.seq}`,
      url: `index.html?${params.toString()}`,
    };
  },
}));

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Rust cmd_open_popout_window", () => {
  beforeEach(() => {
    tauriInvoke.calls.length = 0;
    tauriInvoke.seq = 0;
    tauriInvoke.error = null;
  });

  it("invokes cmd_open_popout_window and returns Rust's registered label and URL", async () => {
    const result = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.label).toBe("waylode-popout-diff-1");
    expect(result.url).toBe("index.html?popout=diff&repo=%2Fwork%2Fapp");
    expect(tauriInvoke.calls).toEqual([
      {
        command: "cmd_open_popout_window",
        args: { kind: "diff", repoPath: "/work/app" },
      },
    ]);
    expect(parsePopoutQuery(result.url.slice(result.url.indexOf("?")))).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });

    const terminal = await openPopoutWindow("terminal", null, { tauri: true, baseHref: "http://localhost:1420/" });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).toBe("waylode-popout-terminal-2");
    expect(terminal.label).not.toBe(result.label);
    expect(tauriInvoke.calls[1]).toEqual({
      command: "cmd_open_popout_window",
      args: { kind: "terminal", repoPath: null },
    });
  });

  it("reports the window as not opened, with Tauri's reason, when cmd_open_popout_window fails", async () => {
    tauriInvoke.error = new Error("a window with that label already exists");
    const failed = await openPopoutWindow("terminal", "/work/app", { tauri: true, baseHref: "http://localhost/" });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    tauriInvoke.error = "denied by capability";
    const refused = await openPopoutWindow("diff", null, { tauri: true, baseHref: "http://localhost/" });
    expect(refused).toMatchObject({ opened: false, mode: "tauri", reason: "denied by capability" });
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
  });
});
