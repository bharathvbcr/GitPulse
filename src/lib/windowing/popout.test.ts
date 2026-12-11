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

  it("round-trips all diff context fields through buildPopoutUrl and parsePopoutQuery", () => {
    const fileUrl = buildPopoutUrl("diff", "/work/app", "http://localhost:1420/", {
      selectionKind: "file",
      file: "src/lib/windowing/popout.ts",
      staged: true,
      viewMode: "split",
    });
    expect(parsePopoutQuery(new URL(fileUrl).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
      selectionKind: "file",
      file: "src/lib/windowing/popout.ts",
      staged: true,
      viewMode: "split",
    });

    const unstagedUrl = buildPopoutUrl("diff", "/work/app", "http://localhost:1420/", {
      selectionKind: "file",
      file: "README.md",
      staged: false,
      viewMode: "unified",
    });
    expect(parsePopoutQuery(new URL(unstagedUrl).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
      selectionKind: "file",
      file: "README.md",
      staged: false,
      viewMode: "unified",
    });

    const compareUrl = buildPopoutUrl("diff", "/work/app", "http://localhost:1420/", {
      selectionKind: "compare",
      compareBase: "main",
      commit: "feature/popout",
      file: "src/App.svelte",
      viewMode: "split",
    });
    expect(parsePopoutQuery(new URL(compareUrl).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
      selectionKind: "compare",
      compareBase: "main",
      commit: "feature/popout",
      file: "src/App.svelte",
      viewMode: "split",
    });

    const rangeUrl = buildPopoutUrl("diff", "/work/app", "http://localhost:1420/", {
      selectionKind: "range",
      file: "abc123...def456",
      viewMode: "unified",
    });
    expect(parsePopoutQuery(new URL(rangeUrl).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
      selectionKind: "range",
      file: "abc123...def456",
      viewMode: "unified",
    });

    const commitUrl = buildPopoutUrl("diff", "/work/app", "http://localhost:1420/", {
      selectionKind: "commit",
      commit: "0123456789abcdef",
      file: "src/main.ts",
    });
    expect(parsePopoutQuery(new URL(commitUrl).search)).toEqual({
      kind: "diff",
      repoPath: "/work/app",
      selectionKind: "commit",
      commit: "0123456789abcdef",
      file: "src/main.ts",
    });
  });

  it("round-trips all terminal context fields through buildPopoutUrl, parsePopoutQuery, and openPopoutWindow", async () => {
    const url = buildPopoutUrl("terminal", "/work/app", "http://localhost:1420/", {
      sessionId: "pty-session-42",
      launcher: "claude",
      title: "Fix popout handoff",
    });
    expect(parsePopoutQuery(new URL(url).search)).toEqual({
      kind: "terminal",
      repoPath: "/work/app",
      sessionId: "pty-session-42",
      launcher: "claude",
      title: "Fix popout handoff",
    });

    const result = await openPopoutWindow(
      "terminal",
      "/work/app",
      { sessionId: "pty-session-99", launcher: "codex", title: "Review PR" },
      { tauri: true, baseHref: "http://localhost:1420/" },
    );
    expect(result.opened).toBe(true);
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({
      kind: "terminal",
      repoPath: "/work/app",
      sessionId: "pty-session-99",
      launcher: "codex",
      title: "Review PR",
    });
  });

  it("trims valid query parameters and ignores unknown, malformed, or cross-kind values", () => {
    expect(
      parsePopoutQuery(
        "?popout=%20diff%20&repo=%20%2Fwork%2Fapp%20&selectionKind=%20compare%20&file=%20src%2Fa.ts%20&staged=%20true%20&commit=%20abc%20&compareBase=%20main%20&viewMode=%20split%20&sessionId=ignored&unknown=1",
      ),
    ).toEqual({
      kind: "diff",
      repoPath: "/work/app",
      selectionKind: "compare",
      file: "src/a.ts",
      staged: true,
      commit: "abc",
      compareBase: "main",
      viewMode: "split",
    });

    expect(
      parsePopoutQuery(
        "?popout=diff&repo=/work/app&selectionKind=bogus&staged=maybe&viewMode=sideways&file=%20%20&commit=bad%00id",
      ),
    ).toEqual({
      kind: "diff",
      repoPath: "/work/app",
    });

    expect(
      parsePopoutQuery(
        "?popout=terminal&repo=/work/app&sessionId=%20sess-1%20&launcher=invalid&title=%20%20&file=ignored.ts&viewMode=split",
      ),
    ).toEqual({
      kind: "terminal",
      repoPath: "/work/app",
      sessionId: "sess-1",
    });

    // Stale context parameters in baseHref are cleared when building a new popout URL.
    const cleaned = buildPopoutUrl(
      "terminal",
      "/work/app",
      "http://localhost:1420/?popout=diff&file=old.ts&staged=1&sessionId=old",
      { sessionId: "new-session", launcher: "shell" },
    );
    expect(parsePopoutQuery(new URL(cleaned).search)).toEqual({
      kind: "terminal",
      repoPath: "/work/app",
      sessionId: "new-session",
      launcher: "shell",
    });
  });
});
