// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CheckRunLogsReport, PullRequestReviewThread } from "../github/types";
import { UNTRUSTED_GITHUB_BEGIN, UNTRUSTED_GITHUB_END, utf8Length } from "../github/untrustedText";
import type { TaskCard, TaskDraft } from "./client";

const store = vi.hoisted(() => ({ tasks: [] as unknown[], writes: [] as Record<string, unknown>[], readFails: false }));
vi.mock("./client", async (original) => ({
  ...(await original<typeof import("./client")>()),
  registerRepository: vi.fn(async () => ({ id: "repo-1" })),
  listTasks: vi.fn(async () => {
    if (store.readFails) throw new Error("store is locked");
    return { items: store.tasks, total: store.tasks.length, shown: store.tasks.length, has_more: false, next_cursor: null };
  }),
  putTask: vi.fn(async (input: Record<string, unknown>) => {
    store.writes.push(input);
    store.tasks.push(input);
    return input;
  }),
}));

import { addPullRequestTask, pullRequestTaskDraft, pullRequestTaskTitle, type PullRequestTaskSubject } from "./githubTask";

const pr = { number: 7, title: "Search", url: "https://github.com/acme/app/pull/7", headRef: "feat/search", headOid: "c".repeat(40) };
const logs = (over: Partial<CheckRunLogsReport> = {}): CheckRunLogsReport => ({
  available: true, check_run_id: 11, head_oid: pr.headOid, cached: false,
  failed_steps: [{ name: "Run tests", error_lines: ["assertion failed: left == right"] }],
  log_tail: "running 3 tests\nassertion failed", truncated: false, total_bytes: 40, error: null, ...over,
});
const check = (id: number | null = 11, report: CheckRunLogsReport | null = logs()): PullRequestTaskSubject =>
  ({ kind: "check", check: { name: "build", workflow_name: "CI", check_run_id: id }, logs: report });
const thread = (id: string, body: string, resolved = false): PullRequestReviewThread => ({
  id, path: "src/search.ts", line: 9, original_line: 9, start_line: 4, diff_side: "RIGHT", is_resolved: resolved, is_outdated: false, resolved_by: "", diff_hunk: "",
  comments: [{ id: `${id}-c`, author: "grace", body, body_truncated: false, path: "src/search.ts", line: 9, created_at: "", url: "" }],
  comments_truncated: false,
});
const threads = (...items: PullRequestReviewThread[]): PullRequestTaskSubject => ({ kind: "threads", threads: items, truncated: false });

beforeEach(() => {
  store.tasks = [];
  store.writes = [];
  store.readFails = false;
});

describe("a task from a failed check", () => {
  it("names the check and carries its failure inside the frame", () => {
    const draft = pullRequestTaskDraft(pr, check(), "repo-1");
    expect(draft.title).toBe("[PR #7] Fix the failing check CI / build");
    expect(draft.status).toBe("backlog");
    expect(draft.labels).toEqual(["github-pr", "pr-7", "ci-failure", "check-run-11"]);
    const inside = draft.description.slice(draft.description.indexOf(UNTRUSTED_GITHUB_BEGIN), draft.description.indexOf(UNTRUSTED_GITHUB_END));
    expect(inside).toContain("Step failed: Run tests\nassertion failed: left == right");
    expect(inside).toContain("End of the job log:\nrunning 3 tests");
  });

  it("stays inside the store's limits and says when there was no log", () => {
    const draft = pullRequestTaskDraft(pr, check(11, logs({ log_tail: "é".repeat(200_000) })), "repo-1");
    expect(utf8Length(draft.description)).toBeLessThan(65_536);
    expect(draft.description).toContain("Step failed: Run tests");
    expect(pullRequestTaskDraft(pr, check(11, null), "repo-1").description).toContain("couldn't be read here");
    const long: PullRequestTaskSubject = { kind: "check", check: { name: "n".repeat(900), workflow_name: "w".repeat(900), check_run_id: 1 }, logs: null };
    expect(pullRequestTaskTitle(pr, long).length).toBeLessThanOrEqual(300);
  });

  it("is written once per failure, also after a rename, and again for a later failure once done", async () => {
    expect((await addPullRequestTask("/repo", pr, check())).created).toBe(true);
    expect((await addPullRequestTask("/repo", pr, check())).created).toBe(false);
    const saved = store.tasks[0] as TaskCard;
    saved.title = "Something else";
    saved.status = "done";
    expect((await addPullRequestTask("/repo", pr, check())).created).toBe(false);
    expect((await addPullRequestTask("/repo", pr, check(12))).created).toBe(true);
    // The same check failing again on the next push: the open task is that work.
    expect((await addPullRequestTask("/repo", pr, check(13))).created).toBe(false);
    expect((await addPullRequestTask("/repo", { ...pr, number: 8 }, check(13))).created).toBe(true);
    expect(store.writes).toHaveLength(3);
  });

  it("writes nothing when the board can't be read", async () => {
    store.readFails = true;
    await expect(addPullRequestTask("/repo", pr, check())).rejects.toThrow("store is locked");
    expect(store.writes).toHaveLength(0);
  });
});

describe("a task from the review threads", () => {
  it("lists the open threads only, with where they are and who wrote them", () => {
    const draft = pullRequestTaskDraft(pr, threads(thread("a", "Bound this query."), thread("b", "Already done.", true)), "repo-1") as TaskDraft;
    expect(draft.description).toContain("1. src/search.ts:4-9\ngrace: Bound this query.");
    expect(draft.description).not.toContain("Already done.");
    expect(draft.labels).toContain("review-threads");
  });

  it("is written once while its task is unfinished", async () => {
    const subject = threads(thread("a", "Bound this query."));
    expect((await addPullRequestTask("/repo", pr, subject)).created).toBe(true);
    expect((await addPullRequestTask("/repo", pr, subject)).created).toBe(false);
    expect((await addPullRequestTask("/repo", pr, check())).created).toBe(true);
    (store.tasks[0] as TaskCard).status = "done";
    expect((await addPullRequestTask("/repo", pr, subject)).created).toBe(true);
  });
});
