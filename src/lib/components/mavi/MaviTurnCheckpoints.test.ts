/**
 * Component and flow tests for inline turn checkpoints, diff preview, and
 * confirmed worktree restore in MaviTimeline and MaviChanges.
 */
import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import MaviTimeline from "./MaviTimeline.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviCustomizePopover from "./MaviCustomizePopover.svelte";
import { applyLine, emptyThread } from "../../mavi/reduce";
import { parseMultiFilePatch } from "../../mavi/changes";
import {
  buildRestoreConfirmOptions,
  checkpointStatusWord,
  checkpointTone,
  checkpointWarningText,
  isCheckpointPartial,
  isCheckpointRestorable,
  primaryTurnCheckpoint,
  restorableTurnCheckpoint,
  selectRewindTurn,
  selectUndoTarget,
  shortCheckpointId,
} from "../../mavi/checkpoints";
import { maviStore } from "../../mavi/store.svelte";
import type { Omissions } from "../../diff/turnCheckpoints";
import type { ThreadState } from "../../mavi/types";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../../ipc/invoke", () => ({ invoke }));

import { diffTurnCheckpoint, restoreTurnCheckpoint } from "../../diff/turnCheckpoints";
import { askConfirm, completePrompt, promptState } from "../../stores/modalStore";
import { get } from "svelte/store";

const timelineSource = readFileSync(new URL("./MaviTimeline.svelte", import.meta.url), "utf8");
const changesSource = readFileSync(new URL("./MaviChanges.svelte", import.meta.url), "utf8");
const paneSource = readFileSync(new URL("./MaviPane.svelte", import.meta.url), "utf8");
const popoverSource = readFileSync(new URL("./MaviCustomizePopover.svelte", import.meta.url), "utf8");

function baseOmissions(overrides: Partial<Omissions> = {}): Omissions {
  return {
    untracked_found: 0,
    untracked_admitted: 0,
    env_files: 0,
    secret_flagged: 0,
    unreadable_or_special: 0,
    too_large: 0,
    nested_repos: 0,
    tool_state: 0,
    wholesale: null,
    wholesale_detail: null,
    cap_files: 200,
    cap_bytes: 10_000_000,
    found_bytes: 0,
    ...overrides,
  };
}

function threadWithCheckpoint(
  endOverrides: Partial<{
    outcome: string;
    id: string | null;
    ref_name: string | null;
    commit: string | null;
    omissions: Omissions | null;
    reason: string | null;
  }> = {},
): ThreadState {
  const state = emptyThread();
  applyLine(state, JSON.stringify({ type: "mavi_user", text: "Update token.ts", turn: 1 }));
  applyLine(
    state,
    JSON.stringify({
      type: "mavi_turn_checkpoint",
      turn: 1,
      event: "turn_start",
      outcome: "captured",
      id: "1700000000001-0001",
      ref_name: "refs/gitpulse/turns/k1/1700000000001-0001",
      commit: "111111aaaa",
      omissions: baseOmissions(),
      reason: null,
    }),
  );
  applyLine(
    state,
    JSON.stringify({
      type: "result",
      subtype: "success",
      is_error: false,
      duration_ms: 14000,
      total_cost_usd: 0.08,
    }),
  );
  applyLine(
    state,
    JSON.stringify({
      type: "mavi_turn_checkpoint",
      turn: 1,
      event: "turn_end",
      outcome: endOverrides.outcome ?? "captured",
      id: "id" in endOverrides ? endOverrides.id : "1700000000002-0002",
      ref_name:
        "ref_name" in endOverrides
          ? endOverrides.ref_name
          : "refs/gitpulse/turns/k1/1700000000002-0002",
      commit: "commit" in endOverrides ? endOverrides.commit : "a8f3c1dead",
      omissions: "omissions" in endOverrides ? endOverrides.omissions : baseOmissions(),
      reason: "reason" in endOverrides ? endOverrides.reason : null,
    }),
  );
  return state;
}

beforeEach(() => {
  invoke.mockReset();
  maviStore.timelines = {};
});

