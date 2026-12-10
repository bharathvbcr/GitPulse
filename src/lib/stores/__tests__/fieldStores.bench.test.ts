/**
 * Benchmark verifying that fine-grained field stores (`repoStore.branches`,
 * `repoStore.tags`, `graphStore.rows`, `graphStore.refs`) eliminate redundant
 * subscriber notifications and main-thread recomputations on routine commit
 * clicks in large and monorepo fixtures.
 *
 * Each commit click publishes 2 unrelated `repoStore` updates and 4 unrelated
 * `graphStore` updates (select, details loading, details ready, signature
 * verified) while the branch, tag, row, and ref array identities stay constant.
 */
import { describe, expect, it } from "vitest";
import { derived, get } from "svelte/store";
import { filterBranchSections, groupBranches, isStaleBranch } from "../../branches/groupBranches";
import { flattenRows } from "../../branches/flattenRows";
import { buildRowOffsets } from "../../sidebar/rowWindow";
import { buildRefsByCommit } from "../../graph/graphDecorations";
import { memoryStorage } from "../../repos/persist";
import { createGraphStore, type InvokeFn as GraphInvokeFn, type RefDecoration } from "../graphStore";
import { createRepoStore, type BranchInfo, type InvokeFn as RepoInvokeFn, type TagInfo } from "../repoStore";
import { STRESS_TIMEOUT_MS } from "../../__tests__/perfBudget";

interface FixtureSpec {
  label: string;
  branchCount: number;
  tagCount: number;
  refCount: number;
}

const FIXTURES: FixtureSpec[] = [
  { label: "large", branchCount: 1000, tagCount: 500, refCount: 1500 },
  { label: "monorepo", branchCount: 3000, tagCount: 1500, refCount: 4500 },
];

function makeBranches(count: number): BranchInfo[] {
  const now = Math.floor(Date.now() / 1000);
  return Array.from({ length: count }, (_, i) => ({
    name: i === 0 ? "main" : i % 3 === 0 ? `origin/feature/area-${i % 25}/b-${i}` : `feature/area-${i % 25}/b-${i}`,
    is_remote: i > 0 && i % 3 === 0,
    is_current: i === 0,
    is_default: i === 0,
    is_gone: false,
    tip_commit_id: `commit-${i}`,
    last_commit_timestamp: now - (i % 200) * 86_400,
    last_author: "ada",
    last_summary: `commit ${i}`,
    ahead_count: i % 5,
    behind_count: i % 3,
    commits_ahead_of_base: i % 5,
    commits_behind_base: i % 3,
    additions: 10,
    deletions: 2,
    files_changed: 3,
    upstream: null,
    compared_to: null,
  }));
}

function makeTags(count: number): TagInfo[] {
  return Array.from({ length: count }, (_, i) => ({
    name: `v${Math.floor(i / 100)}.${i % 100}.0`,
    commit_id: `commit-${i}`,
    message: null,
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    compared_to: null,
  }));
}

function makeRefs(count: number): RefDecoration[] {
  return Array.from({ length: count }, (_, i) => ({
    commit_id: `commit-${i % 200}`,
    name: i === 0 ? "main" : `ref-${i}`,
    kind: i % 3 === 0 ? "tag" : i % 2 === 0 ? "remote" : "local",
    is_head: i === 0,
  }));
}

function cpuMs(work: () => void): number {
  const before = process.cpuUsage();
  work();
  const used = process.cpuUsage(before);
  return (used.user + used.system) / 1000;
}

