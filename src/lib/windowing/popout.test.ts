import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

import {
  POPOUT_KINDS,
  buildPopoutRelativeUrl,
  buildPopoutUrl,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowSize,
  popoutWindowTitle,
} from "./popout";

describe("popout window through Rust cmd_open_popout_window", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    invokeMock.mockResolvedValue(undefined);
  });

  it("opens a sized, titled window via cmd_open_popout_window for every surface kind", async () => {
    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(invokeMock).toHaveBeenCalledWith("cmd_open_popout_window", {
      label: result.label,
      url: "index.html?popout=diff&repo=%2Fwork%2Fapp",
      title: "Waylode Diff — app",
      width: 1180,
      height: 820,
      minWidth: 760,
      minHeight: 520,
    });
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });

    for (const kind of POPOUT_KINDS) {
      const opened = await openPopoutWindow(kind, "/work/app", {
        tauri: true,
        baseHref: "http://localhost:1420/",
      });
      expect(opened.opened).toBe(true);
      expect(opened.label).toMatch(new RegExp(`^waylode-popout-${kind}-\\d+$`));
      const size = popoutWindowSize(kind);
      expect(invokeMock).toHaveBeenLastCalledWith("cmd_open_popout_window", {
        label: opened.label,
        url: buildPopoutRelativeUrl(kind, "/work/app"),
        title: popoutWindowTitle(kind, "/work/app"),
        width: size.width,
        height: size.height,
        minWidth: size.minWidth,
        minHeight: size.minHeight,
      });
      expect(parsePopoutQuery(new URL(opened.url).search)).toEqual({
        kind,
        repoPath: "/work/app",
      });
    }
  });

  it("carries optional filePath and previewUrl metadata for detached previews", async () => {
    const doc = await openPopoutWindow("preview", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      filePath: "docs/README.md",
    });
    expect(doc.opened).toBe(true);
    expect(parsePopoutQuery(new URL(doc.url).search)).toEqual({
      kind: "preview",
      repoPath: "/work/app",
      filePath: "docs/README.md",
    });
    expect(invokeMock).toHaveBeenLastCalledWith(
      "cmd_open_popout_window",
      expect.objectContaining({
        title: "Waylode Preview — README.md",
        url: "index.html?popout=preview&repo=%2Fwork%2Fapp&file=docs%2FREADME.md",
      }),
    );

    const browser = await openPopoutWindow("preview", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      previewUrl: "http://localhost:5173",
    });
    expect(browser.opened).toBe(true);
    expect(parsePopoutQuery(new URL(browser.url).search)).toEqual({
      kind: "preview",
      repoPath: "/work/app",
      previewUrl: "http://localhost:5173",
    });
  });

  it("reports the window as not opened, with Tauri's reason, when creation fails", async () => {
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
    expect(popoutWindowTitle("explorer", "/work/app")).toBe("Waylode Explorer — app");
    expect(popoutWindowTitle("agents", "/work/app")).toBe("Waylode Agents — app");
    expect(popoutWindowTitle("mavi", "/work/app")).toBe("Waylode Mavi — app");
    expect(popoutWindowTitle("fleet", "/work/app")).toBe("Waylode Fleet — app");
    expect(popoutWindowTitle("preview", "/work/app", "src/diagram.svg")).toBe(
      "Waylode Preview — diagram.svg",
    );
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe(
      "http://localhost/?popout=terminal",
    );
    expect(parsePopoutQuery("?popout=invalid")).toBeNull();
  });
});