describe("Mavi checkpoint Svelte components", () => {
  it("compile cleanly with zero warnings", () => {
    for (const [filename, src] of [
      ["MaviTimeline.svelte", timelineSource],
      ["MaviChanges.svelte", changesSource],
      ["MaviPane.svelte", paneSource],
      ["MaviCustomizePopover.svelte", popoverSource],
    ]) {
      const { warnings } = compile(src, { generate: "client", filename });
      expect(warnings, filename).toEqual([]);
    }
  });

  it("renders the checkpoint badge and Rewind button on turn_end in MaviTimeline", () => {
    const thread = threadWithCheckpoint();
    const html = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onRewindTurn: () => {},
        onOpenFile: () => {},
      },
    }).body;
    expect(html).toContain('data-testid="mavi-turn-checkpoint-badge"');
    expect(html).toContain("Checkpoint a8f3c1");
    expect(html).toContain('data-testid="mavi-turn-rewind-btn"');
    expect(html).toContain("Rewind");
  });

  it("renders a warning badge without Rewind when a checkpoint was skipped", () => {
    const thread = threadWithCheckpoint({
      outcome: "skipped",
      id: null,
      ref_name: null,
      commit: null,
      reason: "unborn branch",
    });
    // Also mark start as skipped so nothing is restorable for turn 1.
    thread.turnCheckpoints[1] = {
      end: thread.turnCheckpoints[1]!.end,
    };
    const html = render(MaviTimeline, {
      props: {
        thread,
        root: "/repo",
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onRewindTurn: () => {},
        onOpenFile: () => {},
      },
    }).body;
    expect(html).toContain('data-tone="warn"');
    expect(html).toContain("Checkpoint skipped");
    expect(html).not.toContain('data-testid="mavi-turn-rewind-btn"');
  });

  it("renders the checkpoint action bar with Checkpoint diff, Restore turn, and omission notes in MaviChanges", () => {
    const thread = threadWithCheckpoint({
      omissions: baseOmissions({ env_files: 1, untracked_found: 1, untracked_admitted: 0 }),
    });
    const html = render(MaviChanges, {
      props: {
        thread,
        root: "/repo",
        sessionId: "mavi-1",
        threadKey: "t1",
        onHide: () => {},
      },
    }).body;
    expect(html).toContain('data-testid="mavi-changes-checkpoint-bar"');
    expect(html).toContain("Checkpoint a8f3c1 · partial");
    expect(html).toContain("1 .env file excluded");
    expect(html).toContain('data-testid="mavi-checkpoint-diff-btn"');
    expect(html).toContain("Checkpoint diff");
    expect(html).toContain('data-testid="mavi-checkpoint-restore-btn"');
    expect(html).toContain("Restore turn");
  });

  it("renders the Automatic turn checkpoints toggle in MaviCustomizePopover", () => {
    const html = render(MaviCustomizePopover, { props: { open: true } }).body;
    expect(html).toContain("Automatic turn checkpoints");
  });
});

