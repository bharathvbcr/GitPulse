import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { compileModule } from "svelte/compiler";
import { afterAll, describe, expect, it } from "vitest";

/**
 * Verifies component-level `$derived` selector isolation under Svelte 5's real
 * client reactivity runtime (Vitest resolves the server build where `$derived`
 * is plain and `$effect` is a no-op).
 *
 * Mirrors `src/lib/runtime/recomputeWhileActive.reactivity.test.ts`: compiles a
 * `.svelte.js` module with `{ generate: "client" }` and runs it with browser
 * export conditions against the real `groupBranches`, `filterBranchSections`,
 * `flattenRows`, `buildRowOffsets`, `isStaleBranch`, and `buildRefsByCommit`
 * functions on large (1000 branches / 500 tags / 1500 refs) and monorepo
 * (3000 branches / 1500 tags / 4500 refs) fixtures.
 */
const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..", "..", "..");
const scratch = join(ROOT, "tmp");
mkdirSync(scratch, { recursive: true });
const work = mkdtempSync(join(scratch, "selector-isolation-"));
afterAll(() => rmSync(work, { recursive: true, force: true }));

function runClientModule<T>(name: string, source: string): T {
  const compiled = compileModule(source, { generate: "client", filename: `${name}.svelte.js` });
  const file = join(work, `${name}.mjs`);
  writeFileSync(file, compiled.js.code);
  const out = execFileSync("bun", ["--conditions=browser", file], {
    cwd: ROOT,
    encoding: "utf8",
    timeout: 60_000,
  });
  return JSON.parse(out.trim().split("\n").at(-1) ?? "{}") as T;
}

const FIXTURES_PRELUDE = `
import { writable, fromStore } from "svelte/store";
import { flushSync } from "svelte";
import {
  groupBranches,
  filterBranchSections,
  isStaleBranch,
} from "../../src/lib/branches/groupBranches";
import { flattenRows } from "../../src/lib/branches/flattenRows";
import { buildRowOffsets } from "../../src/lib/sidebar/rowWindow";
import { buildRefsByCommit } from "../../src/lib/graph/graphDecorations";

const NONE = Object.freeze([]);

function makeFixture(branchCount, tagCount, refCount, statusCount) {
  const now = Math.floor(Date.now() / 1000);
  const staleTs = now - 120 * 24 * 60 * 60;
  const freshTs = now - 3600;
  const branches = Array.from({ length: branchCount }, (_, i) => {
    const isRemote = i % 3 === 0;
    const prefix = isRemote ? "origin/" : "";
    const group = i % 5 === 0 ? "feat" : i % 5 === 1 ? "fix" : i % 5 === 2 ? "chore" : i % 5 === 3 ? "release" : "dev";
    return {
      name: i === 0 ? "main" : \`\${prefix}\${group}/item-\${i}\`,
      is_head: i === 0,
      is_default: i === 0,
      is_remote: isRemote,
      remote_name: isRemote ? "origin" : null,
      upstream: isRemote ? null : \`origin/\${group}/item-\${i}\`,
      ahead: i % 4,
      behind: i % 3,
      last_commit_timestamp: i % 4 === 0 ? staleTs : freshTs,
      tip_commit_id: \`commit-\${String(i).padStart(6, "0")}\`,
    };
  });
  const tags = Array.from({ length: tagCount }, (_, i) => ({
    name: \`v\${Math.floor(i / 100)}.\${Math.floor((i % 100) / 10)}.\${i % 10}\`,
    commit_id: \`commit-\${String(i).padStart(6, "0")}\`,
    timestamp: freshTs - i * 60,
    message: null,
    commits_ahead_of_base: i % 5,
    compared_to: "main",
  }));
  const refs = Array.from({ length: refCount }, (_, i) => ({
    commit_id: \`commit-\${String(i % Math.max(1, branchCount)).padStart(6, "0")}\`,
    name: i < tagCount ? tags[i].name : \`ref-\${i}\`,
    kind: i < tagCount ? "tag" : i % 3 === 0 ? "remote" : "local",
    is_head: i === 0,
  }));
  const statuses = Array.from({ length: statusCount }, (_, i) => ({
    path: \`src/file-\${i}.ts\`,
    additions: i % 10,
    deletions: i % 5,
  }));
  return { branches, tags, refs, statuses };
}

function makeStores(fixture) {
  const repoStore = writable({
    branches: fixture.branches,
    tags: fixture.tags,
    statuses: fixture.statuses,
    selectedCommitId: null,
    error: null,
  });
  const graphStore = writable({
    refs: fixture.refs,
    selectedCommit: null,
    selectedCommitDetailsStatus: "idle",
    selectedCommitDetails: null,
  });
  return {
    repoStore,
    graphStore,
    repo: fromStore(repoStore),
    graph: fromStore(graphStore),
    // Matches a single commit click: 2 unrelated repoStore publishes + 4 unrelated graphStore publishes
    simulateCommitClick(commitId) {
      repoStore.update((s) => ({ ...s, error: null }));
      flushSync();
      repoStore.update((s) => ({ ...s, selectedCommitId: commitId }));
      flushSync();
      graphStore.update((s) => ({ ...s, selectedCommit: { id: commitId } }));
      flushSync();
      graphStore.update((s) => ({ ...s, selectedCommitDetailsStatus: "loading" }));
      flushSync();
      graphStore.update((s) => ({
        ...s,
        selectedCommitDetailsStatus: "ready",
        selectedCommitDetails: { id: commitId, signature_check: null },
      }));
      flushSync();
      graphStore.update((s) => ({
        ...s,
        selectedCommitDetails: { id: commitId, signature_check: { status: "good" } },
      }));
      flushSync();
    },
  };
}
`;

