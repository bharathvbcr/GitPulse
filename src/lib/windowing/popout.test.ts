import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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
  getPopoutDescriptor,
  isPopoutKind,
  openPopoutWindow,
  parsePopoutQuery,
  POPOUT_KINDS,
  POPOUT_REGISTRY,
  popoutWindowTitle,
  type PopoutKind,
} from "./popout";

const HERE = dirname(fileURLToPath(import.meta.url));
const SRC_ROOT = join(HERE, "../..");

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

  it("registers all nine workspace surfaces and round-trips query URLs safely", async () => {
    const expectedKinds: PopoutKind[] = [
      "diff",
      "terminal",
      "files",
      "mavi",
      "agents",
      "html-preview",
      "worktrees",
      "repo-map",
      "tasks",
    ];
    expect(POPOUT_KINDS).toEqual(expectedKinds);

    for (const kind of expectedKinds) {
      expect(isPopoutKind(kind)).toBe(true);
      const descriptor = getPopoutDescriptor(kind);
      expect(descriptor).toBe(POPOUT_REGISTRY[kind]);
      expect(descriptor.queryKey).toBe(kind);
      expect(typeof descriptor.load).toBe("function");
      expect(descriptor.defaultSize.width).toBeGreaterThan(0);
      expect(descriptor.defaultSize.height).toBeGreaterThan(0);

      const url = buildPopoutUrl(kind, "/work/repo", "http://localhost:1420/", {
        filePath: descriptor.supportsFilePath ? "docs/index.html" : undefined,
        threadKey: descriptor.supportsThreadKey ? "claude:thread-42" : undefined,
      });
      const parsed = parsePopoutQuery(new URL(url).search);
      expect(parsed).toEqual({
        kind,
        repoPath: "/work/repo",
        ...(descriptor.supportsFilePath ? { filePath: "docs/index.html" } : {}),
        ...(descriptor.supportsThreadKey ? { threadKey: "claude:thread-42" } : {}),
      });

      const opened = await openPopoutWindow(kind, "/work/repo", {
        tauri: true,
        baseHref: "http://localhost:1420/",
        filePath: descriptor.supportsFilePath ? "docs/index.html" : undefined,
        threadKey: descriptor.supportsThreadKey ? "claude:thread-42" : undefined,
      });
      expect(opened.opened).toBe(true);
      expect(opened.label.startsWith(`waylode-popout-${kind}-`)).toBe(true);
    }
  });

  it("rejects unknown popout kinds and strips stale/unsupported query params", () => {
    expect(isPopoutKind("unknown")).toBe(false);
    expect(isPopoutKind(null)).toBe(false);
    expect(parsePopoutQuery("?popout=unknown&repo=/work/app")).toBeNull();
    expect(parsePopoutQuery("?popout=")).toBeNull();
    expect(parsePopoutQuery("")).toBeNull();

    const cleanedUrl = buildPopoutUrl(
      "diff",
      "/work/app",
      "http://localhost:1420/?file=stale.ts&thread=stale-thread",
      { filePath: "ignored.ts", threadKey: "ignored-thread" },
    );
    expect(cleanedUrl).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(parsePopoutQuery("?popout=diff&repo=/work/app&file=ignored.ts&thread=ignored")).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });

    expect(popoutWindowTitle("html-preview", "/work/app", { filePath: "docs/report.html" })).toBe(
      "Waylode HTML Preview — report.html — app",
    );
    expect(popoutWindowTitle("files", "/work/app", { filePath: "src/main.ts" })).toBe(
      "Waylode Files — main.ts — app",
    );
  });

  it("wires App.svelte, PopoutShell.svelte, standalone HtmlPreviewViewer, and all ten popout triggers", () => {
    const appSource = readFileSync(join(SRC_ROOT, "App.svelte"), "utf8");
    expect(appSource).toContain("parsePopoutQuery(window.location.search) !== null");
    expect(appSource).not.toContain("/[?&]popout=(diff|terminal)\\b/");

    const shellSource = readFileSync(join(SRC_ROOT, "lib/components/PopoutShell.svelte"), "utf8");
    expect(shellSource).toContain("getPopoutDescriptor(target.kind)");
    expect(shellSource).toContain("load={descriptor.load}");

    const htmlPreviewSource = readFileSync(
      join(SRC_ROOT, "lib/components/files/HtmlPreviewViewer.svelte"),
      "utf8",
    );
    expect(htmlPreviewSource).toContain("blob = null");
    expect(htmlPreviewSource).toContain('invoke<FileBlob>("cmd_get_file_blob"');
    expect(htmlPreviewSource).toContain('sandbox="allow-forms"');

    const triggerFiles: Array<{ path: string; testId: string }> = [
      { path: "lib/components/FileViewer.svelte", testId: "files-popout-btn" },
      { path: "lib/components/files/FileTreePanel.svelte", testId: "file-tree-popout-btn" },
      { path: "lib/components/mavi/MaviPane.svelte", testId: "mavi-popout-btn" },
      { path: "lib/components/AgentsView.svelte", testId: "agents-popout-btn" },
      { path: "lib/components/files/MediaViewer.svelte", testId: "media-popout-btn" },
      { path: "lib/components/files/HtmlPreviewViewer.svelte", testId: "html-preview-popout-btn" },
      { path: "lib/components/WorktreesPanel.svelte", testId: "worktrees-popout-btn" },
      { path: "lib/components/RepoMapPanel.svelte", testId: "repo-map-popout-btn" },
      { path: "lib/components/TaskBoard.svelte", testId: "tasks-popout-btn" },
    ];
    for (const { path, testId } of triggerFiles) {
      const content = readFileSync(join(SRC_ROOT, path), "utf8");
      expect(content, `${path} should render PictureInPicture2`).toContain("PictureInPicture2");
      expect(content, `${path} should include data-testid="${testId}"`).toContain(`data-testid="${testId}"`);
    }

    const maviViewSource = readFileSync(join(SRC_ROOT, "lib/components/mavi/MaviView.svelte"), "utf8");
    expect(maviViewSource).toContain('openPopoutWindow("mavi"');
  });
});
