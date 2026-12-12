import { beforeEach, describe, expect, it, vi } from "vitest";

const tauriWindow = vi.hoisted(() => ({
  created: [] as Array<{ label: string; options: Record<string, unknown> }>,
  outcome: { kind: "created" } as { kind: "created" } | { kind: "error"; error: unknown },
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

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through Tauri's own WebviewWindow", () => {
  beforeEach(() => {
    tauriWindow.created.length = 0;
    tauriWindow.outcome = { kind: "created" };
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

  it("parses valid, trimmed, bare, and invalid popout queries deterministically", () => {
    expect(parsePopoutQuery("")).toBeNull();
    expect(parsePopoutQuery("?foo=bar")).toBeNull();
    expect(parsePopoutQuery("?popout=unknown&repo=/work/app")).toBeNull();
    expect(parsePopoutQuery("popout=diff&repo=%20%2Fwork%2Fapp%20")).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });
    expect(parsePopoutQuery("?popout=terminal&repo=   ")).toEqual({
      kind: "terminal",
      repoPath: null,
    });
    expect(parsePopoutQuery("?popout=terminal")).toEqual({
      kind: "terminal",
      repoPath: null,
    });
  });

  it("handles non-Tauri opener injection and unavailable environments", async () => {
    const openedCalls: Array<{ url: string; label: string }> = [];
    const ok = await openPopoutWindow("diff", "/work/app", {
      tauri: false,
      baseHref: "http://localhost:1420/",
      openBrowserWindow: (url, label) => {
        openedCalls.push({ url, label });
        return {};
      },
    });
    expect(ok.opened).toBe(true);
    expect(ok.mode).toBe("browser");
    expect(ok.label).toMatch(/^waylode-popout-diff-\d+$/);
    expect(openedCalls).toEqual([{ url: ok.url, label: ok.label }]);

    const blocked = await openPopoutWindow("terminal", null, {
      tauri: false,
      baseHref: "http://localhost:1420/",
      openBrowserWindow: () => null,
    });
    expect(blocked).toMatchObject({
      opened: false,
      mode: "browser",
      reason: "Browser blocked the popout window.",
    });

    const unavailable = await openPopoutWindow("diff", null, {
      tauri: false,
      baseHref: "http://localhost:1420/",
    });
    expect(unavailable).toMatchObject({
      opened: false,
      mode: "unavailable",
      reason: "Windowing is unavailable in this environment.",
    });
  });
});
