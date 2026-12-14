import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  buildResolvedProposalTree,
  dropConflictProposal,
  loadConflictProposal,
  verifyAndLandProposal,
} from "./conflictSession";

describe("conflict proposal IPC wrappers", () => {
  it("invokes cmd_load_conflict_proposal and cmd_build_resolved_proposal_tree with exact payloads", async () => {
    invoke.mockClear();
    await loadConflictProposal("/tmp/repo", "refs/gitpulse/proposals/0123456789abcdef/deadbeef");
    await buildResolvedProposalTree("/tmp/repo", {
      proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
      expected_proposal_commit_oid: "abc123",
      target_tip_oid: null,
      resolutions: [
        {
          file_path: "src/app.ts",
          revision: "rev-1",
          choice: "AcceptProposal",
        },
      ],
    });
    expect(invoke.mock.calls).toEqual([
      [
        "cmd_load_conflict_proposal",
        {
          repoPath: "/tmp/repo",
          proposalRef: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
        },
      ],
      [
        "cmd_build_resolved_proposal_tree",
        {
          repoPath: "/tmp/repo",
          request: {
            proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
            expected_proposal_commit_oid: "abc123",
            target_tip_oid: null,
            resolutions: [
              {
                file_path: "src/app.ts",
                revision: "rev-1",
                choice: "AcceptProposal",
              },
            ],
          },
        },
      ],
    ]);
  });

  it("invokes cmd_verify_and_land_proposal and cmd_drop_conflict_proposal with exact payloads", async () => {
    invoke.mockClear();
    await verifyAndLandProposal("/tmp/repo", {
      proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
      target_branch: "main",
      expected_proposal_commit_oid: "abc123",
      expected_target_tip_oid: "def456",
      resolutions: [
        {
          file_path: "src/app.ts",
          revision: "rev-1",
          choice: "AcceptProposal",
        },
      ],
      commit_message: null,
      squash: false,
      origin: "human",
      resolver: "human",
      requested_by: "desktop:conflict-editor",
      held_reason: null,
    });
    await dropConflictProposal(
      "/tmp/repo",
      "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
    );
    expect(invoke.mock.calls).toEqual([
      [
        "cmd_verify_and_land_proposal",
        {
          repoPath: "/tmp/repo",
          request: {
            proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
            target_branch: "main",
            expected_proposal_commit_oid: "abc123",
            expected_target_tip_oid: "def456",
            resolutions: [
              {
                file_path: "src/app.ts",
                revision: "rev-1",
                choice: "AcceptProposal",
              },
            ],
            commit_message: null,
            squash: false,
            origin: "human",
            resolver: "human",
            requested_by: "desktop:conflict-editor",
            held_reason: null,
          },
        },
      ],
      [
        "cmd_drop_conflict_proposal",
        {
          repoPath: "/tmp/repo",
          proposalRef: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
        },
      ],
    ]);
  });
});
