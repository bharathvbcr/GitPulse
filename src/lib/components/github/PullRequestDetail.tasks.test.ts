// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

describe("PullRequestDetail: a task from a failed check or the review threads", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

  it("offers both, from what the row already read", () => {
    expect(source).toContain('data-testid="pr-check-add-task"');
    expect(source).toContain('addToTasks({ kind: "check", check, logs: logReport ?? null })');
    // Not before its log was asked for: the task would be found again without one.
    // A check with no run on GitHub (a commit status) has no log to ask for.
    expect(source).toContain("disabled={addingTask || (!logReport && Boolean(check.check_run_id))}");
    expect(source).toContain('data-testid="pr-threads-add-task"');
    const add = source.slice(source.indexOf("async function addToTasks("), source.indexOf("async function loadThreads("));
    expect(add).toContain("if (!detail || addingTask) return;");
    expect(add).not.toContain("invoke");
  });
});
