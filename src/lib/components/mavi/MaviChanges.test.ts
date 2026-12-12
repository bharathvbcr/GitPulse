import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviChanges from "./MaviChanges.svelte";
import MaviHunks from "./MaviHunks.svelte";
import { reviewCommentsStore } from "../../diff/reviewComments";
import type { MaviHunk, ThreadState } from "../../mavi/types";

function makeThread(overrides: Partial<ThreadState> = {}): ThreadState {
  return {
    items: [
      {
        kind: "tool",
        id: "t-edit-1",
        turn: 1,
        name: "Edit",
        input: {
          file_path: "/repo/src/lib/auth/session.ts",
          old_string: "const res = await fetch('/api/auth/refresh');",
          new_string: "if (activeRefreshPromise) return activeRefreshPromise;",
        },
        partialInput: "",
        status: "ok",
        result: "",
        patch: [
          {
            oldStart: 18,
            oldLines: 3,
            newStart: 18,
            newLines: 4,
            lines: [
              " export async function refreshSessionToken() {",
              "-  const res = await fetch('/api/auth/refresh');",
              "+  if (activeRefreshPromise) return activeRefreshPromise;",
              "+  return await executeTokenRefresh();",
              " }",
            ],
          },
        ],
        parentId: null,
        approval: null,
        background: false,
        startedAt: null,
      },
    ],
    turn: 1,
    conversationId: "conv-1",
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
    ...overrides,
  };
}

describe("MaviHunks rendering", () => {
  afterEach(() => {
    reviewCommentsStore.clearScope("mavi:thread-a");
    reviewCommentsStore.clearScope("mavi:thread-b");
  });

  const sampleHunks: MaviHunk[] = [
    {
      oldStart: 18,
      oldLines: 3,
      newStart: 18,
      newLines: 4,
      lines: [
        " export async function refreshSessionToken() {",
        "-  const res = await fetch('/api/v1/auth/refresh');",
        "+  const res = await fetch('/api/v2/auth/refresh');",
        "+  return res;",
        " }",
      ],
    },
  ];

  it("renders syntax tokens, word-diff highlights, hunk Stage/Copy buttons, and line copy buttons", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        filePath: "src/lib/auth/session.ts",
        numbered: true,
        canStageHunk: true,
        onStageHunk: () => {},
        reviewScopeKey: "mavi:thread-a",
      },
    });

    expect(body).toContain('data-testid="mavi-hunk-stage"');
    expect(body).toContain("Stage hunk");
    expect(body).toContain('data-testid="mavi-hunk-copy"');
    expect(body).toContain('data-testid="mavi-line-copy"');
    // Word diff highlight classes for paired del/add lines
    expect(body).toContain("bg-danger/35");
    expect(body).toContain("bg-ok/35");
    // Clickable comment gutters
    expect(body).toContain('data-testid="mavi-gutter-line-19"');
  });

  it("renders split side-by-side layout when layout='split'", () => {
    const { body } = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        filePath: "src/lib/auth/session.ts",
        layout: "split",
        reviewScopeKey: "mavi:thread-a",
      },
    });

    expect(body).toContain("mavi-hunks-split");
    expect(body).toContain("mavi-split-row");
    expect(body).toContain('data-testid="mavi-gutter-old-19"');
    expect(body).toContain('data-testid="mavi-gutter-new-19"');
  });

  it("renders a Show more lines button when lines exceed maxLines", () => {
    const longHunk: MaviHunk = {
      oldStart: 1,
      oldLines: 1,
      newStart: 1,
      newLines: 12,
      lines: Array.from({ length: 12 }, (_, idx) => `+const line${idx} = ${idx};`),
    };
    const { body } = render(MaviHunks, {
      props: {
        hunks: [longHunk],
        filePath: "src/long.ts",
        maxLines: 5,
        pageSize: 400,
      },
    });

    expect(body).toContain('data-testid="mavi-hunks-show-more"');
    expect(body).toContain("Show 7 more lines");
  });

  it("renders saved inline comments only for the matching thread scope", () => {
    reviewCommentsStore.add({
      scopeKey: "mavi:thread-a",
      filePath: "src/lib/auth/session.ts",
      startLine: 19,
      endLine: 19,
      side: "new",
      snippet: "+  const res = await fetch('/api/v2/auth/refresh');",
      note: "Handle expired refresh tokens before retrying",
    });

    const renderedA = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        filePath: "src/lib/auth/session.ts",
        reviewScopeKey: "mavi:thread-a",
      },
    });
    expect(renderedA.body).toContain("Handle expired refresh tokens before retrying");
    expect(renderedA.body).toContain('data-testid="mavi-inline-comment"');

    const renderedB = render(MaviHunks, {
      props: {
        hunks: sampleHunks,
        filePath: "src/lib/auth/session.ts",
        reviewScopeKey: "mavi:thread-b",
      },
    });
    expect(renderedB.body).not.toContain("Handle expired refresh tokens before retrying");
  });
});

