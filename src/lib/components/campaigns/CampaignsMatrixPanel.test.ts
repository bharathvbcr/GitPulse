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

  it("wires replay bundle export and Best-of-N verification, comparison, and promotion", () => {
    expect(source).toContain("exportCampaignReplayBundle");
    expect(source).toContain("redacted_secrets_count");
    expect(source).toContain("promoteBestOfNWinner");
    expect(source).toContain("Promote Winner");
    expect(source).toContain("verifyBestOfNCandidate");
    expect(source).toContain("compareBestOfNRace");
    expect(source).toContain("Verify CI");
    expect(source).toContain('data-testid="verify-candidate-btn"');
    expect(source).toContain('data-testid="compare-race-btn"');
    expect(source).toContain('data-testid="recommended-winner-badge"');
    expect(source).toContain('data-testid="candidate-ci-summary"');
    expect(source).toContain("computeCampaignDagLayers");
  });
});
