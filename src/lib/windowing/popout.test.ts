import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Rust cmd_open_popout_window", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockResolvedValue(undefined);
  });

  it("opens a sized, titled window via IPC with normalized repoPath", async () => {
    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(invokeMock).toHaveBeenCalledWith("cmd_open_popout_window", {
      label: result.label,
      kind: "diff",
      repoPath: "/work/app",
      title: "Waylode Diff — app",
      width: 1180,
      height: 820,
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
    expect(terminal.label).not.toBe(result.label);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_open_popout_window", {
      label: terminal.label,
      kind: "terminal",
      repoPath: null,
      title: "Waylode Terminal",
      width: 960,
      height: 620,
    });
  });

  it("reports the window as not opened, with the IPC reason, when creation fails", async () => {
    invokeMock.mockRejectedValueOnce(new Error("a window with that label already exists"));
    const failed = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      baseHref: "http://localhost/",
    });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });

    invokeMock.mockRejectedValueOnce("denied by capability");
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

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe(
      "http://localhost/?popout=terminal",
    );
  });
});
