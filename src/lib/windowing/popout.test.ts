import { beforeEach, describe, expect, it, vi } from "vitest";

const ipcMock = vi.hoisted(() => ({
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => ipcMock.invoke(...args),
}));

import {
  buildPopoutUrl,
  clearDetachedWindows,
  listDetachedWindows,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowTitle,
} from "./popout";

describe("popout windows through Rust window_layout commands", () => {
  beforeEach(() => {
    ipcMock.invoke.mockReset();
  });

  it("opens detached diff and terminal windows via cmd_window_layout_open and returns the Rust-assigned label", async () => {
    ipcMock.invoke
      .mockResolvedValueOnce({
        id: "waylode-popout-diff-1",
        kind: "diff",
        repoPath: "/work/app",
      })
      .mockResolvedValueOnce({
        id: "waylode-popout-terminal-2",
        kind: "terminal",
        repoPath: null,
      });

    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.label).toBe("waylode-popout-diff-1");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(ipcMock.invoke).toHaveBeenNthCalledWith(1, "cmd_window_layout_open", {
      kind: "diff",
      repoPath: "/work/app",
    });
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });

    const terminal = await openPopoutWindow("terminal", null, {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).toBe("waylode-popout-terminal-2");
    expect(terminal.label).not.toBe(result.label);
    expect(ipcMock.invoke).toHaveBeenNthCalledWith(2, "cmd_window_layout_open", {
      kind: "terminal",
      repoPath: null,
    });
  });

  it("reports the window as not opened, with Rust's reason, when creation fails", async () => {
    ipcMock.invoke.mockRejectedValueOnce(new Error("Maximum number of detached windows (12) reached"));
    const failed = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      baseHref: "http://localhost/",
    });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "Maximum number of detached windows (12) reached",
    });

    ipcMock.invoke.mockRejectedValueOnce("denied by capability");
    const refused = await openPopoutWindow("diff", null, {
      tauri: true,
      baseHref: "http://localhost/",
    });
    expect(refused).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "denied by capability",
    });
  });

  it("lists and clears detached windows through Rust commands", async () => {
    const entries = [
      { id: "waylode-popout-diff-1", kind: "diff", repoPath: "/work/app" },
    ];
    ipcMock.invoke.mockResolvedValueOnce(entries).mockResolvedValueOnce(undefined);

    expect(await listDetachedWindows(true)).toEqual(entries);
    expect(ipcMock.invoke).toHaveBeenNthCalledWith(1, "cmd_window_layout_list");

    await clearDetachedWindows(true);
    expect(ipcMock.invoke).toHaveBeenNthCalledWith(2, "cmd_window_layout_clear");

    expect(await listDetachedWindows(false)).toEqual([]);
    await clearDetachedWindows(false);
    expect(ipcMock.invoke).toHaveBeenCalledTimes(2);
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe(
      "http://localhost/?popout=terminal",
    );
  });
});
