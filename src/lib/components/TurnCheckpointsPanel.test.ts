import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";

const invokeMock = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", () => ({
  invoke: invokeMock,
}));

const { default: TurnCheckpointsPanel } = await import("./TurnCheckpointsPanel.svelte");
const { restoreTurnCheckpoint } = await import("../diff/turnCheckpoints");

describe("TurnCheckpointsPanel restore wiring", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("renders empty-repo prompt when repoPath is null and list chrome when repoPath is set", () => {
    const empty = render(TurnCheckpointsPanel, { props: { repoPath: null } }).body;
    expect(empty).toContain("Open a repository to inspect agent turn checkpoints.");

    const active = render(TurnCheckpointsPanel, { props: { repoPath: "/tmp/demo-repo" } }).body;
    expect(active).toContain('aria-label="Filter turn checkpoints"');
  });

  it("wires restoreTurnCheckpoint with askConfirm, force:false first call, loud dirty-tree refusal, explicit force:true retry, and undo snapshot display", () => {
    const src = readFileSync(new URL("./TurnCheckpointsPanel.svelte", import.meta.url), "utf8");
    expect(src).toContain("restoreTurnCheckpoint");
    expect(src).toContain("askConfirm");
    expect(src).toContain('data-testid="turn-checkpoint-restore-btn"');
    expect(src).toContain("{ force: false }");
    expect(src).toContain("isDirtyWorktreeError");
    expect(src).toContain("Overwrite uncommitted changes?");
    expect(src).toContain("force: true");
    expect(src).toContain('data-testid="turn-checkpoint-restore-notice"');
    expect(src).toContain("restoreResult.op_snapshot_ref");
    expect(src).toContain('data-testid="turn-checkpoint-restore-error"');
  });

  it("calls cmd_restore_turn_checkpoint with force=false by default and supports explicit force=true retry returning op_snapshot_ref", async () => {
    invokeMock
      .mockRejectedValueOnce(
        new Error("working tree has uncommitted changes; pass force=true to overwrite them"),
      )
      .mockResolvedValueOnce({
        checkpoint_ref: "refs/gitpulse/turns/turn-1",
        commit: "abc1234567890",
        tree: "def1234567890",
        branch: "main",
        head_before: "1111111",
        head_after: "1111111",
        op_snapshot_ref: "refs/gitpulse/ops/000042",
        op_snapshot_seq: 42,
        forced: true,
      });

    await expect(
      restoreTurnCheckpoint("/tmp/demo-repo", "refs/gitpulse/turns/turn-1", { force: false }),
    ).rejects.toThrow("working tree has uncommitted changes; pass force=true to overwrite them");

    expect(invokeMock).toHaveBeenNthCalledWith(1, "cmd_restore_turn_checkpoint", {
      repoPath: "/tmp/demo-repo",
      worktreePath: null,
      checkpointRef: "refs/gitpulse/turns/turn-1",
      force: false,
    });

    const forced = await restoreTurnCheckpoint("/tmp/demo-repo", "refs/gitpulse/turns/turn-1", {
      force: true,
    });
    expect(invokeMock).toHaveBeenNthCalledWith(2, "cmd_restore_turn_checkpoint", {
      repoPath: "/tmp/demo-repo",
      worktreePath: null,
      checkpointRef: "refs/gitpulse/turns/turn-1",
      force: true,
    });
    expect(forced.op_snapshot_ref).toBe("refs/gitpulse/ops/000042");
    expect(forced.forced).toBe(true);
  });
});
