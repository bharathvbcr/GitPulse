import { beforeEach, describe, expect, it, vi } from "vitest";

const ipcMock = vi.hoisted(() => ({
  calls: [] as Array<{ cmd: string; args?: Record<string, unknown> }>,
  featuresDisabled: [] as string[],
  openOutcome: { kind: "ok" } as { kind: "ok" } | { kind: "error"; error: unknown },
}));

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    ipcMock.calls.push({ cmd, args });
    if (cmd === "cmd_features") {
      return {
        disabled: ipcMock.featuresDisabled,
        unreadable: false,
        error: null,
        knownBackground: [],
      };
    }
    if (cmd === "cmd_open_popout_window") {
      if (ipcMock.openOutcome.kind === "error") {
        throw ipcMock.openOutcome.error;
      }
      return undefined;
    }
    throw new Error(`unexpected invoke: ${cmd}`);
  }),
}));

import { HIDDEN_REASON } from "../features/clamp";
import { featureStore } from "../features/featureStore";
import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Rust cmd_open_popout_window", () => {
  beforeEach(async () => {
    ipcMock.calls.length = 0;
    ipcMock.featuresDisabled = [];
    ipcMock.openOutcome = { kind: "ok" };
    await featureStore.load();
    ipcMock.calls.length = 0;
  });

  it("opens a sized, titled window at the popout URL through cmd_open_popout_window", async () => {
    const result = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(ipcMock.calls).toEqual([
      {
        cmd: "cmd_open_popout_window",
        args: {
          label: result.label,
          url: result.url,
          title: "Waylode Diff — app",
          width: 1180,
          height: 820,
        },
      },
    ]);
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({ kind: "diff", repoPath: "/work/app" });

    const terminal = await openPopoutWindow("terminal", null, { tauri: true, baseHref: "http://localhost:1420/" });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).not.toBe(result.label);
    expect(ipcMock.calls[1]).toEqual({
      cmd: "cmd_open_popout_window",
      args: {
        label: terminal.label,
        url: terminal.url,
        title: "Waylode Terminal",
        width: 960,
        height: 620,
      },
    });
  });

  it("reports the window as not opened, with Tauri's reason, when creation fails", async () => {
    ipcMock.openOutcome = { kind: "error", error: new Error("a window with that label already exists") };
    const failed = await openPopoutWindow("terminal", "/work/app", { tauri: true, baseHref: "http://localhost/" });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    ipcMock.openOutcome = { kind: "error", error: "denied by capability" };
    const refused = await openPopoutWindow("diff", null, { tauri: true, baseHref: "http://localhost/" });
    expect(refused).toMatchObject({ opened: false, mode: "tauri", reason: "denied by capability" });
  });

  it("blocks terminal popouts when hide:terminal is active while still allowing diff popouts", async () => {
    ipcMock.featuresDisabled = ["hide:terminal"];
    await featureStore.load();
    ipcMock.calls.length = 0;

    const blocked = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(blocked).toMatchObject({
      opened: false,
      mode: "unavailable",
      reason: HIDDEN_REASON,
    });
    expect(ipcMock.calls).toEqual([]);

    const diffResult = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(diffResult.opened).toBe(true);
    expect(ipcMock.calls).toHaveLength(1);
    expect(ipcMock.calls[0].cmd).toBe("cmd_open_popout_window");
  });

  it("preserves createWebviewWindow test dependency injection", async () => {
    const createWebviewWindow = vi.fn().mockResolvedValue(undefined);
    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      createWebviewWindow,
      baseHref: "http://localhost:1420/",
    });
    expect(result.opened).toBe(true);
    expect(createWebviewWindow).toHaveBeenCalledWith(result.label, {
      url: result.url,
      title: "Waylode Diff — app",
      width: 1180,
      height: 820,
    });
    expect(ipcMock.calls).toEqual([]);
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
  });
});
