import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import CampaignsMatrixPanel from "./CampaignsMatrixPanel.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "CampaignsMatrixPanel.svelte"), "utf8");
const storeSource = readFileSync(join(here, "../../campaigns/campaignsStore.svelte.ts"), "utf8");

describe("CampaignsMatrixPanel", () => {
  it("renders Campaign DAG launcher and Best-of-N Matrix tab", () => {
    const { body } = render(CampaignsMatrixPanel, { props: { active: false } });
    expect(body).toContain('data-testid="campaigns-matrix-panel"');
    expect(body).toContain('data-testid="campaign-title-input"');
    expect(body).toContain('data-testid="campaign-create-btn"');
    expect(body).toContain("Campaign DAGs");
    expect(body).toContain("Best-of-N Matrix");
  });

  it("wires replay bundle export, Best-of-N winner promotion, and store-backed cold/syncing states", () => {
    expect(source).toContain("campaignsStore");
    expect(source).not.toContain("onMount(");
    expect(source).toContain("<Skeleton variant=\"card\" count={2} />");
    expect(source).toContain("campaigns-syncing-badge");
    expect(source).toContain("redacted_secrets_count");
    expect(source).toContain("Promote Winner");
    expect(source).toContain("computeCampaignDagLayers");
    expect(storeSource).toContain("exportCampaignReplayBundle");
    expect(storeSource).toContain("promoteBestOfNWinner");
  });
});
