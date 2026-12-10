import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { afterEach, describe, expect, it } from "vitest";
import { reviewCommentsStore } from "../../diff/reviewComments";
import { maviReviewScopeKey } from "../../diff/reviewCommentAnchor";
import type { ThreadState } from "../../mavi/types";
import MaviChanges from "./MaviChanges.svelte";
import MaviReviewWorkspace from "./MaviReviewWorkspace.svelte";

function makeThread(options: { proposed?: boolean } = {}): ThreadState {
  return {
    items: [
      {
        kind: "tool",
        id: "tool-1",
        turn: 1,
        name: "Edit",
        input: {
          file_path: "/repo/src/alpha.ts",
          old_string: "const a = 1;",
          new_string: "const a = 2;",
        },
        partialInput: "",
        status: options.proposed ? "running" : "ok",
        result: "",
        patch: options.proposed
          ? null
          : [
              {
                oldStart: 1,
                oldLines: 2,
                newStart: 1,
                newLines: 2,
                lines: [" export const x = 0;", "-const a = 1;", "+const a = 2;"],
              },
            ],
        parentId: null,
        approval: options.proposed ? { requestId: "req-1", state: "open", reason: null } : null,
        background: false,
        startedAt: 1,
      },
      {
        kind: "tool",
        id: "tool-2",
        turn: 1,
        name: "Edit",
        input: {
          file_path: "/repo/src/beta.ts",
          old_string: "foo()",
          new_string: "bar()",
        },
        partialInput: "",
        status: "ok",
        result: "",
        patch: [
          {
            oldStart: 4,
            oldLines: 1,
            newStart: 4,
            newLines: 1,
            lines: ["-foo()", "+bar()"],
          },
        ],
        parentId: null,
        approval: null,
        background: false,
        startedAt: 2,
      },
    ],
    turn: 1,
    conversationId: "conv-1",
    model: null,
    permissionMode: null,
    cwd: "/repo",
    agentVersion: null,
    activity: null,
    rateLimit: null,
    wait: null,
    turnStartedAt: null,
    lastEventAt: null,
    costUsd: 0,
    backgroundTasks: [],
    lineAt: null,
    turnFiles: {},
    stderr: [],
    ended: null,
    lastSeq: 1,
  };
}

describe("MaviReviewWorkspace & MaviChanges integration", () => {
  const scopeKey = maviReviewScopeKey("thread-review-test");

  afterEach(() => {
    reviewCommentsStore.clearScope(scopeKey);
  });

  it("mounts MaviReviewWorkspace lazily through a module-scope LazyView loader in MaviView", () => {
    const source = readFileSync(new URL("./MaviView.svelte", import.meta.url), "utf8");
    expect(source).toContain('const loadMaviReviewWorkspace: ViewLoader = () => import("./MaviReviewWorkspace.svelte")');
    expect(source).not.toMatch(/import\s+[^;]*from\s+["']\.\/MaviReviewWorkspace\.svelte["']/);
    expect(source).toContain("<LazyView");
    expect(source).toContain("load={loadMaviReviewWorkspace}");
    expect(source).toContain("style:z-index={LAYERS.MODAL}");
  });

  it("renders Review all button and synced per-file comment count badges in MaviChanges", () => {
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/alpha.ts",
      startLine: 2,
      endLine: 2,
      side: "new",
      snippet: "+const a = 2;",
      note: "Check constant value",
    });

    const { body } = render(MaviChanges, {
      props: {
        thread: makeThread(),
        root: "/repo",
        sessionId: "sess-1",
        threadKey: "thread-review-test",
        onHide: () => {},
        onReviewAll: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-changes-review-all"');
    expect(body).toContain("Review all");
    expect(body).toContain('data-testid="mavi-change-comment-count"');
    expect(body).toMatch(/data-testid="mavi-change-comment-count"[^>]*>[\s\S]*?\b1\b[\s\S]*?<\/span>/);
  });

  it("renders multi-file review workspace with file rail, unified/split toggle, and send comments action", () => {
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/alpha.ts",
      startLine: 2,
      endLine: 2,
      side: "new",
      snippet: "+const a = 2;",
      note: "Use named constant",
    });

    const { body } = render(MaviReviewWorkspace, {
      props: {
        threadKey: "thread-review-test",
        thread: makeThread(),
        target: { kind: "local", root: "/repo" },
        sessionId: "sess-1",
        onClose: () => {},
      },
    });

    expect(body).toContain('data-testid="mavi-review-workspace"');
    expect(body).toContain("Back to thread");
    expect(body).toContain("Send comments to thread");
    expect(body).toContain("alpha.ts");
    expect(body).toContain("beta.ts");
    expect(body).toContain("Use named constant");
    expect(body).toContain("Revert hunk");
    expect(body).toContain("Revert file");
    expect(body).toContain("Keep");
  });

  it("disables revert controls for SSH sessions and proposed edits", () => {
    const sshRender = render(MaviReviewWorkspace, {
      props: {
        threadKey: "thread-review-test",
        thread: makeThread(),
        target: { kind: "ssh", host: "gpu", dir: "/repo" },
        sessionId: "sess-1",
        onClose: () => {},
      },
    });
    expect(sshRender.body).toContain("SSH · read-only");
    expect(sshRender.body).toMatch(/disabled=""[^>]*data-testid="mavi-review-revert-file"/);
    expect(sshRender.body).toMatch(/disabled=""[^>]*data-testid="mavi-review-revert-hunk"/);

    const proposedRender = render(MaviReviewWorkspace, {
      props: {
        threadKey: "thread-review-test",
        thread: makeThread({ proposed: true }),
        target: { kind: "local", root: "/repo" },
        sessionId: "sess-1",
        onClose: () => {},
      },
    });
    expect(proposedRender.body).toContain("Proposed");
    expect(proposedRender.body).toMatch(/disabled=""[^>]*data-testid="mavi-review-revert-hunk"/);
  });
});
