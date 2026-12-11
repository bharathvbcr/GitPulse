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
  POPOUT_SURFACE_KINDS,
  POPOUT_SURFACES,
  buildPopoutUrl,
  isPopoutKind,
  isPopoutSurfaceKind,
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

  it("registers all nine surface kinds and supports saved workspace layout URLs", async () => {
    expect(POPOUT_SURFACE_KINDS).toEqual([
      "diff",
      "terminal",
      "files",
      "mavi",
      "agents",
      "html-preview",
      "worktrees",
      "repo-map",
      "tasks",
    ]);

    for (const kind of POPOUT_SURFACE_KINDS) {
      expect(isPopoutSurfaceKind(kind)).toBe(true);
      expect(isPopoutKind(kind)).toBe(true);
      expect(POPOUT_SURFACES[kind].windowTitle).toContain("Waylode");
      const url = buildPopoutUrl(kind, "/work/repo", "http://localhost:1420/");
      expect(parsePopoutQuery(new URL(url).search)).toEqual({ kind, repoPath: "/work/repo" });
    }

    expect(isPopoutSurfaceKind("workspace")).toBe(false);
    expect(isPopoutKind("workspace")).toBe(true);
    expect(parsePopoutQuery("?popout=unknown&repo=/work/repo")).toBeNull();

    const workspaceRes = await openPopoutWindow("workspace", "/work/repo", {
      tauri: true,
      baseHref: "http://localhost:1420/",
      layoutId: "ws-agent-preview",
      layoutName: "Agent + Preview",
    });
    expect(workspaceRes.opened).toBe(true);
    expect(workspaceRes.label.startsWith("waylode-popout-")).toBe(true);
    expect(parsePopoutQuery(new URL(workspaceRes.url).search)).toEqual({
      kind: "workspace",
      repoPath: "/work/repo",
      layoutId: "ws-agent-preview",
    });
    expect(tauriWindow.created[0].options).toMatchObject({
      title: "Waylode Workspace: Agent + Preview — repo",
    });

    const htmlUrl = buildPopoutUrl("html-preview", "/work/repo", "http://localhost:1420/", {
      filePath: "docs/index.html",
    });
    expect(parsePopoutQuery(new URL(htmlUrl).search)).toEqual({
      kind: "html-preview",
      repoPath: "/work/repo",
      filePath: "docs/index.html",
    });
  });
});