interface RunMetrics {
  counts: {
    groupBranches: number;
    filterBranchSections: number;
    flattenRows: number;
    buildRowOffsets: number;
    branchCounts: number;
    workStats: number;
    tableRefs: number;
    railRefs: number;
  };
  redundantMs: number;
}

interface BenchmarkResult {
  large: { unisolated: RunMetrics; isolated: RunMetrics };
  monorepo: { unisolated: RunMetrics; isolated: RunMetrics };
}

describe("store selector isolation under Svelte 5 client reactivity", () => {
  it("eliminates all redundant branch-tree, offset, count, and ref-map recomputations on commit clicks for large and monorepo fixtures", () => {
    const result = runClientModule<BenchmarkResult>(
      "selector-benchmark",
      `${FIXTURES_PRELUDE}
      function runScenario(fixture, isolated) {
        const { repo, graph, simulateCommitClick } = makeStores(fixture);
        const counts = {
          groupBranches: 0,
          filterBranchSections: 0,
          flattenRows: 0,
          buildRowOffsets: 0,
          branchCounts: 0,
          workStats: 0,
          tableRefs: 0,
          railRefs: 0,
        };
        const pinnedNames = new Set();
        const isCollapsed = (_id, kind) => kind === "remote" || kind === "tags";
        let sink = 0;

        const stop = $effect.root(() => {
          if (isolated) {
            const branchInfos = $derived(repo.current.branches);
            const tagInfos = $derived(repo.current.tags);
            const fileStatuses = $derived(repo.current.statuses);
            const graphRefs = $derived(graph.current.refs);
            const repoTags = $derived(repo.current.tags);

            const workAdd = $derived.by(() => {
              counts.workStats += 1;
              return fileStatuses.reduce((n, s) => n + (s.additions || 0), 0);
            });
            const groupedSections = $derived.by(() => {
              counts.groupBranches += 1;
              return groupBranches(branchInfos, tagInfos, pinnedNames);
            });
            const filteredSections = $derived.by(() => {
              counts.filterBranchSections += 1;
              return filterBranchSections(groupedSections, "", "all");
            });
            const allRows = $derived.by(() => {
              counts.flattenRows += 1;
              return flattenRows(filteredSections, isCollapsed);
            });
            const rowOffsets = $derived.by(() => {
              counts.buildRowOffsets += 1;
              return buildRowOffsets(allRows.map(() => 28));
            });
            const localCount = $derived.by(() => {
              counts.branchCounts += 1;
              return branchInfos.filter((b) => !b.is_remote).length;
            });
            const staleCount = $derived.by(() => {
              counts.branchCounts += 1;
              return branchInfos.filter((b) => isStaleBranch(b.last_commit_timestamp)).length;
            });
            const tableRefsByCommit = $derived.by(() => {
              counts.tableRefs += 1;
              return buildRefsByCommit(graphRefs, repoTags);
            });
            const railRefsByCommit = $derived.by(() => {
              counts.railRefs += 1;
              return buildRefsByCommit(graphRefs, repoTags);
            });
            $effect(() => {
              sink += workAdd + rowOffsets.length + localCount + staleCount + tableRefsByCommit.size + railRefsByCommit.size;
            });
          } else {
            const workAdd = $derived.by(() => {
              counts.workStats += 1;
              return repo.current.statuses.reduce((n, s) => n + (s.additions || 0), 0);
            });
            const groupedSections = $derived.by(() => {
              counts.groupBranches += 1;
              return groupBranches(repo.current.branches, repo.current.tags, pinnedNames);
            });
            const filteredSections = $derived.by(() => {
              counts.filterBranchSections += 1;
              return filterBranchSections(groupedSections, "", "all");
            });
            const allRows = $derived.by(() => {
              counts.flattenRows += 1;
              return flattenRows(filteredSections, isCollapsed);
            });
            const rowOffsets = $derived.by(() => {
              counts.buildRowOffsets += 1;
              return buildRowOffsets(allRows.map(() => 28));
            });
            const localCount = $derived.by(() => {
              counts.branchCounts += 1;
              return repo.current.branches.filter((b) => !b.is_remote).length;
            });
            const staleCount = $derived.by(() => {
              counts.branchCounts += 1;
              return repo.current.branches.filter((b) => isStaleBranch(b.last_commit_timestamp)).length;
            });
            const tableRefsByCommit = $derived.by(() => {
              counts.tableRefs += 1;
              return buildRefsByCommit(graph.current.refs, repo.current.tags);
            });
            const railRefsByCommit = $derived.by(() => {
              counts.railRefs += 1;
              return buildRefsByCommit(graph.current.refs, repo.current.tags);
            });
            $effect(() => {
              sink += workAdd + rowOffsets.length + localCount + staleCount + tableRefsByCommit.size + railRefsByCommit.size;
            });
          }
        });

        // Initial mount run
        flushSync();
        const afterMount = { ...counts };

        const t0 = performance.now();
        simulateCommitClick("commit-000042");
        const redundantMs = performance.now() - t0;

        const delta = {};
        for (const k of Object.keys(counts)) {
          delta[k] = counts[k] - afterMount[k];
        }
        stop();
        return { counts: delta, redundantMs, sink };
      }

      const largeFixture = makeFixture(1000, 500, 1500, 100);
      const monorepoFixture = makeFixture(3000, 1500, 4500, 200);
      const large = {
        unisolated: runScenario(largeFixture, false),
        isolated: runScenario(largeFixture, true),
      };
      const monorepo = {
        unisolated: runScenario(monorepoFixture, false),
        isolated: runScenario(monorepoFixture, true),
      };
      console.log(JSON.stringify({ large, monorepo }));
    `,
    );

    // Control: unisolated reads trigger redundant work on every unrelated publish
    // (2 repoStore publishes for branch/status derivations; 2 repoStore + 4 graphStore = 6 for refsByCommit).
    for (const tier of [result.large, result.monorepo]) {
      expect(tier.unisolated.counts).toEqual({
        groupBranches: 2,
        filterBranchSections: 2,
        flattenRows: 2,
        buildRowOffsets: 2,
        branchCounts: 4,
        workStats: 2,
        tableRefs: 6,
        railRefs: 6,
      });

      // Post-fix: zero redundant executions across all 6 unrelated publishes.
      expect(tier.isolated.counts).toEqual({
        groupBranches: 0,
        filterBranchSections: 0,
        flattenRows: 0,
        buildRowOffsets: 0,
        branchCounts: 0,
        workStats: 0,
        tableRefs: 0,
        railRefs: 0,
      });
    }
  });

  it("recomputes affected derivations immediately when branches, tags, statuses, refs, or empty-repo NONE transitions occur", () => {
    interface TransitionResult {
      mounted: Record<string, number>;
      afterBranches: Record<string, number>;
      afterTags: Record<string, number>;
      afterStatuses: Record<string, number>;
      afterRefs: Record<string, number>;
      afterEmpty: Record<string, number>;
      afterEmptyUnrelated: Record<string, number>;
    }

    const res = runClientModule<TransitionResult>(
      "selector-transitions",
      `${FIXTURES_PRELUDE}
      const fixture = makeFixture(20, 10, 30, 5);
      const { repoStore, graphStore, repo, graph, simulateCommitClick } = makeStores(fixture);
      const counts = {
        groupBranches: 0,
        branchCounts: 0,
        workStats: 0,
        refsByCommit: 0,
      };
      const pinnedNames = new Set();
      let sink = 0;

      const stop = $effect.root(() => {
        const branchInfos = $derived(repo.current.branches);
        const tagInfos = $derived(repo.current.tags);
        const fileStatuses = $derived(repo.current.statuses);
        const graphRefs = $derived(graph.current.refs);
        const repoTags = $derived(repo.current.tags);

        const workAdd = $derived.by(() => {
          counts.workStats += 1;
          return fileStatuses.reduce((n, s) => n + (s.additions || 0), 0);
        });
        const groupedSections = $derived.by(() => {
          counts.groupBranches += 1;
          return groupBranches(branchInfos, tagInfos, pinnedNames);
        });
        const localCount = $derived.by(() => {
          counts.branchCounts += 1;
          return branchInfos.filter((b) => !b.is_remote).length;
        });
        const refsByCommit = $derived.by(() => {
          counts.refsByCommit += 1;
          return buildRefsByCommit(graphRefs, repoTags);
        });

        $effect(() => {
          sink += workAdd + groupedSections.length + localCount + refsByCommit.size;
        });
      });

      flushSync();
      const mounted = { ...counts };

      // Genuine branches replacement
      repoStore.update((s) => ({ ...s, branches: [...s.branches] }));
      flushSync();
      const afterBranches = { ...counts };

      // Genuine tags replacement
      repoStore.update((s) => ({ ...s, tags: [...s.tags] }));
      flushSync();
      const afterTags = { ...counts };

      // Genuine statuses replacement
      repoStore.update((s) => ({ ...s, statuses: [...s.statuses] }));
      flushSync();
      const afterStatuses = { ...counts };

      // Genuine refs replacement
      graphStore.update((s) => ({ ...s, refs: [...s.refs] }));
      flushSync();
      const afterRefs = { ...counts };

      // Empty-repo transition using frozen NONE array (matching projection.ts)
      repoStore.update((s) => ({ ...s, branches: NONE, tags: NONE, statuses: NONE }));
      graphStore.update((s) => ({ ...s, refs: NONE }));
      flushSync();
      const afterEmpty = { ...counts };

      // Unrelated publishes while empty must not re-run anything
      simulateCommitClick("none");
      const afterEmptyUnrelated = { ...counts };

      stop();
      console.log(JSON.stringify({
        mounted,
        afterBranches,
        afterTags,
        afterStatuses,
        afterRefs,
        afterEmpty,
        afterEmptyUnrelated,
        sink,
      }));
    `,
    );

    expect(res.mounted).toEqual({
      groupBranches: 1,
      branchCounts: 1,
      workStats: 1,
      refsByCommit: 1,
    });
    expect(res.afterBranches).toEqual({
      groupBranches: 2,
      branchCounts: 2,
      workStats: 1,
      refsByCommit: 1,
    });
    expect(res.afterTags).toEqual({
      groupBranches: 3,
      branchCounts: 2,
      workStats: 1,
      refsByCommit: 2,
    });
    expect(res.afterStatuses).toEqual({
      groupBranches: 3,
      branchCounts: 2,
      workStats: 2,
      refsByCommit: 2,
    });
    expect(res.afterRefs).toEqual({
      groupBranches: 3,
      branchCounts: 2,
      workStats: 2,
      refsByCommit: 3,
    });
    expect(res.afterEmpty).toEqual({
      groupBranches: 4,
      branchCounts: 3,
      workStats: 3,
      refsByCommit: 4,
    });
    expect(res.afterEmptyUnrelated).toEqual(res.afterEmpty);
  });
});
