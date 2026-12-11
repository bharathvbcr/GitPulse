import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import WorkCollisionTriage from "./WorkCollisionTriage.svelte";
import type { CollisionRisk } from "../insights/types";

function sampleCollisions(): CollisionRisk {
  return {
    ok: true,
    error: "",
    overlapping_files: 4,
    worktrees_involved: 2,
    scanned_worktrees: 2,
    unscanned_worktrees: 0,
    failed_worktrees: 0,
    truncated: false,
    shared_worktree_files: 0,
    shared_worktrees: [],
    sessions_ok: true,
    sessions_error: "",
    file_claims: [
      {
        source: "declared",
        run_id: "run-42",
        path: "src/auth.rs",
        worktree: "/repo/wt-a",
        ts_ms: 1700000000000,
      },
    ],
    items: [
      {
        path: "src/auth.rs",
        worktrees: [
          { path: "/repo/wt-a", branch: "feat/auth", agent_kind: "claude" },
          { path: "/repo/wt-b", branch: "fix/session", agent_kind: "codex" },
        ],
        entity: {
          path: "src/auth.rs",
          kind: "shared_symbol",
          reason: "both worktrees edit validate_token",
          shared_symbols: ["validate_token"],
        },
      },
      {
        path: "src/router.rs",
        worktrees: [
          { path: "/repo/wt-a", branch: "feat/auth", agent_kind: "claude" },
          { path: "/repo/wt-b", branch: "fix/session", agent_kind: "codex" },
        ],
        entity: {
          path: "src/router.rs",
          kind: "contended_line",
          reason: "edits touch lines 42-48",
          shared_symbols: [],
          contended_lines: [[42, 48]],
        },
      },
      {
        path: "src/config.ts",
        worktrees: [
          { path: "/repo/wt-a", branch: "feat/auth", agent_kind: "claude" },
          { path: "/repo/wt-b", branch: "fix/session", agent_kind: "codex" },
        ],
        entity: {
          path: "src/config.ts",
          kind: "duplicate_edit",
          reason: "both parties applied the same edit",
          shared_symbols: [],
        },
      },
      {
        path: "src/helpers.ts",
        worktrees: [
          { path: "/repo/wt-a", branch: "feat/auth", agent_kind: "claude" },
          { path: "/repo/wt-b", branch: "fix/session", agent_kind: "codex" },
        ],
        entity: {
          path: "src/helpers.ts",
          kind: "disjoint_symbols",
          reason: "distinct symbols modified",
          shared_symbols: [],
        },
      },
    ],
  };
}

describe("WorkCollisionTriage", () => {
  it("renders per-item verdict badges, details, file claims, and triage actions", () => {
    const { body } = render(WorkCollisionTriage, {
      props: {
        repoPath: "/repo",
        collisions: sampleCollisions(),
        onOpenDiff: () => {},
        onFocusWorktree: () => {},
      },
    });

    expect(body).toContain('data-testid="collision-triage-card"');
    expect(body).toContain("4 files overlapping across 2 worktrees");

    // Verdict badges and details across all four kinds
    expect(body).toContain("Shared symbol");
    expect(body).toContain("validate_token");
    expect(body).toContain("Contended line");
    expect(body).toContain("Lines 42-48");
    expect(body).toContain("Duplicate edit");
    expect(body).toContain("Identical hunk fingerprint");
    expect(body).toContain("Disjoint symbols");
    expect(body).toContain("Distinct symbols");

    // Active file_claims owner tag
    expect(body).toContain('data-testid="collision-claim-tag"');
    expect(body).toContain("Claimed by claude");

    // Inline triage actions
    expect(body).toContain('data-testid="collision-open-diff"');
    expect(body).toContain("Open diff");
    expect(body).toContain('data-testid="collision-focus-worktree"');
    expect(body).toContain("Focus worktree");
  });

  it("surfaces incomplete scan metadata when worktrees are unscanned or truncated", () => {
    const partial = sampleCollisions();
    partial.unscanned_worktrees = 1;
    partial.failed_worktrees = 1;
    partial.truncated = true;
    const { body } = render(WorkCollisionTriage, {
      props: {
        repoPath: "/repo",
        collisions: partial,
        onOpenDiff: () => {},
        onFocusWorktree: () => {},
      },
    });

    expect(body).toContain("2 scanned · 1 failed · 1 unscanned · results truncated");
  });
});
