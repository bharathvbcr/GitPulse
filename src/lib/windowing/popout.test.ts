import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Rust cmd_open_popout", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("opens a popout via cmd_open_popout pointing at popout.html", async () => {
    invokeMock.mockResolvedValueOnce({
      label: "waylode-popout-diff-1",
      url: "popout.html?popout=diff&repo=%2Fwork%2Fapp",
    });
    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result).toEqual({
      opened: true,
      mode: "tauri",
      label: "waylode-popout-diff-1",
      url: "popout.html?popout=diff&repo=%2Fwork%2Fapp",
    });
    expect(invokeMock).toHaveBeenCalledWith("cmd_open_popout", {
      kind: "diff",
      repoPath: "/work/app",
    });

    invokeMock.mockResolvedValueOnce({
      label: "waylode-popout-terminal-2",
      url: "popout.html?popout=terminal",
    });
    const terminal = await openPopoutWindow("terminal", null, {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).toBe("waylode-popout-terminal-2");
    expect(invokeMock).toHaveBeenCalledWith("cmd_open_popout", {
      kind: "terminal",
      repoPath: null,
    });
  });

  it("reports the window as not opened, with Rust's reason, when cmd_open_popout fails", async () => {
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

  it("still honors injected createWebviewWindow and openBrowserWindow deps for harnesses", async () => {
    const createWebviewWindow = vi.fn().mockResolvedValue(undefined);
    const tauriInjected = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      createWebviewWindow,
    });
    expect(tauriInjected.opened).toBe(true);
    expect(tauriInjected.url).toBe("http://localhost:1420/popout.html?popout=diff&repo=%2Fwork%2Fapp");
    expect(createWebviewWindow).toHaveBeenCalledTimes(1);
    expect(invokeMock).not.toHaveBeenCalled();

    const openBrowserWindow = vi.fn().mockReturnValue({});
    const browserRes = await openPopoutWindow("terminal", "/work/app", {
      tauri: false,
      baseHref: "http://localhost:1420/",
      openBrowserWindow,
    });
    expect(browserRes.opened).toBe(true);
    expect(browserRes.mode).toBe("browser");
    expect(browserRes.url).toBe("http://localhost:1420/popout.html?popout=terminal&repo=%2Fwork%2Fapp");
  });

  it("names and addresses popouts consistently using popout.html", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    const url = buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old");
    expect(url).toBe("http://localhost/popout.html?popout=terminal");
    expect(parsePopoutQuery(new URL(url).search)).toEqual({ kind: "terminal", repoPath: null });
  });
});
