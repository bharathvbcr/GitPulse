// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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

  it("wires replay bundle export, Best-of-N verify/compare matrix, and winner promotion", () => {
    expect(source).toContain("exportCampaignReplayBundle");
    expect(source).toContain("redacted_secrets_count");
    expect(source).toContain("promoteBestOfNWinner");
    expect(source).toContain("verifyBestOfNCandidate");
    expect(source).toContain("compareBestOfNRace");
    expect(source).toContain("Verify CI");
    expect(source).toContain("Compare Matrix");
    expect(source).toContain("recommended-winner-badge");
    expect(source).toContain("candidate-rank-badge");
    expect(source).toContain("candidate-ci-summary");
    expect(source).toContain("candidate-score-rationale");
    expect(source).toContain("Promote Winner");
    expect(source).toContain("computeCampaignDagLayers");
    expect(source).toContain("cancelBestOfNRace");
    expect(source).toContain("getBestOfNCandidateCompareFiles");
    expect(source).toContain("getBestOfNCandidateCompareDiff");
    expect(source).toContain("cancel-race-btn");
    expect(source).toContain("inspect-candidate-diff-btn");
    expect(source).toContain("candidate-diff-drawer");
    expect(source).toContain("candidate-diff-file-list");
    expect(source).toContain("candidate-diff-patch");
    expect(source).toContain("Cancel Race");
  });
});
