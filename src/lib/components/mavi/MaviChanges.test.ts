import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviChanges from "./MaviChanges.svelte";
import MaviHunks from "./MaviHunks.svelte";
import { reviewCommentsStore } from "../../diff/reviewComments";
import type { ThreadState } from "../../mavi/types";

function makeThread(overrides: Partial<ThreadState> = {}): ThreadState {
  return {
    items: [],
    turn: 1,
    conversationId: null,
    model: null,
    permissionMode: null,
    cwd: "/work/repo",
    agentVersion: null,
    activity: null,
    costUsd: 0,
    backgroundTasks: [],
    lineAt: null,
    turnFiles: {},
    stderr: [],
    ended: null,
    lastSeq: 1,
    ...overrides,
  };
}

function appliedEditThread(): ThreadState {
  return makeThread({
    items: [
      {
        kind: "tool",
        id: "t-applied",
        turn: 1,
        name: "Edit",
        input: {
          file_path: "/work/repo/src/store.ts",
          old_string: "if (!entry) return;",
          new_string: "if (!entry || pending.has(id)) return;\npending.add(id);",
        },
        partialInput: "",
        status: "ok",
        result: "",
        patch: [
          {
            oldStart: 741,
            oldLines: 4,
            newStart: 741,
            newLines: 5,
            lines: [
              " async function retry(id: string) {",
              "-  if (!entry) return;",
              "+  if (!entry || pending.has(id)) return;",
              "+  pending.add(id);",
              "   await dispatch(entry);",
            ],
          },
        ],
        parentId: null,
        approval: null,
        background: false,
        startedAt: null,
      },
    ],
  });
}

function proposedEditThread(): ThreadState {
  return makeThread({
    items: [
      {
        kind: "tool",
        id: "t-proposed",
        turn: 1,
        name: "Edit",
        input: {
          file_path: "/work/repo/src/proposed.ts",
          old_string: "const a = 1;",
          new_string: "const a = 2;",
        },
        partialInput: "",
        status: "running",
        result: "",
        patch: null,
        parentId: null,
        approval: {
          requestId: "req-1",
          state: "open",
          reason: null,
        },
        background: false,
        startedAt: null,
      },
    ],
  });
}

describe("MaviChanges inline comments and hunk revert", () => {
  afterEach(() => {
    reviewCommentsStore.clearScope("mavi:thread-1");
    reviewCommentsStore.clearScope("mavi:thread-2");
  });

  it("renders Revert hunk, Discard file, gutter add-comment triggers, inline comments, and Send comments button for applied edits", () => {
    reviewCommentsStore.add({
      scopeKey: "mavi:thread-1",
      filePath: "src/store.ts",
      startLine: 743,
      endLine: 743,
      side: "new",
      snippet: "+  pending.add(id);",
      note: "Preserve attachments when retrying",
    });

    const { body } = render(MaviChanges, {
      props: {
        thread: appliedEditThread(),
        root: "/work/repo",
        sessionId: "sess-1",
        threadKey: "thread-1",
        focus: "src/store.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-send-comments"');
    expect(body).toContain("Send 1 comment");
    expect(body).toContain('data-testid="mavi-revert-hunk"');
    expect(body).toContain("Revert hunk");
    expect(body).toContain('data-testid="mavi-add-line-comment"');
    expect(body).toContain('data-testid="mavi-inline-comment"');
    expect(body).toContain("Preserve attachments when retrying");
    expect(body).toContain("L743");
    expect(body).toContain('data-testid="mavi-change-discard-file"');
    expect(body).toContain("Discard file");
  });

  it("scopes pending comments per threadKey so another thread does not see them", () => {
    reviewCommentsStore.add({
      scopeKey: "mavi:thread-1",
      filePath: "src/store.ts",
      startLine: 743,
      endLine: 743,
      side: "new",
      note: "Thread 1 note",
    });

    const { body } = render(MaviChanges, {
      props: {
        thread: appliedEditThread(),
        root: "/work/repo",
        sessionId: "sess-2",
        threadKey: "thread-2",
        focus: "src/store.ts",
        onHide: () => {},
      },
    });

    expect(body).not.toContain('data-testid="mavi-send-comments"');
    expect(body).not.toContain("Thread 1 note");
  });

  it("disables line comments, hunk revert, and Discard file on proposed edits with a clear tooltip", () => {
    const { body } = render(MaviChanges, {
      props: {
        thread: proposedEditThread(),
        root: "/work/repo",
        sessionId: "sess-1",
        threadKey: "thread-1",
        focus: "src/proposed.ts",
        onHide: () => {},
      },
    });

    expect(body).not.toContain('data-testid="mavi-add-line-comment"');
    expect(body).not.toContain('data-testid="mavi-revert-hunk"');
    expect(body).not.toContain('data-testid="mavi-change-discard-file"');
    expect(body).toContain("Proposed: line numbers are known once it is applied");
    expect(body).toContain("This edit is not applied yet. Line comments and hunk revert are available once applied.");
  });

  it("renders multi-line comment ranges with start-end badges in MaviHunks", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: [
          {
            oldStart: 10,
            oldLines: 2,
            newStart: 10,
            newLines: 3,
            lines: [" const x = 1;", "+const y = 2;", "+const z = 3;"],
          },
        ],
        interactive: true,
        canRevert: true,
        comments: [
          {
            id: "c-range",
            scopeKey: "mavi:thread-1",
            filePath: "src/store.ts",
            startLine: 11,
            endLine: 12,
            side: "new",
            snippet: "+const y = 2;\n+const z = 3;",
            note: "Extract into helper",
            createdAt: 1,
          },
        ],
        onSaveComment: () => {},
        onRevertHunk: () => {},
      },
    });

    expect(body).toContain("L11–12");
    expect(body).toContain("Extract into helper");
    expect(body).toContain("Revert hunk");
  });

  it("preserves native text copy selection via gutter-vs-text split and wires MaviView threadKey + guarded mutations", () => {
    const hunksSrc = readFileSync(new URL("./MaviHunks.svelte", import.meta.url), "utf8");
    expect(hunksSrc).toContain('closest?.(".mavi-line-text")');
    expect(hunksSrc).toContain("select-text");

    const viewSrc = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
    expect(viewSrc).toContain("threadKey={record.key}");

    const changesSrc = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(changesSrc).toContain("formatReviewCommentsForAgent(threadComments)");
    expect(changesSrc).toContain("await maviStore.send(threadKey, formatted)");
    expect(changesSrc).toContain("reviewCommentsStore.clearScope(reviewScopeKey)");
    expect(changesSrc).toContain("await repoStore.targetForPath(root)");
    expect(changesSrc).toContain("await repoStore.discardSelectivePatch(filePatch, target)");
    expect(changesSrc).toContain("await repoStore.discardChanges(change.path, target)");
  });
});
