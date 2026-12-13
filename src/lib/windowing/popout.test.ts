import { beforeEach, describe, expect, it, vi } from "vitest";

const ipcMock = vi.hoisted(() => ({
  calls: [] as Array<{ cmd: string; args?: Record<string, unknown> }>,
  error: null as unknown,
}));

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    ipcMock.calls.push({ cmd, args });
    if (ipcMock.error !== null) throw ipcMock.error;
  }),
}));

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through native cmd_open_popout_window", () => {
  beforeEach(() => {
    ipcMock.calls.length = 0;
    ipcMock.error = null;
  });

  it("invokes cmd_open_popout_window with sized, titled options at the popout URL", async () => {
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
    ipcMock.error = new Error("a window with that label already exists");
    const failed = await openPopoutWindow("terminal", "/work/app", { tauri: true, baseHref: "http://localhost/" });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    ipcMock.error = "denied by capability";
    const refused = await openPopoutWindow("diff", null, { tauri: true, baseHref: "http://localhost/" });
    expect(refused).toMatchObject({ opened: false, mode: "tauri", reason: "denied by capability" });
  });

  it("preserves injected createWebviewWindow and browser opener paths for tests", async () => {
    const createWebviewWindow = vi.fn().mockResolvedValue(undefined);
    const tauriInjected = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      createWebviewWindow,
    });
    expect(tauriInjected.opened).toBe(true);
    expect(createWebviewWindow).toHaveBeenCalledWith(tauriInjected.label, {
      url: tauriInjected.url,
      title: "Waylode Diff — app",
      width: 1180,
      height: 820,
    });
    expect(ipcMock.calls).toHaveLength(0);

    const openBrowserWindow = vi.fn().mockReturnValue({});
    const browserResult = await openPopoutWindow("terminal", null, {
      tauri: false,
      baseHref: "http://localhost:1420/",
      openBrowserWindow,
    });
    expect(browserResult).toMatchObject({ opened: true, mode: "browser" });
    expect(openBrowserWindow).toHaveBeenCalledWith(browserResult.url, browserResult.label);
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
  });
});
