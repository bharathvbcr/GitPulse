// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn().mockResolvedValue({}),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  buildResolvedProposalTree,
  landResolvedProposal,
  listConflictProposals,
  loadConflictProposal,
} from "./conflictSession";

describe("conflict proposal IPC wrappers", () => {
  it("invokes cmd_list_conflict_proposals with optional branch filter", async () => {
    invoke.mockClear();
    await listConflictProposals("/tmp/repo");
    await listConflictProposals("/tmp/repo", "main");
    expect(invoke.mock.calls).toEqual([
      [
        "cmd_list_conflict_proposals",
        {
          repoPath: "/tmp/repo",
          branch: null,
        },
      ],
      [
        "cmd_list_conflict_proposals",
        {
          repoPath: "/tmp/repo",
          branch: "main",
        },
      ],
    ]);
  });

  it("invokes cmd_load_conflict_proposal, cmd_build_resolved_proposal_tree, and cmd_land_resolved_proposal with exact payloads", async () => {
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
    await landResolvedProposal("/tmp/repo", {
      proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
      target_branch: "main",
      expected_proposal_commit_oid: "abc123",
      expected_target_tip_oid: "def456",
      tree_oid: "999999",
      resolutions: [
        {
          file_path: "src/app.ts",
          revision: "rev-1",
          choice: "AcceptProposal",
        },
      ],
      resolver: "test-model",
      requested_by: "tester",
      commit_message: null,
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
        "cmd_land_resolved_proposal",
        {
          repoPath: "/tmp/repo",
          request: {
            proposal_ref: "refs/gitpulse/proposals/0123456789abcdef/deadbeef",
            target_branch: "main",
            expected_proposal_commit_oid: "abc123",
            expected_target_tip_oid: "def456",
            tree_oid: "999999",
            resolutions: [
              {
                file_path: "src/app.ts",
                revision: "rev-1",
                choice: "AcceptProposal",
              },
            ],
            resolver: "test-model",
            requested_by: "tester",
            commit_message: null,
          },
        },
      ],
    ]);
  });
});