describe("Mavi checkpoint diff & confirmed restore flow", () => {
  it("invokes diffTurnCheckpoint and restoreTurnCheckpoint after confirmation and posts op_snapshot_ref notice", async () => {
    const thread = threadWithCheckpoint({
      omissions: baseOmissions({ env_files: 1, untracked_found: 1, untracked_admitted: 0 }),
    });
    maviStore.timelines = { t1: thread };

    invoke.mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_diff_turn_checkpoint") {
        return {
          id: "1700000000002-0002",
          against: "1700000000001-0001",
          base_commit: "111111aaaa",
          commit: "a8f3c1dead",
          patch: "@@ -1,1 +1,1 @@\n-old\n+new\n",
          truncated: false,
          redacted: false,
        };
      }
      if (cmd === "cmd_restore_turn_checkpoint") {
        return {
          checkpoint_ref: "refs/gitpulse/turns/k1/1700000000002-0002",
          commit: "a8f3c1dead",
          tree: "tree123",
          branch: "refs/heads/main",
          head_before: "aaa",
          head_after: "aaa",
          op_snapshot_ref: "refs/gitpulse/ops/000042",
          op_snapshot_seq: 42,
          forced: true,
        };
      }
      throw new Error(`unexpected cmd: ${cmd}`);
    });

    // 1. Diff inspection calls diffTurnCheckpoint against turn_start.
    const primary = primaryTurnCheckpoint(thread.turnCheckpoints[1])!;
    const diff = await diffTurnCheckpoint("/repo", primary.id!, thread.turnCheckpoints[1]!.start!.id!);
    expect(diff.patch).toContain("+new");
    expect(invoke).toHaveBeenCalledWith("cmd_diff_turn_checkpoint", {
      repoPath: "/repo",
      id: "1700000000002-0002",
      against: "1700000000001-0001",
    });

    // 2. Restore prompts with target ref, omission warning, and safety snapshot note.
    const restorable = restorableTurnCheckpoint(thread.turnCheckpoints[1])!;
    const confirmOpts = buildRestoreConfirmOptions(1, restorable, "rewind");
    expect(confirmOpts.message).toContain("refs/gitpulse/turns/k1/1700000000002-0002");
    expect(confirmOpts.message).toContain("1 .env file excluded");
    expect(confirmOpts.message).toContain("pre-restore safety snapshot");

    const pending = askConfirm(confirmOpts);
    expect(get(promptState)?.options.title).toBe("Restore Turn 1?");
    completePrompt(true);
    expect(await pending).toBe(true);

    // 3. Confirmed restore calls restoreTurnCheckpoint and posts notice containing op_snapshot_ref.
    const restored = await restoreTurnCheckpoint("/repo", restorable.refName, { force: true });
    maviStore.addNotice(
      "t1",
      `Restored worktree to Turn 1 (${restored.checkpoint_ref}). Pre-restore safety snapshot saved at ${restored.op_snapshot_ref}.`,
      "info",
    );
    expect(invoke).toHaveBeenCalledWith("cmd_restore_turn_checkpoint", {
      repoPath: "/repo",
      worktreePath: null,
      checkpointRef: "refs/gitpulse/turns/k1/1700000000002-0002",
      force: true,
    });
    const lastNotice = thread.items.at(-1);
    expect(lastNotice).toMatchObject({ kind: "notice", tone: "info" });
    if (lastNotice?.kind === "notice") {
      expect(lastNotice.text).toContain("refs/gitpulse/ops/000042");
    }
  });

  it("selects undo and rewind targets and classifies checkpoint states accurately", () => {
    const thread = threadWithCheckpoint();
    expect(selectRewindTurn(thread)).toBe(1);
    // /undo prefers turn_start of the latest turn to revert that turn's edits.
    expect(selectUndoTarget(thread)?.checkpoint.event).toBe("turn_start");
    expect(shortCheckpointId(thread.turnCheckpoints[1]!.end!)).toBe("a8f3c1");
    expect(checkpointStatusWord(thread.turnCheckpoints[1]!.end!)).toBe("saved");
    expect(checkpointTone(thread.turnCheckpoints[1]!.end!)).toBe("neutral");
    expect(checkpointWarningText(thread.turnCheckpoints[1]!.end!)).toBeNull();
    expect(isCheckpointPartial(thread.turnCheckpoints[1]!.end!)).toBe(false);
    expect(isCheckpointRestorable(thread.turnCheckpoints[1]!.end!)).toBe(true);
    const restorableEnd = restorableTurnCheckpoint(thread.turnCheckpoints[1])!;
    expect(buildRestoreConfirmOptions(1, restorableEnd, "rewind").message).toContain(
      "HEAD and tracked changes",
    );
  });

  it("selectUndoTarget never reverts earlier turns or treats latest turn end as an undo target", () => {
    // Turn 1 has only a restorable end (start was skipped): /undo must return null.
    const onlyEnd = threadWithCheckpoint();
    onlyEnd.turnCheckpoints[1] = { end: onlyEnd.turnCheckpoints[1]!.end };
    expect(selectUndoTarget(onlyEnd)).toBeNull();

    // Turn 1 has only start (no end), Turn 2 has skipped start: /undo must NOT revert Turn 1.
    const twoTurnsNoBoundary = threadWithCheckpoint();
    twoTurnsNoBoundary.turn = 2;
    twoTurnsNoBoundary.turnCheckpoints[1] = { start: twoTurnsNoBoundary.turnCheckpoints[1]!.start };
    twoTurnsNoBoundary.turnCheckpoints[2] = {
      start: {
        turn: 2,
        event: "turn_start",
        outcome: "skipped",
        id: null,
        refName: null,
        commit: null,
        omissions: null,
        reason: "disabled",
      },
    };
    expect(selectUndoTarget(twoTurnsNoBoundary)).toBeNull();

    // Turn 1 has restorable end, Turn 2 has skipped start: /undo uses Turn 1's end for Turn 2.
    const twoTurnsPrevEnd = threadWithCheckpoint();
    twoTurnsPrevEnd.turn = 2;
    twoTurnsPrevEnd.turnCheckpoints[2] = {
      start: {
        turn: 2,
        event: "turn_start",
        outcome: "skipped",
        id: null,
        refName: null,
        commit: null,
        omissions: null,
        reason: "disabled",
      },
    };
    const undoTarget = selectUndoTarget(twoTurnsPrevEnd);
    expect(undoTarget?.turn).toBe(2);
    expect(undoTarget?.checkpoint.event).toBe("turn_end");
    expect(undoTarget?.checkpoint.refName).toBe("refs/gitpulse/turns/k1/1700000000002-0002");
  });

  it("parseMultiFilePatch preserves file boundaries and keeps text hunks alongside binary files", () => {
    const patch = [
      "diff --git a/assets/logo.png b/assets/logo.png",
      "index 1111111..2222222 100644",
      "Binary files a/assets/logo.png and b/assets/logo.png differ",
      "diff --git a/src/a.ts b/src/a.ts",
      "index 3333333..4444444 100644",
      "--- a/src/a.ts",
      "+++ b/src/a.ts",
      "@@ -1,2 +1,2 @@",
      "-const a = 1;",
      "+const a = 2;",
      " export { a };",
      "diff --git a/src/b.ts b/src/b.ts",
      "index 5555555..6666666 100644",
      "--- a/src/b.ts",
      "+++ b/src/b.ts",
      "@@ -1,1 +1,2 @@",
      " export const b = 1;",
      "+export const c = 2;",
    ].join("\n");

    const parsed = parseMultiFilePatch(patch);
    expect(parsed).toHaveLength(3);
    expect(parsed[0]).toEqual({ path: "assets/logo.png", hunks: [], binary: true });
    expect(parsed[1]?.path).toBe("src/a.ts");
    expect(parsed[1]?.binary).toBe(false);
    expect(parsed[1]?.hunks).toHaveLength(1);
    expect(parsed[1]?.hunks[0]?.lines).toEqual(["-const a = 1;", "+const a = 2;", " export { a };"]);
    expect(parsed[2]?.path).toBe("src/b.ts");
    expect(parsed[2]?.binary).toBe(false);
    expect(parsed[2]?.hunks[0]?.lines).toEqual([" export const b = 1;", "+export const c = 2;"]);
  });

  it("isLocalWorktreeBusy detects active turns on the same local worktree root", () => {
    maviStore.records = [
      {
        key: "k1",
        title: "Active",
        target: { kind: "local", root: "/repo/" },
        mode: "default",
        sessionId: "s1",
        conversationId: null,
        model: null,
        createdAt: 1,
        lastActivityAt: 1,
        seenAt: 1,
        movedToTerminalAt: null,
        workSummary: null,
      },
    ];
    maviStore.summaries = {
      s1: {
        id: "s1",
        phase: "working",
        turns: 1,
        cost_usd: 0,
        last_turn: null,
        touched: [],
        pending: 0,
        background: 0,
        reconnecting: false,
      } as never,
    };
    expect(maviStore.isLocalWorktreeBusy("/repo")).toBe(true);
    expect(maviStore.isLocalWorktreeBusy("/other")).toBe(false);
    maviStore.summaries = {
      s1: { ...maviStore.summaries.s1!, phase: "idle" },
    };
    expect(maviStore.isLocalWorktreeBusy("/repo")).toBe(false);
    maviStore.records = [];
    maviStore.summaries = {};
  });
});
