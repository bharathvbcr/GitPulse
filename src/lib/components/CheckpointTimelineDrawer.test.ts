import { render } from "svelte/server";
import { describe, expect, it, vi } from "vitest";
import CheckpointTimelineDrawer from "./CheckpointTimelineDrawer.svelte";
import type {
  TurnCheckpointDiff,
  TurnCheckpointList,
  TurnCheckpointPolicyView,
  TurnCheckpointSummary,
} from "../diff/turnCheckpoints";

function makeTurn(overrides: Partial<TurnCheckpointSummary> = {}): TurnCheckpointSummary {
  return {
    id: "turn-001",
    ref_name: "refs/gitpulse/turns/repo/turn-001",
    commit: "abcdef1234567890",
    tree: "1234567890abcdef",
    parent: "0000001111112222",
    created_at: Math.floor(Date.now() / 1000) - 600,
    label: "Refactor auth middleware",
    event: "turn_end",
    session_id: "a4f91c2e-9999",
    branch: "main",
    files: 2,
    additions: 38,
    deletions: 11,
    stats_complete: true,
    omissions: {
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
      cap_bytes: 5_000_000,
      found_bytes: 0,
    },
    ...overrides,
  };
}

const samplePatch = [
  "diff --git a/src/auth/middleware.ts b/src/auth/middleware.ts",
  "index 1111111..2222222 100644",
  "--- a/src/auth/middleware.ts",
  "+++ b/src/auth/middleware.ts",
  "@@ -41,3 +41,4 @@ export async function authMiddleware(req: Request) {",
  "   const authHeader = req.headers.get('authorization');",
  "-  if (!authHeader) return new Response('Unauthorized', { status: 401 });",
  "+  if (!authHeader?.startsWith('Bearer ')) {",
  "+    return jsonError('Missing bearer token', 401);",
  "+  }",
  "diff --git a/src/auth/session.ts b/src/auth/session.ts",
  "index 3333333..4444444 100644",
  "--- a/src/auth/session.ts",
  "+++ b/src/auth/session.ts",
  "@@ -10,2 +10,3 @@ export function loadSession() {",
  "   return store.get();",
  "+  // refreshed",
].join("\n");

describe("CheckpointTimelineDrawer", () => {
  it("renders session-grouped turns, per-repo policy toggle, file checklist, restore buttons, and undo strip", () => {
    const initialList: TurnCheckpointList = {
      key: "waylode",
      total: 3,
      truncated: false,
      has_more: false,
      next_offset: 3,
      entries: [
        makeTurn({ id: "t-1", label: "Refactor auth middleware", session_id: "a4f91c2e-1111" }),
        makeTurn({ id: "t-2", label: "Add retry backoff", session_id: "a4f91c2e-1111" }),
        makeTurn({
          id: "t-3",
          label: "Update session store",
          session_id: "7b20e19d-2222",
          created_at: Math.floor(Date.now() / 1000) - 90_000,
        }),
      ],
    };
    const initialPolicy: TurnCheckpointPolicyView = {
      default_enabled: false,
      repos: { "/Users/dev/waylode/.git": true },
      repo_common_dir: "/Users/dev/waylode/.git",
      repo_override: true,
      effective_enabled: true,
    };
    const initialDiff: TurnCheckpointDiff = {
      id: "t-1",
      against: "t-2",
      base_commit: "1111111",
      commit: "2222222",
      patch: samplePatch,
      truncated: false,
      redacted: false,
    };

    const { body } = render(CheckpointTimelineDrawer, {
      props: {
        open: true,
        repoPath: "/Users/dev/waylode",
        branchName: "main",
        onClose: vi.fn(),
        initialList,
        initialPolicy,
        initialDiff,
        initialLastRestore: {
          opSnapshotSeq: 14,
          opSnapshotRef: "refs/gitpulse/ops/14",
          branch: "main",
          mode: "files",
          fileCount: 1,
          label: "Refactor auth middleware",
        },
      },
    });

    expect(body).toContain("Checkpoint Timeline");
    expect(body).toContain("waylode · main");
    expect(body).toContain("Capture in this repository");
    expect(body).toContain("Global default: Off");
    expect(body).toContain("Session a4f91c2e");
    expect(body).toContain("Session 7b20e19d");
    expect(body).toContain("Refactor auth middleware");
    expect(body).toContain("Add retry backoff");
    expect(body).toContain("Update session store");
    expect(body).toContain("Restore selected (2)");
    expect(body).toContain("Restore full turn");
    expect(body).toContain("src/auth/middleware.ts");
    expect(body).toContain("src/auth/session.ts");
    expect(body).toContain("Snapshot #14 saved before last restore");
    expect(body).toContain("Undo restore");
  });

  it("renders nothing when closed", () => {
    const { body } = render(CheckpointTimelineDrawer, {
      props: {
        open: false,
        repoPath: "/Users/dev/waylode",
        onClose: vi.fn(),
      },
    });
    expect(body).not.toContain('data-testid="checkpoint-timeline-drawer"');
  });
});
