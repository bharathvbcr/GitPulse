// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { loadWork } from "./load";

// Adversarial: the Work view must treat a structured prs_error as a degraded
// github source on its own, the way it already treats runs_error. Today it
// only degrades because the Rust assembler happens to ALSO push a warning.

function fakeInvoke(answers: Record<string, unknown>) {
  return vi.fn(async (cmd: string) => {
    if (!(cmd in answers)) throw new Error(`unexpected command ${cmd}`);
    return answers[cmd];
  });
}

const GITHUB = {
  available: true,
  cli_present: true,
  host: "github.com",
  owner: "o",
  repo: "r",
  html_url: "",
  pull_requests: [],
  prs_truncated: false,
  prs_error: null as string | null,
  issues: [],
  issues_truncated: false,
  issues_error: null,
  workflow_runs: [],
  runs_error: null,
  runs_truncated: false,
  releases: [],
  releases_truncated: false,
  releases_error: null,
  error: null,
  warnings: [] as string[],
};

function answers(github: unknown) {
  return {
    cmd_work_snapshot: {
      tasks: { ok: true, value: { available: true, store_path: "", error: "", leases: [] }, error: null },
      worktrees: { ok: true, value: [], error: null },
      operations: { ok: true, value: { by_path: {}, failed: 0, first_error: null, total_candidates: 0, probed: 0, truncated: false }, error: null },
      bindings: { ok: true, value: { by_path: {}, failed: 0, first_error: null, total_worktrees: 0, looked_up: 0, truncated: false }, error: null },
      scopes: { ok: true, value: { items: [], total_task_ids: 0, requested: 0, truncated: false }, error: null },
      ledger: { ok: true, value: [], error: null },
      grants: { ok: true, value: { available: true, path: "", grants: [], error: "" }, error: null },
      collisions: {
        ok: true,
        value: {
          ok: true,
          error: "",
          overlapping_files: 0,
          worktrees_involved: 0,
          scanned_worktrees: 0,
          unscanned_worktrees: 0,
          failed_worktrees: 0,
          truncated: false,
          shared_worktree_files: 0,
          shared_worktrees: [],
          sessions_ok: true,
          sessions_error: "",
          items: [],
        },
        error: null,
      },
      truncation: {
        operations_truncated: false,
        operations_probed: 0,
        operations_total: 0,
        bindings_truncated: false,
        bindings_looked_up: 0,
        bindings_total: 0,
        titles_truncated: false,
        titles_loaded: 0,
        titles_total: 0,
        ledger_limit: 500,
      },
    },
    cmd_github_context: github,
  };
}

describe("Work view reads prs_error", () => {
  it("degrades the github source when only prs_error is set (no warning to lean on)", async () => {
    const p = await loadWork("/repo", {
      invoke: fakeInvoke(answers({ ...GITHUB, prs_error: "gh pr list: HTTP 403" })) as never,
    });
    expect(p.sources.github.ok).toBe(false);
    expect(p.sources.github.detail).toContain("403");
  });
});
