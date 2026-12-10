import { beforeEach, describe, expect, it, vi } from "vitest";
import { IpcError } from "../ipc/invoke";

const invokeMock = vi.fn();

vi.mock("../ipc/invoke", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../ipc/invoke")>();
  return {
    ...actual,
    invoke: (...args: unknown[]) => invokeMock(...args),
  };
});

import {
  buildHunkFilePatch,
  commitWorktree,
  discardWorktreeFile,
  fetchWorktreeStatus,
  isDirtyWorktreeRestoreError,
  stageWorktreeFile,
  stageWorktreeHunk,
  undoTurnRestoreSnapshot,
  unstageWorktreeFile,
} from "./gitLanding";

beforeEach(() => {
  invokeMock.mockReset();
});

describe("mavi/gitLanding", () => {
  it("builds a FilePatch with additions and deletions selected and context unselected", () => {
    const patch = buildHunkFilePatch("src/app.ts", {
      oldStart: 10,
      oldLines: 3,
      newStart: 10,
      newLines: 4,
      lines: [" const a = 1;", "-const b = 2;", "+const b = 3;", "+const c = 4;", " export { a, b };"],
    });

    expect(patch.old_path).toBe("src/app.ts");
    expect(patch.new_path).toBe("src/app.ts");
    expect(patch.hunks).toHaveLength(1);
    expect(patch.hunks[0]!.header).toBe("@@ -10,3 +10,4 @@");
    expect(patch.hunks[0]!.lines).toEqual([
      { line_type: "Context", old_line_no: 10, new_line_no: 10, content: "const a = 1;", is_selected: false },
      { line_type: "Deletion", old_line_no: 11, content: "const b = 2;", is_selected: true },
      { line_type: "Addition", new_line_no: 11, content: "const b = 3;", is_selected: true },
      { line_type: "Addition", new_line_no: 12, content: "const c = 4;", is_selected: true },
      { line_type: "Context", old_line_no: 12, new_line_no: 13, content: "export { a, b };", is_selected: false },
    ]);
  });

  it("forwards thread root directly to staging, discard, status, and commit commands", async () => {
    invokeMock.mockResolvedValue({ policy: null, output: undefined });

    await fetchWorktreeStatus("/tmp/wt-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_get_status", { repoPath: "/tmp/wt-1" });

    await stageWorktreeFile("/tmp/wt-1", "src/a.ts");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_stage_file", {
      repoPath: "/tmp/wt-1",
      filePath: "src/a.ts",
    });

    await unstageWorktreeFile("/tmp/wt-1", "src/a.ts");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_unstage_file", {
      repoPath: "/tmp/wt-1",
      filePath: "src/a.ts",
    });

    await stageWorktreeHunk("/tmp/wt-1", "src/a.ts", {
      oldStart: 1,
      oldLines: 1,
      newStart: 1,
      newLines: 1,
      lines: ["-old", "+new"],
    });
    expect(invokeMock).toHaveBeenLastCalledWith(
      "cmd_stage_selective_patch",
      expect.objectContaining({
        repoPath: "/tmp/wt-1",
        filePatch: expect.objectContaining({ old_path: "src/a.ts", new_path: "src/a.ts" }),
      }),
    );

    await discardWorktreeFile("/tmp/wt-1", "src/b.ts");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_discard_changes", {
      repoPath: "/tmp/wt-1",
      filePath: "src/b.ts",
    });

    await commitWorktree("/tmp/wt-1", "feat: land hunk");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_commit", {
      repoPath: "/tmp/wt-1",
      message: "feat: land hunk",
      amend: false,
      allowSecrets: false,
    });

    await commitWorktree("/tmp/wt-1", "feat: land hunk", { allowSecrets: true });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_commit", {
      repoPath: "/tmp/wt-1",
      message: "feat: land hunk",
      amend: false,
      allowSecrets: true,
    });
  });

  it("propagates secret_scan_blocked IpcError from cmd_commit", async () => {
    invokeMock.mockRejectedValueOnce(new IpcError("secret_scan_blocked", "Detected token in src/config.ts:4"));
    await expect(commitWorktree("/tmp/wt-1", "add config")).rejects.toMatchObject({
      kind: "secret_scan_blocked",
      message: "Detected token in src/config.ts:4",
    });
  });

  it("identifies dirty worktree restore errors", () => {
    expect(
      isDirtyWorktreeRestoreError(new Error("working tree has uncommitted changes; pass force=true to overwrite them")),
    ).toBe(true);
    expect(
      isDirtyWorktreeRestoreError("working tree became dirty before restore; pass force=true to overwrite"),
    ).toBe(true);
    expect(isDirtyWorktreeRestoreError(new Error("checkpoint ref not found"))).toBe(false);
  });

  it("undoes a turn restore snapshot using cmd_list_op_snapshots and cmd_undo_op_snapshot", async () => {
    invokeMock
      .mockResolvedValueOnce({
        snapshots: [
          {
            seq: 42,
            refs: [{ refname: "refs/heads/main", current_oid: "abc123", old_oid: "def456" }],
          },
        ],
      })
      .mockResolvedValueOnce({ output: { seq: 42, restored_refs: 1 } });

    await undoTurnRestoreSnapshot("/tmp/wt-1", 42);

    expect(invokeMock).toHaveBeenNthCalledWith(1, "cmd_list_op_snapshots", {
      repoPath: "/tmp/wt-1",
      limit: 50,
    });
    expect(invokeMock).toHaveBeenNthCalledWith(2, "cmd_undo_op_snapshot", {
      repoPath: "/tmp/wt-1",
      plan: {
        seq: 42,
        expected_refs: [{ refname: "refs/heads/main", expected_oid: "abc123" }],
        confirm_dirty: true,
      },
    });
  });
});