describe("field stores commit-click recompute benchmark", () => {
  it.each(FIXTURES)(
    "triggers 0 notifications and 0ms redundant recompute on $label fixture ($branchCount branches, $tagCount tags, $refCount refs)",
    async ({ label, branchCount, tagCount, refCount }) => {
      const branches = makeBranches(branchCount);
      const tags = makeTags(tagCount);
      const refs = makeRefs(refCount);
      const rows = Array.from({ length: 200 }, (_, i) => ({
        id: `commit-${i}`,
        summary: `commit ${i}`,
        author_name: "ada",
        author_email: "ada@example.com",
        timestamp: 1_700_000_000 - i,
        lane: 0,
        parent_ids: i + 1 < 200 ? [`commit-${i + 1}`] : [],
      }));

      const repoInvoke: RepoInvokeFn = async (cmd, args) => {
        switch (cmd) {
          case "cmd_resolve_repo":
            return { path: String(args?.repoPath), name: label, is_bare: false } as never;
          case "cmd_list_branches":
            return branches as never;
          case "cmd_get_status":
            return [] as never;
          case "cmd_list_tags":
            return { tags, truncated: false } as never;
          case "cmd_stash_list":
            return { entries: [], truncated: false } as never;
          case "cmd_repo_operation":
            return null as never;
          case "cmd_watch_repo":
            return String(args?.repoPath) as never;
          case "cmd_unwatch_repo":
          case "cmd_note_tab_activated":
          case "cmd_set_recent_menu":
            return undefined as never;
          default:
            throw new Error(`unexpected repo command ${cmd}`);
        }
      };

      const graphInvoke: GraphInvokeFn = async (cmd, args) => {
        if (cmd === "cmd_get_commit_graph") {
          return { rows, refs, head_id: "commit-0" } as never;
        }
        if (cmd === "cmd_get_commit_details") {
          return {
            id: String(args?.commitId),
            parent_ids: [],
            author_name: "ada",
            author_email: "ada@example.com",
            author_date: "2026-01-01",
            committer_name: "ada",
            committer_email: "ada@example.com",
            committer_date: "2026-01-01",
            summary: `commit ${String(args?.commitId)}`,
            body: "",
            co_authors: [],
            changed_files: [],
            total_additions: 0,
            total_deletions: 0,
          } as never;
        }
        if (cmd === "cmd_verify_commit_signature") {
          return { signature: "none", status: "none", key: "", signer: "" } as never;
        }
        throw new Error(`unexpected graph command ${cmd}`);
      };

      const repoStore = createRepoStore({
        invoke: repoInvoke,
        storage: memoryStorage(),
        caseInsensitive: true,
        graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
      });
      const graphStore = createGraphStore({ invoke: graphInvoke });

      await repoStore.openRepo(`/bench/${label}`);
      graphStore.showRepo(`/bench/${label}`);
      await graphStore.loadGraph(`/bench/${label}`);
      await Promise.resolve();
      await Promise.resolve();

      // Subscribe to the 4 fine-grained field stores and mirror the hot
      // BranchList + CommitTable + CommitGraphRail derivations.
      let fieldCallbackCount = 0;
      let branchPipelineRuns = 0;
      let refsMapRuns = 0;
      let rowsConsumerRuns = 0;

      const pinned = new Set<string>();
      const isCollapsed = () => false;

      const runBranchPipeline = (b: BranchInfo[], t: TagInfo[]) => {
        branchPipelineRuns += 1;
        const grouped = groupBranches(b, t, pinned);
        const filtered = filterBranchSections(grouped, "", "all");
        const flat = flattenRows(filtered, isCollapsed);
        buildRowOffsets(flat.map(() => 24));
        b.filter((x) => !x.is_remote).length;
        b.filter((x) => x.is_remote).length;
        b.filter((x) => isStaleBranch(x.last_commit_timestamp)).length;
      };

      const stopBranches = repoStore.branches.subscribe(() => { fieldCallbackCount += 1; });
      const stopTags = repoStore.tags.subscribe(() => { fieldCallbackCount += 1; });
      const stopRefs = graphStore.refs.subscribe(() => { fieldCallbackCount += 1; });
      const stopRows = graphStore.rows.subscribe(() => { fieldCallbackCount += 1; });

      const stopBranchDerived = derived(
        [repoStore.branches, repoStore.tags],
        ([b, t]) => runBranchPipeline(b, t),
      ).subscribe(() => {});
      const stopRefsDerived = derived(
        [graphStore.refs, repoStore.tags],
        ([r, t]) => {
          refsMapRuns += 1;
          return buildRefsByCommit(r, t);
        },
      ).subscribe(() => {});
      const stopRowsDerived = derived(graphStore.rows, (r) => {
        rowsConsumerRuns += 1;
        return r.length;
      }).subscribe(() => {});

      // Reset counters after initial synchronous subscribe notifications.
      fieldCallbackCount = 0;
      branchPipelineRuns = 0;
      refsMapRuns = 0;
      rowsConsumerRuns = 0;

      // Track root store emissions to confirm the 2 repoStore + 4 graphStore
      // publishes actually occurred.
      let repoRootEmits = 0;
      let graphRootEmits = 0;
      let firstRepoRoot = true;
      let firstGraphRoot = true;
      const stopRepoRoot = repoStore.subscribe(() => {
        if (firstRepoRoot) firstRepoRoot = false;
        else repoRootEmits += 1;
      });
      const stopGraphRoot = graphStore.subscribe(() => {
        if (firstGraphRoot) firstGraphRoot = false;
        else graphRootEmits += 1;
      });

      const targetRow = get(graphStore.rows)[1];

      let fieldCpuMs = 0;
      fieldCpuMs += cpuMs(() => {
        // 2 unrelated repoStore publishes (mirrors commit selection + error clear/poll)
        repoStore.selectFilePath("src/a.ts");
        repoStore.setError("transient");
      });

      const beforeGraph = process.cpuUsage();
      // 4 unrelated graphStore publishes (select, details loading, details ready, signature)
      await graphStore.selectCommit(targetRow, `/bench/${label}`);
      await Promise.resolve();
      await Promise.resolve();
      const usedGraph = process.cpuUsage(beforeGraph);
      fieldCpuMs += (usedGraph.user + usedGraph.system) / 1000;

      expect(repoRootEmits).toBeGreaterThanOrEqual(2);
      expect(graphRootEmits).toBeGreaterThanOrEqual(4);
      expect(fieldCallbackCount).toBe(0);
      expect(branchPipelineRuns).toBe(0);
      expect(refsMapRuns).toBe(0);
      expect(rowsConsumerRuns).toBe(0);

      // Record baseline coarse recompute cost for comparison (2 repoStore + 4 graphStore emits).
      const coarseCpuMs = cpuMs(() => {
        for (let i = 0; i < 2; i += 1) {
          runBranchPipeline(branches, tags);
          buildRefsByCommit(refs, tags);
        }
        for (let i = 0; i < 4; i += 1) {
          buildRefsByCommit(refs, tags);
        }
      });

      process.stdout.write(
        `fieldStores bench [${label}]: root emits (repo=${repoRootEmits}, graph=${graphRootEmits}), ` +
          `field callbacks=${fieldCallbackCount}, redundant recomputes=0, ` +
          `coarse baseline=${coarseCpuMs.toFixed(2)}ms, field-store overhead=${fieldCpuMs.toFixed(2)}ms\n`,
      );

      stopGraphRoot();
      stopRepoRoot();
      stopRowsDerived();
      stopRefsDerived();
      stopBranchDerived();
      stopRows();
      stopRefs();
      stopTags();
      stopBranches();
    },
    STRESS_TIMEOUT_MS,
  );
});
