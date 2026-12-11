import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  dequeueMergeTrainLane,
  enqueueMergeTrainLanes,
  getCiPlaybookStatus,
  getMergeTrainStatus,
  triggerCiPlaybook,
  updateMergeTrainConfig,
} from "./client";

describe("mergeTrain IPC client", () => {
  it("invokes merge train and CI playbook commands with exact Tauri payloads", async () => {
    invoke.mockClear();

    await getMergeTrainStatus("/tmp/repo", true);
    await enqueueMergeTrainLanes("/tmp/repo", {
      target_branch: "main",
      lanes: [
        {
          branch: "mavi/fix-auth",
          worktree_path: "/tmp/repo-wt",
          source_oid: "1111111111111111111111111111111111111111",
          pr_number: 184,
        },
      ],
    });
    await dequeueMergeTrainLane("/tmp/repo", "mavi/fix-auth");
    await updateMergeTrainConfig("/tmp/repo", {
      targetBranch: "release",
      verifyInScratch: false,
      removeWorktrees: true,
    });
    await getCiPlaybookStatus("/tmp/repo");
    await triggerCiPlaybook("/tmp/repo", {
      branch: "mavi/fix-auth",
      workflow_name: "CI",
      check_name: "test",
      run_id: 42,
      head_sha: "2222222222222222222222222222222222222222",
      raw_log: "error: assertion failed",
    });

    expect(invoke.mock.calls).toEqual([
      ["cmd_merge_train_status", { repoPath: "/tmp/repo", refreshCollisions: true }],
      [
        "cmd_merge_train_enqueue",
        {
          repoPath: "/tmp/repo",
          request: {
            target_branch: "main",
            lanes: [
              {
                branch: "mavi/fix-auth",
                worktree_path: "/tmp/repo-wt",
                source_oid: "1111111111111111111111111111111111111111",
                pr_number: 184,
              },
            ],
          },
        },
      ],
      ["cmd_merge_train_dequeue", { repoPath: "/tmp/repo", branch: "mavi/fix-auth" }],
      [
        "cmd_merge_train_update_config",
        {
          repoPath: "/tmp/repo",
          targetBranch: "release",
          verifyInScratch: false,
          removeWorktrees: true,
        },
      ],
      ["cmd_ci_playbook_status", { repoPath: "/tmp/repo" }],
      [
        "cmd_ci_playbook_trigger",
        {
          repoPath: "/tmp/repo",
          request: {
            branch: "mavi/fix-auth",
            workflow_name: "CI",
            check_name: "test",
            run_id: 42,
            head_sha: "2222222222222222222222222222222222222222",
            raw_log: "error: assertion failed",
          },
        },
      ],
    ]);
  });
});
