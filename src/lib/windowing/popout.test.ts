import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeState = vi.hoisted(() => ({
  calls: [] as Array<{ cmd: string; args?: Record<string, unknown> }>,
  outcome: { kind: "ok" } as { kind: "ok" } | { kind: "error"; error: unknown },
}));

vi.mock("../ipc/invoke", () => ({
  invoke: async (cmd: string, args?: Record<string, unknown>) => {
    invokeState.calls.push({ cmd, args });
    if (invokeState.outcome.kind === "error") {
      throw invokeState.outcome.error;
    }
    return undefined;
  },
}));

import {
  buildPopoutUrl,
  openPopoutWindow,
  parsePopoutQuery,
  popoutBlockedReason,
  popoutWindowTitle,
} from "./popout";

describe("popout window through Rust cmd_open_popout_window", () => {
  beforeEach(() => {
    invokeState.calls.length = 0;
    invokeState.outcome = { kind: "ok" };
  });

  it("opens a sized, titled window via cmd_open_popout_window in Tauri mode", async () => {
    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      disabledFeatures: [],
    });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(invokeState.calls).toEqual([
      {
        cmd: "cmd_open_popout_window",
        args: {
          label: result.label,
          kind: "diff",
          repoPath: "/work/app",
          title: "Waylode Diff — app",
          width: 1180,
          height: 820,
        },
      },
    ]);
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });

    const terminal = await openPopoutWindow("terminal", null, {
      tauri: true,
      baseHref: "http://localhost:1420/",
      disabledFeatures: [],
    });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).not.toBe(result.label);
    expect(invokeState.calls[1]).toEqual({
      cmd: "cmd_open_popout_window",
      args: {
        label: terminal.label,
        kind: "terminal",
        repoPath: null,
        title: "Waylode Terminal",
        width: 960,
        height: 620,
      },
    });
  });

  it("reports the window as not opened, with Tauri's reason, when creation fails", async () => {
    invokeState.outcome = {
      kind: "error",
      error: new Error("a window with that label already exists"),
    };
    const failed = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      baseHref: "http://localhost/",
      disabledFeatures: [],
    });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    invokeState.outcome = { kind: "error", error: "denied by capability" };
    const refused = await openPopoutWindow("diff", null, {
      tauri: true,
      baseHref: "http://localhost/",
      disabledFeatures: [],
    });
    expect(refused).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "denied by capability",
    });
  });

  it("refuses to spawn a terminal popout when hide:terminal is enabled while still allowing diff popouts", async () => {
    expect(popoutBlockedReason("terminal", ["hide:terminal"])).toBeTruthy();
    expect(popoutBlockedReason("diff", ["hide:terminal"])).toBeNull();

    const createWebviewWindow = vi.fn();
    const blocked = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      createWebviewWindow,
      disabledFeatures: ["hide:terminal"],
      baseHref: "http://localhost/",
    });
    expect(blocked.opened).toBe(false);
    expect(blocked.reason).toContain("Hidden in Settings");
    expect(createWebviewWindow).not.toHaveBeenCalled();
    expect(invokeState.calls).toHaveLength(0);

    const diffAllowed = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      disabledFeatures: ["hide:terminal"],
      baseHref: "http://localhost/",
    });
    expect(diffAllowed.opened).toBe(true);
    expect(invokeState.calls).toHaveLength(1);
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe(
      "http://localhost/?popout=terminal",
    );
  });
});
