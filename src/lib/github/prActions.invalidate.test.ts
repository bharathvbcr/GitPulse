import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
const confirmed = vi.hoisted(() => ({ value: true }));
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../stores/modalStore", () => ({ askConfirm: async () => confirmed.value }));
vi.mock("../stores/harnessStore", () => ({
  harnessStore: { recordVerdict: () => {}, recordAction: () => {} },
  verdictLabel: () => "",
}));

import { invalidateGitHubContext, invalidateOnReturn, readGitHubContext } from "../ipc/githubContext";
import { confirmAndRunPrAction } from "./prActions";
import { prDetailCache } from "./prDetailCache";

const context = { available: true, owner: "o", repo: "r", workflow_runs: [], releases: [] };
const contextReads = () => invoke.mock.calls.filter(([command]) => command === "cmd_github_context").length;
const merge = { kind: "merge", number: 7, method: "squash", delete_branch: false, head_oid: "c".repeat(40) } as const;

beforeEach(() => {
  invoke.mockReset();
  invalidateGitHubContext();
  prDetailCache.clear();
  confirmed.value = true;
  invoke.mockImplementation(async (command: string) => {
    if (command === "cmd_github_context") return context;
    if (command === "cmd_github_pr_action") return { output: "merged", policy: null };
    throw new Error(`unexpected ${command}`);
  });
});

describe("a pull-request action invalidates the shared GitHub context", () => {
  it("a read taken before a merge is not served after it, for any consumer", async () => {
    await readGitHubContext("/repo");
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(1);
    await confirmAndRunPrAction("/repo", merge, "o/r", {});
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
  });

  it("a refused or failed action invalidates too, since it may have been applied in part", async () => {
    await readGitHubContext("/repo");
    invoke.mockImplementation(async (command: string) => {
      if (command === "cmd_github_pr_action") throw new Error("merge conflict");
      return context;
    });
    await expect(confirmAndRunPrAction("/repo", merge, "o/r", {})).rejects.toThrow("merge conflict");
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
  });

  it("an action the person cancelled changes nothing", async () => {
    await readGitHubContext("/repo");
    confirmed.value = false;
    await expect(confirmAndRunPrAction("/repo", merge, "o/r", {})).resolves.toBeNull();
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(1);
  });

  it("only that repository's read is dropped", async () => {
    await readGitHubContext("/repo");
    await readGitHubContext("/other");
    await confirmAndRunPrAction("/repo", merge, "o/r", {});
    await readGitHubContext("/other");
    expect(contextReads()).toBe(2);
  });

  it("invalidates the shared PullRequestDetail cache for reviewed or merged PRs", async () => {
    const sampleDetail = {
      number: 7,
      title: "PR #7",
      state: "OPEN",
      url: "https://github.com/o/r/pull/7",
      is_draft: false,
      author: "octocat",
      head_ref: "feat/7",
      base_ref: "main",
      head_oid: "c".repeat(40),
      body: "Body",
      body_truncated: false,
      additions: 10,
      deletions: 2,
      changed_files: 1,
      mergeable: "MERGEABLE",
      merge_state: "CLEAN",
      review_decision: "",
      ci_status: "success",
    };
    prDetailCache.set("/repo", 7, "2026-12-01T00:00:00Z", sampleDetail);
    prDetailCache.set("/repo", 8, "2026-12-01T00:00:00Z", { ...sampleDetail, number: 8 });
    await confirmAndRunPrAction("/repo", { kind: "review", number: 7, verdict: "approve", body: "LGTM" }, "o/r", {});
    expect(prDetailCache.get("/repo", 7, "2026-12-01T00:00:00Z")).toBeUndefined();
    expect(prDetailCache.get("/repo", 8, "2026-12-01T00:00:00Z")?.number).toBe(8);

    prDetailCache.set("/repo", 7, "2026-12-01T00:05:00Z", sampleDetail);
    await confirmAndRunPrAction("/repo", merge, "o/r", {});
    expect(prDetailCache.get("/repo", 7, "2026-12-01T00:05:00Z")).toBeUndefined();
  });
});

describe("a sign-in, sign-out or token change", () => {
  it("is picked up when the person returns to the window, because that is the only signal", async () => {
    const target = new EventTarget();
    const stop = invalidateOnReturn(target);
    await readGitHubContext("/repo");
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(1);
    target.dispatchEvent(new Event("focus")); // `gh auth login` ran in a terminal; the window is back
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
    stop();
    await readGitHubContext("/repo");
    target.dispatchEvent(new Event("focus"));
    await readGitHubContext("/repo");
    expect(contextReads()).toBe(2);
  });
});
