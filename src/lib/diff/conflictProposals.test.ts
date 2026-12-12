import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  buildResolvedProposalTree,
  landConflictProposal,
  loadConflictProposal,
} from "./conflictSession";

describe("conflict proposal IPC wrappers", () => {
  it("invokes cmd_load_conflict_proposal, cmd_build_resolved_proposal_tree, and cmd_land_conflict_proposal with exact payloads", async () => {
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
    await landConflictProposal("/tmp/repo", {
      proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
      target_branch: "main",
      candidate_tree_oid: "1111111111111111111111111111111111111111",
      verified_tree_oid: null,
      origin: "human",
      held: false,
      verify_in_scratch: true,
      commit_message: null,
      expected_proposal_commit_oid: "abc123",
      expected_tip_oid: "def456",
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
      [
        "cmd_land_conflict_proposal",
        {
          repoPath: "/tmp/repo",
          request: {
            proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
            target_branch: "main",
            candidate_tree_oid: "1111111111111111111111111111111111111111",
            verified_tree_oid: null,
            origin: "human",
            held: false,
            verify_in_scratch: true,
            commit_message: null,
            expected_proposal_commit_oid: "abc123",
            expected_tip_oid: "def456",
          },
        },
      ],
    ]);
  });
});
