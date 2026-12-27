// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** One delegation as the host sends it, for tests. */
import type { Delegation, DelegationOutcome } from "./delegation";

export function delegation(extra: Partial<Delegation> = {}): Delegation {
  return {
    id: "d1",
    parent_key: "p",
    child_key: "c1",
    session_id: "s-c1",
    title: "Write the tests",
    role: "general",
    backend: "codex",
    launcher_id: null,
    model: null,
    mode: "ask",
    status: "working",
    task: "Write tests for the parser",
    repo_root: "/repo",
    worktree: "/repo-mavi-tests",
    branch: "mavi/tests",
    base_oid: null,
    conversation_id: null,
    result: null,
    result_truncated: false,
    error: null,
    delivery: "none",
    created_at_ms: 100,
    started_at_ms: 110,
    finished_at_ms: null,
    turns: 1,
    review_of: null,
    review: null,
    scope: null,
    outcome: null,
    record: null,
    ...extra,
  };
}

export function outcome(extra: Partial<DelegationOutcome> = {}): DelegationOutcome {
  return {
    head_oid: "a".repeat(40),
    commits: 1,
    files: ["src/a.ts"],
    files_truncated: false,
    uncommitted: 0,
    impact_available: true,
    impact_reason: null,
    impacted: 3,
    affected_tests: ["src/a.test.ts"],
    run_full_suite: false,
    ...extra,
  };
}