describe("MaviChanges inline review and mutation controls", () => {
  afterEach(() => {
    reviewCommentsStore.clearScope("mavi:thread-1");
  });

  it("renders Unified/Split toggle, Stage file, Discard, and review bar for queued comments", () => {
    reviewCommentsStore.add({
      scopeKey: "mavi:thread-1",
      filePath: "src/lib/auth/session.ts",
      startLine: 19,
      endLine: 20,
      side: "new",
      snippet: "+  if (activeRefreshPromise) return activeRefreshPromise;",
      note: "Guard against rejected cached promise",
    });

    const { body } = render(MaviChanges, {
      props: {
        thread: makeThread(),
        root: "/repo",
        sessionId: "sess-1",
        threadKey: "thread-1",
        focus: "src/lib/auth/session.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-layout-unified"');
    expect(body).toContain('data-testid="mavi-layout-split"');
    expect(body).toContain('data-testid="mavi-change-stage"');
    expect(body).toContain('data-testid="mavi-change-discard"');
    expect(body).toContain('data-testid="mavi-review-bar"');
    expect(body).toContain("1 review comment");
    expect(body).toContain('data-testid="mavi-review-send"');
    expect(body).toContain("Send to thread");
  });

  it("disables local Git mutation buttons with explanatory tooltips on SSH threads", () => {
    const { body } = render(MaviChanges, {
      props: {
        thread: makeThread(),
        root: null,
        sessionId: "sess-ssh",
        threadKey: "thread-ssh",
        focus: "/repo/src/lib/auth/session.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-change-stage"');
    expect(body).toContain("Git actions are unavailable for remote SSH threads.");
    expect(body).toContain("disabled");
  });

  it("disables local Git mutation buttons for proposed edits with explanatory tooltips", () => {
    const proposedThread = makeThread({
      items: [
        {
          kind: "tool",
          id: "t-prop",
          turn: 1,
          name: "Edit",
          input: {
            file_path: "/repo/src/lib/auth/session.ts",
            old_string: "a",
            new_string: "b",
          },
          partialInput: "",
          status: "running",
          result: "",
          patch: null,
          parentId: null,
          approval: { requestId: "req-1", state: "open", reason: null },
          background: false,
          startedAt: null,
        },
      ],
    });

    const { body } = render(MaviChanges, {
      props: {
        thread: proposedThread,
        root: "/repo",
        sessionId: "sess-1",
        threadKey: "thread-1",
        focus: "src/lib/auth/session.ts",
        onHide: () => {},
      },
    });

    expect(body).toContain("Cannot stage or discard a proposed edit before it is applied.");
  });

  it("wires askConfirm before discardChanges and dispatches comments to active Mavi thread", () => {
    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain("askConfirm({");
    expect(source).toContain("repoStore.discardChanges(change.path)");
    expect(source).toContain("repoStore.stageFile(change.path)");
    expect(source).toContain("repoStore.unstageFile(change.path)");
    expect(source).toContain("repoStore.stageSelectivePatch(patch, true)");
    expect(source).toContain("dispatchReviewCommentsToAgent(");
    expect(source).toContain('target: "mavi"');
    expect(source).toContain("maviStore.send(threadKey, text)");
    expect(source).toContain("maviStore.setDraft(threadKey, text)");
  });
});
