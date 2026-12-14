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

import {
  buildPopoutUrl,
  isPopoutQueryPresent,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowTitle,
} from "./popout";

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

  it("registers a coordinator handoff token and opens with ?popout=<kind>&token=<id>", async () => {
    const createHandoff = vi.fn(async () => ({
      token: "po-1-abc",
      label: "waylode-popout-diff-99",
      title: "Waylode Diff — nested",
    }));

    const result = await openPopoutWindow("diff", "/work/deeply/nested", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      handoff: {
        diff: {
          filePath: "src/lib/components/PopoutShell.svelte",
          isStaged: false,
          selectionKind: "file",
          viewMode: "split",
          followMain: true,
        },
      },
      createHandoff,
    });

    expect(createHandoff).toHaveBeenCalledWith({
      kind: "diff",
      repoPath: "/work/deeply/nested",
      diff: {
        filePath: "src/lib/components/PopoutShell.svelte",
        isStaged: false,
        selectionKind: "file",
        viewMode: "split",
        followMain: true,
      },
      terminal: null,
    });
    expect(result).toMatchObject({
      opened: true,
      mode: "tauri",
      label: "waylode-popout-diff-99",
      token: "po-1-abc",
      url: "http://localhost:1420/?popout=diff&token=po-1-abc",
    });
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({
      kind: "diff",
      repoPath: null,
      token: "po-1-abc",
    });
  });

  it("reports handoff registration failure without opening a window", async () => {
    const result = await openPopoutWindow("terminal", "/work/app", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      handoff: { terminal: { sessionId: "term-7", launcher: "shell" } },
      createHandoff: async () => {
        throw new Error("coordinator unavailable");
      },
    });
    expect(result).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "coordinator unavailable",
    });
    expect(tauriWindow.created).toHaveLength(0);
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

  it("names and addresses popouts consistently and detects malformed queries", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
    expect(buildPopoutUrl("diff", "/very/long/path", "http://localhost/", "po-42")).toBe(
      "http://localhost/?popout=diff&token=po-42",
    );
    expect(isPopoutQueryPresent("?popout=invalid")).toBe(true);
    expect(parsePopoutQuery("?popout=invalid")).toBeNull();
    expect(isPopoutQueryPresent("?repo=/work/app")).toBe(false);
  });
});
