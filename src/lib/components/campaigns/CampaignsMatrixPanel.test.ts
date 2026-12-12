import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const { mockCurrentRepoPath } = vi.hoisted(() => {
  let value: string | null = null;
  const subs = new Set<(v: string | null) => void>();
  return {
    mockCurrentRepoPath: {
      subscribe(fn: (v: string | null) => void) {
        fn(value);
        subs.add(fn);
        return () => subs.delete(fn);
      },
      set(next: string | null) {
        value = next;
        for (const fn of subs) fn(value);
      },
    },
  };
});

vi.mock("../../stores/repoStore", () => ({
  currentRepoPath: mockCurrentRepoPath,
}));

import CampaignsMatrixPanel from "./CampaignsMatrixPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "CampaignsMatrixPanel.svelte"), "utf8");

describe("CampaignsMatrixPanel", () => {
  it("renders Campaign DAG launcher and Best-of-N Matrix tab", () => {
    const { body } = render(CampaignsMatrixPanel, { props: { active: false } });
    expect(body).toContain('data-testid="campaigns-matrix-panel"');
    expect(body).toContain('data-testid="campaign-title-input"');
    expect(body).toContain('data-testid="campaign-create-btn"');
    expect(body).toContain("Campaign DAGs");
    expect(body).toContain("Best-of-N Matrix");
  });

  it("renders loading Skeleton on initial active mount when a repository is already selected", () => {
    mockCurrentRepoPath.set("/tmp/demo-repo");
    try {
      const { body } = render(CampaignsMatrixPanel, { props: { active: true } });
      expect(body).not.toContain("No Campaign DAGs recorded for this repository yet.");
    } finally {
      mockCurrentRepoPath.set(null);
    }
  });

  it("wires replay bundle export and Best-of-N winner promotion", () => {
    expect(source).toContain("exportCampaignReplayBundle");
    expect(source).toContain("redacted_secrets_count");
    expect(source).toContain("promoteBestOfNWinner");
    expect(source).toContain("Promote Winner");
    expect(source).toContain("computeCampaignDagLayers");
  });

  it("deduplicates mount fetches with a single untracked $effect invoking refresh exactly once", () => {
    expect(source).not.toContain("onMount(");
    expect(source).toContain('import { untrack } from "svelte";');
    const effectMatches = source.match(/\$effect\(\(\) => \{/g) ?? [];
    expect(effectMatches).toHaveLength(1);
    const effectBlock = source.slice(source.indexOf("$effect(() => {"), source.indexOf("function addDraftNode"));
    expect(effectBlock).toContain("const isActive = active;");
    expect(effectBlock).toContain("const repo = $currentRepoPath;");
    expect(effectBlock).toContain("untrack(() => {");
    expect(effectBlock.match(/\brefresh\(\)/g) ?? []).toHaveLength(1);
  });

  it("clears per-repository records and drafts immediately via repoScope on repository switches", () => {
    expect(source).toContain('import { repoScope } from "../../repos/repoScope.svelte";');
    const resetStart = source.indexOf("const tabScope = repoScope(");
    const resetBlock = source.slice(resetStart, source.indexOf("\n  );", resetStart));
    expect(resetBlock).toContain("() => $currentRepoPath");
    expect(resetBlock).toContain("refreshGen.next();");
    expect(resetBlock).toContain("campaigns = [];");
    expect(resetBlock).toContain("races = [];");
    expect(resetBlock).toContain("loadedRepo = null;");
    expect(resetBlock).toContain("replayExport = null;");
    expect(resetBlock).toContain("error = null;");
    expect(resetBlock).toContain("notice = null;");
    expect(resetBlock).toContain("busy = false;");
    expect(resetBlock).toContain('campTitle = "";');
    expect(resetBlock).toContain("campMaxParallel = 2;");
    expect(resetBlock).toContain("draftNodes = defaultDraftNodes();");
    expect(resetBlock).toContain('raceTitle = "";');
    expect(resetBlock).toContain('racePrompt = "";');
    expect(resetBlock).toContain("raceCandidates = defaultRaceCandidates();");
    expect(resetBlock).toContain("loading = path !== null && active;");
  });

  it("guards refresh() with beginGeneration and tabScope epoch checks before committing state", () => {
    expect(source).toContain('import { beginGeneration } from "../../async/guard";');
    expect(source).toContain("const refreshGen = beginGeneration();");
    const refreshBlock = source.slice(source.indexOf("async function refresh()"), source.indexOf("$effect(() => {"));
    const guard = "if (!refreshGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;";
    const guardIdx = refreshBlock.indexOf(guard);
    const assignCampaignsIdx = refreshBlock.indexOf("campaigns = nextCampaigns;");
    const assignRacesIdx = refreshBlock.indexOf("races = nextRaces;");
    expect(refreshBlock).toContain("const token = refreshGen.next();");
    expect(refreshBlock).toContain("const epoch = tabScope.epoch;");
    expect(guardIdx).toBeGreaterThan(-1);
    expect(guardIdx).toBeLessThan(assignCampaignsIdx);
    expect(guardIdx).toBeLessThan(assignRacesIdx);
    expect(refreshBlock).toContain("loadedRepo = repo;");
    expect(refreshBlock).toContain("if (refreshGen.isCurrent(token) && tabScope.isCurrent(epoch)) {");
    expect(refreshBlock).not.toMatch(/finally \{\s*loading = false;\s*\}/);
  });

  it("captures repo and epoch before awaiting in all action handlers, advances refreshGen on mutations, and checks loadedRepo", () => {
    const handlers = [
      "handleCreateCampaign",
      "handleExportReplay",
      "handleStartRace",
      "handlePromoteWinner",
    ] as const;

    for (const name of handlers) {
      const start = source.indexOf(`async function ${name}(`);
      expect(start, name).toBeGreaterThan(-1);
      const body = source.slice(start, source.indexOf("\n  }\n", start));
      const repoCapture = body.indexOf("const repo = $currentRepoPath;");
      const epochCapture = body.indexOf("const epoch = tabScope.epoch;");
      const firstAwait = body.indexOf("await ");
      expect(repoCapture, `${name} captures repo`).toBeGreaterThan(-1);
      expect(epochCapture, `${name} captures epoch`).toBeGreaterThan(-1);
      expect(repoCapture, `${name} captures repo before await`).toBeLessThan(firstAwait);
      expect(epochCapture, `${name} captures epoch before await`).toBeLessThan(firstAwait);
      expect(body, `${name} drops stale response`).toContain("if (!tabScope.isCurrent(epoch)) return;");
      expect(body, `${name} guards busy reset`).toContain("if (tabScope.isCurrent(epoch)) busy = false;");
    }

    for (const name of ["handleCreateCampaign", "handleStartRace", "handlePromoteWinner"] as const) {
      const start = source.indexOf(`async function ${name}(`);
      const body = source.slice(start, source.indexOf("\n  }\n", start));
      expect(body, `${name} invalidates pre-mutation refresh`).toContain("refreshGen.next();");
      expect(body, `${name} clears loading on superseded refresh`).toContain("loading = false;");
    }

    // Export and promote check loadedRepo rather than persisted campaign.repo_path so moved repos still work.
    for (const name of ["handleExportReplay", "handlePromoteWinner"] as const) {
      const start = source.indexOf(`async function ${name}(`);
      const body = source.slice(start, source.indexOf("\n  }\n", start));
      expect(body, `${name} checks loadedRepo`).toContain("if (!repo || loadedRepo !== repo) return;");
    }
  });

  it("renders Skeleton placeholders while loading instead of flashing empty states", () => {
    expect(source).toContain('import Skeleton from "../Skeleton.svelte";');
    expect(source).toContain("{#if loading && campaigns.length === 0}");
    expect(source).toContain("{#if loading && races.length === 0}");
    const skeletonMatches = source.match(/<Skeleton variant="card" count=\{2\} \/>/g) ?? [];
    expect(skeletonMatches).toHaveLength(2);
  });
});
