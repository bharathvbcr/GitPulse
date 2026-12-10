import { beforeEach, describe, expect, it } from "vitest";
import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { render } from "svelte/server";
import MaviHunks from "./MaviHunks.svelte";
import MaviChanges from "./MaviChanges.svelte";
import { maviHunkToFilePatch } from "../../mavi/changes";
import { serializeSelectivePatch } from "../../diff/patchBuilder";
import { reviewCommentsStore } from "../../diff/reviewComments";
import type { MaviHunk, ThreadState } from "../../mavi/types";

function makeAppliedThread(opts: { fromInput?: boolean; state?: "applied" | "proposed" } = {}): ThreadState {
  const isProposed = opts.state === "proposed" || opts.fromInput;
  return {
    items: [
      {
        kind: "tool",
        id: "t-edit-1",
        turn: 1,
        name: "Edit",
        input: {
          file_path: "/repo/src/app.ts",
          old_string: "const a = 1;\nconst b = 2;",
          new_string: "const a = 10;\nconst b = 2;",
        },
        partialInput: "",
        status: isProposed ? "running" : "ok",
        result: "",
        patch: isProposed
          ? null
          : [
              {
                oldStart: 41,
                oldLines: 3,
                newStart: 41,
                newLines: 3,
                lines: [" const zero = 0;", "-const a = 1;", "+const a = 10;", " const b = 2;"],
              },
            ],
        parentId: null,
        approval: isProposed ? { requestId: "req-1", state: "open", reason: null } : null,
        background: false,
        startedAt: null,
      },
    ],
    turn: 1,
    conversationId: null,
    model: null,
    permissionMode: null,
    cwd: "/repo",
    agentVersion: null,
    activity: null,
    costUsd: 0,
    backgroundTasks: [],
    lineAt: null,
    turnFiles: {},
    stderr: [],
    ended: null,
    lastSeq: 1,
  };
}

beforeEach(() => {
  reviewCommentsStore.clearScope("mavi:thread-1");
  reviewCommentsStore.clearScope("mavi:thread-2");
});

