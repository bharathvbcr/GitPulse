import { beforeEach, describe, expect, it, vi } from "vitest";
import { writable } from "svelte/store";
import type { PullRequestDetail, PullRequestDiff } from "../../github/types";

const invokeSpy = vi.hoisted(() => vi.fn());
vi.mock("../../ipc/invoke", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../../ipc/invoke")>()),
  invoke: (...args: unknown[]) => invokeSpy(...args),
}));

import { createRepoStore, type InvokeFn } from "../repoStore";
import { memoryStorage } from "../../repos/persist";
import { invalidateGitHubContext, readGitHubContext } from "../../ipc/githubContext";
import {
  invalidatePrCache,
  peekPullRequestDetail,
  peekPullRequestDiff,
  readPullRequestDetail,
  readPullRequestDiff,
} from "../../ipc/githubPrCache";

const cleanContext = { available: true, owner: "o", repo: "r", workflow_runs: [], releases: [] };
const sampleDetail: PullRequestDetail = {
  number: 7,
  title: "PR #7",
  state: "OPEN",
  url: "https://github.com/o/r/pull/7",
  is_draft: false,
  author: "alice",
  head_ref: "feat",
  base_ref: "main",
  head_oid: "a".repeat(40),
  body: "Body",
  body_truncated: false,
  additions: 1,
  deletions: 0,
  changed_files: 1,
  mergeable: "MERGEABLE",
  merge_state: "CLEAN",
  review_decision: "",
  ci_status: "success",
};
const sampleDiff: PullRequestDiff = {
  number: 7,
  patch: "diff --git a/a.ts b/a.ts\n+hi\n",
  truncated: false,
  total_bytes: 28,
};

let failRemoteCmd: string | null = null;

const storeInvoke: InvokeFn = async (cmd, args) => {
  const path = String(args?.repoPath ?? "");
  if (failRemoteCmd === cmd) throw new Error(`${cmd} failed`);
  switch (cmd) {
    case "cmd_resolve_repo":
      return { path, name: path.split("/").pop(), is_bare: false, common_dir: `${path}/.git` } as never;
    case "cmd_list_tags":
      return { tags: [], truncated: false } as never;
    case "cmd_stash_list":
      return { entries: [], truncated: false } as never;
    case "cmd_get_status":
    case "cmd_list_branches":
      return [] as never;
    case "cmd_watch_repo":
      return path as never;
    case "cmd_fetch":
    case "cmd_pull":
    case "cmd_push":
      return { output: "ok", policy: null } as never;
    default:
      return undefined as never;
  }
};

function makeStore() {
  return createRepoStore({
    invoke: storeInvoke,
    storage: memoryStorage(),
    caseInsensitive: false,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: {
      subscribe: writable({ searchQuery: "", selectedBranch: null }).subscribe,
      setSearch: () => {},
      selectBranch: () => {},
      clear: () => {},
    },
    terminals: { countFor: () => 0, hostedFor: () => 0 },
  });
}

async function seedCaches(repoPath: string) {
  await readGitHubContext(repoPath);
  await readPullRequestDetail(repoPath, 7);
  await readPullRequestDiff(repoPath, 7, sampleDetail.head_oid);
}

beforeEach(() => {
  failRemoteCmd = null;
  invalidateGitHubContext();
  invalidatePrCache();
  invokeSpy.mockReset();
  invokeSpy.mockImplementation(async (cmd: string) => {
    if (cmd === "cmd_github_context") return cleanContext;
    if (cmd === "cmd_github_pr_view") return sampleDetail;
    if (cmd === "cmd_github_pr_diff") return sampleDiff;
    throw new Error(`unexpected ${cmd}`);
  });
});

describe("repoStore remote mutations invalidate GitHub caches for the target repository only", () => {
  it.each([
    ["fetch", (store: ReturnType<typeof makeStore>) => store.fetch("origin")],
    ["pull", (store: ReturnType<typeof makeStore>) => store.pull("origin", "main")],
    ["push", (store: ReturnType<typeof makeStore>) => store.push("origin", "main")],
  ])("%s invalidates context and PR caches for the target repo without touching others", async (_name, runOp) => {
    const store = makeStore();
    await store.openRepo("/repo-a");
    await seedCaches("/repo-a");
    await seedCaches("/repo-b");

    const contextReadsBefore = invokeSpy.mock.calls.filter(([c]) => c === "cmd_github_context").length;
    expect(contextReadsBefore).toBe(2);

    const outcome = await runOp(store);
    expect(outcome.ok).toBe(true);

    // Target repo PR caches are cleared; other repo remains intact
    expect(peekPullRequestDetail("/repo-a", 7)).toBeNull();
    expect(peekPullRequestDiff("/repo-a", 7, sampleDetail.head_oid)).toBeNull();
    expect(peekPullRequestDetail("/repo-b", 7)).not.toBeNull();
    expect(peekPullRequestDiff("/repo-b", 7, sampleDetail.head_oid)).not.toBeNull();

    // Target repo GitHub context refetches; other repo stays cached
    await readGitHubContext("/repo-b");
    expect(invokeSpy.mock.calls.filter(([c]) => c === "cmd_github_context")).toHaveLength(2);
    await readGitHubContext("/repo-a");
    expect(invokeSpy.mock.calls.filter(([c]) => c === "cmd_github_context")).toHaveLength(3);
  });

  it("does not invalidate caches when cmd_push fails", async () => {
    const store = makeStore();
    await store.openRepo("/repo-a");
    await seedCaches("/repo-a");

    failRemoteCmd = "cmd_push";
    const outcome = await store.push("origin", "main");
    expect(outcome.ok).toBe(false);

    expect(peekPullRequestDetail("/repo-a", 7)).not.toBeNull();
    expect(peekPullRequestDiff("/repo-a", 7, sampleDetail.head_oid)).not.toBeNull();
    await readGitHubContext("/repo-a");
    expect(invokeSpy.mock.calls.filter(([c]) => c === "cmd_github_context")).toHaveLength(1);
  });
});
