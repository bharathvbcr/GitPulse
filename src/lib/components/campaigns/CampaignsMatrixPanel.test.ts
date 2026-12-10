import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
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

  it("wires replay bundle export and Best-of-N winner promotion", () => {
    expect(source).toContain("exportCampaignReplayBundle");
    expect(source).toContain("redacted_secrets_count");
    expect(source).toContain("promoteBestOfNWinner");
    expect(source).toContain("Promote Winner");
    expect(source).toContain("computeCampaignDagLayers");
    expect(source).toContain('c.status === "provisioned" ? "—" : formatUsd(c.cost_usd)');
  });

  it("deduplicates mount fetches with a single untracked $effect and no onMount hook", () => {
    expect(source).not.toContain("onMount(");
    expect(source).toContain('import { untrack } from "svelte";');
    const effectMatches = source.match(/\$effect\(\(\) => \{/g) ?? [];
    expect(effectMatches).toHaveLength(1);
    const effectBlock = source.slice(source.indexOf("$effect(() => {"), source.indexOf("function addDraftNode"));
    expect(effectBlock).toContain("const isActive = active;");
    expect(effectBlock).toContain("const repo = $currentRepoPath;");
    expect(effectBlock).toContain("untrack(() => {");
    expect(effectBlock).toContain("void refresh();");
  });

  it("clears per-repository state immediately via repoScope on repository switches", () => {
    expect(source).toContain('import { repoScope } from "../../repos/repoScope.svelte";');
    const resetStart = source.indexOf("const tabScope = repoScope(");
    const resetBlock = source.slice(resetStart, source.indexOf("\n  );", resetStart));
    expect(resetBlock).toContain("() => $currentRepoPath");
    expect(resetBlock).toContain("refreshGen.next();");
    expect(resetBlock).toContain("campaigns = [];");
    expect(resetBlock).toContain("races = [];");
    expect(resetBlock).toContain("replayExport = null;");
    expect(resetBlock).toContain("error = null;");
    expect(resetBlock).toContain("notice = null;");
    expect(resetBlock).toContain("busy = false;");
    expect(resetBlock).toContain("loading = path !== null && active;");
  });

  it("guards refresh() with beginGeneration and tabScope epoch checks", () => {
    expect(source).toContain('import { beginGeneration } from "../../async/guard";');
    expect(source).toContain("const refreshGen = beginGeneration();");
    const refreshBlock = source.slice(source.indexOf("async function refresh()"), source.indexOf("$effect(() => {"));
    expect(refreshBlock).toContain("const token = refreshGen.next();");
    expect(refreshBlock).toContain("const epoch = tabScope.epoch;");
    expect(refreshBlock).toContain("if (!refreshGen.isCurrent(token) || !tabScope.isCurrent(epoch)) return;");
    expect(refreshBlock).toContain("if (refreshGen.isCurrent(token) && tabScope.isCurrent(epoch)) {");
    expect(refreshBlock).not.toMatch(/finally \{\s*loading = false;\s*\}/);
  });

  it("captures repo and epoch before awaiting in all action handlers and rejects cross-repo IDs", () => {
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

    expect(source).toContain("campaignRepo && campaignRepo !== repo");
    expect(source).toContain("raceRepo && raceRepo !== repo");
    expect(source).toContain("handleExportReplay(campaign.id, node.id, campaign.repo_path)");
    expect(source).toContain("handlePromoteWinner(race.id, c.id, race.repo_path)");
  });

  it("renders Skeleton placeholders while loading instead of flashing empty states", () => {
    expect(source).toContain('import Skeleton from "../Skeleton.svelte";');
    expect(source).toContain("{#if loading && campaigns.length === 0}");
    expect(source).toContain("{#if loading && races.length === 0}");
    const skeletonMatches = source.match(/<Skeleton variant="card" count=\{2\} \/>/g) ?? [];
    expect(skeletonMatches).toHaveLength(2);
  });
});
