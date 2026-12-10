import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviChanges from "./MaviChanges.svelte";
import MaviHunks from "./MaviHunks.svelte";
import { applyLine, emptyThread } from "../../mavi/reduce";
import { reviewCommentsStore } from "../../diff/reviewComments";
import type { MaviHunk, ThreadState } from "../../mavi/types";

const SAMPLE_HUNK: MaviHunk = {
  oldStart: 10,
  oldLines: 2,
  newStart: 10,
  newLines: 3,
  lines: [" const x = 1;", "-const y = 2;", "+const y = 3;", "+const z = 4;"],
};

function threadWithAppliedEdit(): ThreadState {
  const state = emptyThread();
  applyLine(state, JSON.stringify({ type: "mavi_user", turn: 1, text: "Edit app" }), 1);
  applyLine(
    state,
    JSON.stringify({
      type: "assistant",
      message: {
        id: "m1",
        content: [
          {
            type: "tool_use",
            id: "tool-1",
            name: "Edit",
            input: { file_path: "/repo/wt/src/app.ts", old_string: "y = 2", new_string: "y = 3" },
          },
        ],
      },
    }),
    2,
  );
  applyLine(
    state,
    JSON.stringify({
      type: "user",
      message: {
        content: [{ type: "tool_result", tool_use_id: "tool-1", content: "ok", is_error: false }],
      },
      tool_use_result: {
        structuredPatch: [SAMPLE_HUNK],
      },
    }),
    3,
  );
  applyLine(
    state,
    JSON.stringify({
      type: "mavi_turn_files",
      turn: 1,
      available: true,
      partial: false,
      moved: [{ path: "src/app.ts", code: " M" }],
      checkpoint: {
        ref_name: "refs/gitpulse/turns/abc123/0000000000000001",
        id: "0000000000000001",
        commit: "deadbeef",
        outcome: "captured",
        reason: null,
      },
    }),
    4,
  );
  applyLine(state, JSON.stringify({ type: "result", subtype: "success", is_error: false }), 5);
  return state;
}

beforeEach(() => {
  reviewCommentsStore.clearScope("mavi:thread-1:/repo/wt");
  reviewCommentsStore.clearScope("mavi:thread-ssh:remote");
});

describe("MaviHunks interactive review & hunk staging", () => {
  it("renders line comment triggers, comment badges, and Stage hunk on numbered applied hunks", () => {
    const scopeKey = "mavi:thread-1:/repo/wt";
    const comment = reviewCommentsStore.add({
      scopeKey,
      filePath: "src/app.ts",
      startLine: 11,
      endLine: 11,
      side: "new",
      snippet: "+const y = 3;",
      note: "Check edge case",
    });

    const html = render(MaviHunks, {
      props: {
        hunks: [SAMPLE_HUNK],
        numbered: true,
        filePath: "src/app.ts",
        comments: comment ? [comment] : [],
        canComment: true,
        canStageHunk: true,
        onAddComment: () => {},
        onStageHunk: () => {},
      },
    }).body;

    expect(html).toContain('data-testid="mavi-stage-hunk-btn"');
    expect(html).toContain('data-testid="mavi-line-comment-trigger"');
    expect(html).toContain('data-testid="mavi-hunk-comment-badge"');
  });

  it("disables line-anchored comments and hunk staging on proposed (unnumbered) hunks", () => {
    const html = render(MaviHunks, {
      props: {
        hunks: [SAMPLE_HUNK],
        numbered: false,
        filePath: "src/app.ts",
        canComment: true,
        canStageHunk: true,
        onAddComment: () => {},
        onStageHunk: () => {},
      },
    }).body;

    expect(html).not.toContain('data-testid="mavi-stage-hunk-btn"');
    expect(html).not.toContain('data-testid="mavi-line-comment-trigger"');
    expect(html).toContain("Proposed: line numbers are known once it is applied");
  });
});

describe("MaviChanges review queue, turn checkpoints, and Git landing", () => {
  it("renders Restore turn, review queue across two files, and local Git landing footer", () => {
    const thread = threadWithAppliedEdit();
    const scopeKey = "mavi:thread-1:/repo/wt";
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/app.ts",
      startLine: 11,
      endLine: 12,
      side: "new",
      note: "Rename z to something descriptive",
    });
    reviewCommentsStore.add({
      scopeKey,
      filePath: "src/util.ts",
      startLine: 4,
      endLine: 4,
      side: "new",
      note: "Handle null input",
    });

    const html = render(MaviChanges, {
      props: {
        thread,
        root: "/repo/wt",
        sessionId: "mavi-1",
        threadKey: "thread-1",
        isRemote: false,
        focus: "src/app.ts",
        onHide: () => {},
      },
    }).body;

    expect(html).toContain('data-testid="mavi-restore-turn-btn"');
    expect(html).toContain('data-testid="mavi-review-queue"');
    expect(html).toContain('data-testid="mavi-send-review-btn"');
    expect(html).toContain("src/app.ts:11-12");
    expect(html).toContain("src/util.ts:4");
    expect(html).toContain('data-testid="mavi-landing-footer"');
    expect(html).toContain('data-testid="mavi-change-stage-btn"');
    expect(html).toContain('data-testid="mavi-change-discard-btn"');
    expect(html).not.toContain('data-testid="mavi-remote-git-notice"');
  });

  it("hides local-only Git staging, commit, and checkpoint restore controls on remote SSH threads", () => {
    const thread = threadWithAppliedEdit();
    const html = render(MaviChanges, {
      props: {
        thread,
        root: null,
        sessionId: "mavi-ssh",
        threadKey: "thread-ssh",
        isRemote: true,
        focus: "src/app.ts",
        onHide: () => {},
      },
    }).body;

    expect(html).toContain('data-testid="mavi-remote-git-notice"');
    expect(html).not.toContain('data-testid="mavi-restore-turn-btn"');
    expect(html).not.toContain('data-testid="mavi-landing-footer"');
    expect(html).not.toContain('data-testid="mavi-change-stage-btn"');
    expect(html).not.toContain('data-testid="mavi-change-discard-btn"');
    expect(html).not.toContain('data-testid="mavi-stage-hunk-btn"');
  });

  it("keeps secret-scan override and direct root targeting wired in MaviChanges.svelte", () => {
    const source = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
    expect(source).toContain('commitError?.kind === "secret_scan_blocked"');
    expect(source).toContain("Commit anyway");
    expect(source).toContain("restoreTurnCheckpoint(targetRoot, checkpointRef");
    expect(source).toContain("stageWorktreeFile(targetRoot, path)");
    expect(source).toContain("stageWorktreeHunk(targetRoot, path, hunk)");
    expect(source).toContain("discardWorktreeFile(targetRoot, path)");
    expect(source).toContain("commitWorktree(targetRoot, message, { allowSecrets })");
  });
});