describe("maviHunkToFilePatch", () => {
  it("converts a MaviHunk into a FilePatch with additions and deletions selected", () => {
    const hunk: MaviHunk = {
      oldStart: 10,
      oldLines: 3,
      newStart: 10,
      newLines: 3,
      lines: [" ctx", "-old", "+new", " after"],
    };
    const fp = maviHunkToFilePatch("src/app.ts", hunk);
    expect(fp.old_path).toBe("src/app.ts");
    expect(fp.new_path).toBe("src/app.ts");
    expect(fp.hunks).toHaveLength(1);
    expect(fp.hunks[0]!.old_start).toBe(10);
    expect(fp.hunks[0]!.new_start).toBe(10);
    expect(fp.hunks[0]!.lines).toEqual([
      { line_type: "Context", old_line_no: 10, new_line_no: 10, content: "ctx", is_selected: false },
      { line_type: "Deletion", old_line_no: 11, content: "old", is_selected: true },
      { line_type: "Addition", new_line_no: 11, content: "new", is_selected: true },
      { line_type: "Context", old_line_no: 12, new_line_no: 12, content: "after", is_selected: false },
    ]);
  });

  it("normalizes old_start from 0 to newStart for pure additions", () => {
    const hunk: MaviHunk = {
      oldStart: 0,
      oldLines: 0,
      newStart: 1,
      newLines: 2,
      lines: ["+first", "+second"],
    };
    const fp = maviHunkToFilePatch("src/new.ts", hunk);
    expect(fp.hunks[0]!.old_start).toBe(1);
    expect(fp.hunks[0]!.lines.every((l) => l.is_selected)).toBe(true);
  });

  it("produces a reverse patch that reverts only the targeted hunk in a real git worktree", () => {
    const dir = mkdtempSync(join(tmpdir(), "mavi-revert-hunk-"));
    try {
      execFileSync("git", ["init", "-q", "-b", "main"], { cwd: dir });
      execFileSync("git", ["config", "core.autocrlf", "false"], { cwd: dir });
      writeFileSync(join(dir, "app.txt"), "ONE\ntwo\nthree\nfour\nfive\nsix\nSEVEN\neight\n");

      const secondHunk: MaviHunk = {
        oldStart: 6,
        oldLines: 3,
        newStart: 6,
        newLines: 3,
        lines: [" six", "-seven", "+SEVEN", " eight"],
      };
      const fp = maviHunkToFilePatch("app.txt", secondHunk);
      const reversePatch = serializeSelectivePatch(fp, false);

      execFileSync("git", ["apply", "--unidiff-zero", "--recount", "-"], {
        cwd: dir,
        input: reversePatch,
      });

      const after = readFileSync(join(dir, "app.txt"), "utf8");
      expect(after).toBe("ONE\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});

describe("MaviHunks inline comments and hunk controls", () => {
  const sampleHunks: MaviHunk[] = [
    {
      oldStart: 41,
      oldLines: 3,
      newStart: 41,
      newLines: 3,
      lines: [" const zero = 0;", "-const a = 1;", "+const a = 10;", " const b = 2;"],
    },
  ];

  it("renders keyboard-accessible line gutters, saved comment cards, and Keep/Revert buttons", () => {
    const comment = reviewCommentsStore.add({
      scopeKey: "mavi:thread-1",
      filePath: "src/app.ts",
      startLine: 42,
      endLine: 42,
      side: "new",
      snippet: "+const a = 10;",
      note: "Keep this constant at 1 for backwards compatibility.",
    })!;

    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        numbered: true,
        filePath: "src/app.ts",
        comments: [comment],
        onAddComment: () => {},
        onRemoveComment: () => {},
        hunkActions: true,
        onToggleKeep: () => {},
        onRevertHunk: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-line-gutter"');
    expect(body).toContain('aria-label="Comment on line 42 in src/app.ts (Shift-click for range)"');
    expect(body).toContain('data-testid="mavi-inline-comment-card"');
    expect(body).toContain("Keep this constant at 1 for backwards compatibility.");
    expect(body).toContain('data-testid="mavi-hunk-keep-btn"');
    expect(body).toContain('data-testid="mavi-hunk-revert-btn"');
  });

  it("hides line commenting and hunk actions for proposed edits (numbered=false)", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        numbered: false,
        filePath: "src/app.ts",
        onAddComment: () => {},
        hunkActions: true,
        onToggleKeep: () => {},
        onRevertHunk: () => {},
      },
    });

    expect(body).not.toContain('data-testid="mavi-line-gutter"');
    expect(body).not.toContain('data-testid="mavi-hunk-keep-btn"');
    expect(body).not.toContain('data-testid="mavi-hunk-revert-btn"');
  });

  it("shows Reverted chip once a hunk has been reverted", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        numbered: true,
        hunkActions: true,
        revertedHunks: new Set([0]),
        onToggleKeep: () => {},
        onRevertHunk: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-hunk-reverted-chip"');
    expect(body).toContain("Reverted");
    expect(body).not.toContain('data-testid="mavi-hunk-revert-btn"');
  });
});

describe("MaviChanges review bar and remote/proposed guards", () => {
  it("renders sticky review bar isolated to the active threadKey", () => {
    reviewCommentsStore.add({
      scopeKey: "mavi:thread-1",
      filePath: "src/app.ts",
      startLine: 42,
      endLine: 43,
      side: "new",
      snippet: "+const a = 10;",
      note: "Fix line 42",
    });
    reviewCommentsStore.add({
      scopeKey: "mavi:thread-2",
      filePath: "src/other.ts",
      startLine: 5,
      endLine: 5,
      side: "new",
      note: "Other thread comment",
    });

    const thread = makeAppliedThread();
    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: "/repo",
        sessionId: "sess-1",
        threadKey: "thread-1",
        isRemote: false,
        focus: "src/app.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-review-bar"');
    expect(body).toContain("1 comment");
    expect(body).toContain("Send to thread");
    expect(body).toContain("Insert into draft");
    expect(body).toContain("Clear");
    expect(body).not.toContain("Other thread comment");
  });

  it("disables Revert hunk with an explanatory tooltip on SSH sessions", () => {
    const thread = makeAppliedThread();
    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: null,
        sessionId: "sess-ssh",
        threadKey: "thread-1",
        isRemote: true,
        focus: "/repo/src/app.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-hunk-revert-btn"');
    expect(body).toContain("Reverting hunks in a remote SSH session is not supported.");
    expect(body).toMatch(/disabled[^>]*data-testid="mavi-hunk-revert-btn"|data-testid="mavi-hunk-revert-btn"[^>]*disabled/);
  });

  it("disables line commenting and hunk actions on proposed edits (fromInput=true)", () => {
    const thread = makeAppliedThread({ fromInput: true, state: "proposed" });
    const { body } = render(MaviChanges, {
      props: {
        thread,
        root: "/repo",
        sessionId: "sess-1",
        threadKey: "thread-1",
        isRemote: false,
        focus: "src/app.ts",
        onHide: () => {},
      },
    });

    expect(body).not.toContain('data-testid="mavi-line-gutter"');
    expect(body).not.toContain('data-testid="mavi-hunk-revert-btn"');
  });

  it("wires dispatchReviewCommentsToAgent, maviStore.send, maviStore.setDraft, and maviClient.revertHunk without importing DiffViewer", () => {
    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("dispatchReviewCommentsToAgent");
    expect(source).toContain("maviStore.send");
    expect(source).toContain("maviStore.setDraft");
    expect(source).toContain("maviClient.revertHunk");
    expect(source).not.toContain("DiffViewer.svelte");
  });
});
