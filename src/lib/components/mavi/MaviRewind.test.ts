import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import MaviTimeline from "./MaviTimeline.svelte";
import MaviChanges from "./MaviChanges.svelte";
import MaviRewindDialog from "./MaviRewindDialog.svelte";
import { emptyThread } from "../../mavi/reduce";
import type { ThreadState } from "../../mavi/types";

function sampleThread(): ThreadState {
  const thread = emptyThread();
  thread.turn = 2;
  thread.turnCheckpoints = {
    1: {
      start: { refName: "refs/gitpulse/turns/repo/t1-start", commit: "aaa111", omissions: null },
      end: { refName: "refs/gitpulse/turns/repo/t1-end", commit: "aaa222", omissions: null },
    },
    2: {
      start: { refName: "refs/gitpulse/turns/repo/t2-start", commit: "bbb111", omissions: null },
      end: { refName: "refs/gitpulse/turns/repo/t2-end", commit: "bbb222", omissions: null },
    },
  };
  thread.items = [
    { kind: "user", id: "u1", turn: 1, text: "Add checkpoint restore", at: 1000 },
    {
      kind: "tool",
      id: "tool1",
      turn: 1,
      name: "Edit",
      input: { file_path: "/repo/src/app.ts", old_string: "a", new_string: "b" },
      partialInput: "",
      status: "ok",
      result: "",
      patch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ["-a", "+b"] }],
      parentId: null,
      approval: null,
      background: false,
      startedAt: 1001,
    },
    {
      kind: "turn_end",
      id: "e1",
      turn: 1,
      subtype: "success",
      ok: true,
      interrupted: false,
      durationMs: 1200,
      costUsd: 0.02,
      summary: null,
      history: false,
    },
    { kind: "user", id: "u2", turn: 2, text: "Experiment with risky refactor", at: 2000 },
    {
      kind: "turn_end",
      id: "e2",
      turn: 2,
      subtype: "success",
      ok: true,
      interrupted: false,
      durationMs: 900,
      costUsd: 0.01,
      summary: null,
      history: false,
    },
    {
      kind: "rewind",
      id: "rw1",
      turn: 2,
      targetTurn: 1,
      mode: "files_and_chat",
      checkpointRef: "refs/gitpulse/turns/repo/t1-end",
      opSnapshotRef: "refs/gitpulse/ops/1",
      opSnapshotSeq: 7,
      backupCheckpointRef: "refs/gitpulse/turns/repo/backup",
    },
  ];
  thread.rewoundTurns = { 2: true };
  return thread;
}

describe("Mavi rewind & per-file restore UI", () => {
  it("renders Rewind button on local checkpointed turns, dashed rewind divider, Undo rewind, and collapsed rewound turn", () => {
    const { body } = render(MaviTimeline, {
      props: {
        thread: sampleThread(),
        root: "/repo",
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
        onRewindTurn: () => {},
        onUndoRewind: async () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-turn-rewind"');
    expect(body).toContain('data-testid="mavi-rewind-divider"');
    expect(body).toContain("Rewound to Turn 1 · Files and chat reset");
    expect(body).toContain('data-testid="mavi-undo-rewind"');
    expect(body).toContain("Undo rewind");
    expect(body).toContain('data-testid="mavi-rewound-turn"');
    expect(body).toContain("Experiment with risky refactor");
  });

  it("hides local checkpoint Rewind buttons on remote SSH threads (root === null)", () => {
    const { body } = render(MaviTimeline, {
      props: {
        thread: sampleThread(),
        root: null,
        working: false,
        onAnswer: async () => {},
        onShowTurn: () => {},
        onOpenFile: () => {},
        onRewindTurn: () => {},
        onUndoRewind: async () => {},
      },
    });
    expect(body).not.toContain('data-testid="mavi-turn-rewind"');
    expect(body).not.toContain('data-testid="mavi-undo-rewind"');
  });

  it("renders Revert file and Rewind turn in MaviChanges for local threads with turn_start checkpoint", () => {
    const { body } = render(MaviChanges, {
      props: {
        thread: sampleThread(),
        root: "/repo",
        sessionId: "s1",
        working: false,
        focus: "src/app.ts",
        turn: 1,
        onHide: () => {},
        onRevertFile: async () => {},
        onRewindTurn: () => {},
      },
    });
    expect(body).toContain('data-testid="mavi-changes-rewind-turn"');
    expect(body).toContain("Rewind turn");
    expect(body).toContain('data-testid="mavi-change-revert-file"');
    expect(body).toContain("Revert file");
  });

  it("omits Revert file and Rewind turn in MaviChanges for remote SSH threads", () => {
    const { body } = render(MaviChanges, {
      props: {
        thread: sampleThread(),
        root: null,
        sessionId: "s1",
        working: false,
        focus: "src/app.ts",
        turn: 1,
        onHide: () => {},
        onRevertFile: async () => {},
        onRewindTurn: () => {},
      },
    });
    expect(body).not.toContain('data-testid="mavi-changes-rewind-turn"');
    expect(body).not.toContain('data-testid="mavi-change-revert-file"');
  });

  it("renders MaviRewindDialog with two rewind modes when open", () => {
    const { body } = render(MaviRewindDialog, {
      props: {
        open: true,
        turn: 2,
        repoPath: "/repo",
        checkpointRef: "refs/gitpulse/turns/repo/t2-end",
        onConfirm: async () => {},
      },
    });
    expect(body).toContain("Rewind to Turn 2");
    expect(body).toContain("Restore files only");
    expect(body).toContain("keeps the live agent conversation");
    expect(body).toContain("Restore files and rewind chat");
    expect(body).toContain("starts a fresh session from Turn 2");
  });
});
