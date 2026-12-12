import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeSpy = vi.hoisted(() =>
  vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
);

vi.mock("../ipc/invoke", () => ({
  invoke: invokeSpy,
}));

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Rust cmd_open_diff_popout", () => {
  beforeEach(() => {
    invokeSpy.mockReset();
    invokeSpy.mockResolvedValue(undefined);
  });

  it("opens a sized, titled diff window via cmd_open_diff_popout", async () => {
    const result = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.label).toMatch(/^waylode-popout-diff-\d+$/);
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(invokeSpy).toHaveBeenCalledWith("cmd_open_diff_popout", {
      label: result.label,
      repoPath: "/work/app",
      title: "Waylode Diff — app",
      width: 1180,
      height: 820,
    });
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });

    const withoutRepo = await openPopoutWindow("diff", "  ", {
      tauri: true,
      baseHref: "http://localhost:1420/",
    });
    expect(withoutRepo.opened).toBe(true);
    expect(withoutRepo.label).not.toBe(result.label);
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_open_diff_popout", {
      label: withoutRepo.label,
      repoPath: null,
      title: "Waylode Diff",
      width: 1180,
      height: 820,
    });
  });

  it("reports the window as not opened, with Tauri's reason, when creation fails", async () => {
    invokeSpy.mockRejectedValueOnce(new Error("a window with that label already exists"));
    const failed = await openPopoutWindow("diff", "/work/app", {
      tauri: true,
      baseHref: "http://localhost/",
    });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });

    invokeSpy.mockRejectedValueOnce("denied by capability");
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

  it("rejects legacy ?popout=terminal and unknown popout queries cleanly", () => {
    expect(parsePopoutQuery("?popout=terminal")).toBeNull();
    expect(parsePopoutQuery("?popout=terminal&repo=%2Fwork%2Fapp")).toBeNull();
    expect(parsePopoutQuery("?popout=unknown")).toBeNull();
    expect(parsePopoutQuery("")).toBeNull();
  });

  it("names and addresses diff popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(popoutWindowTitle("diff", null)).toBe("Waylode Diff");
    expect(buildPopoutUrl("diff", "  ", "http://localhost/?repo=old")).toBe(
      "http://localhost/?popout=diff",
    );
  });
});
