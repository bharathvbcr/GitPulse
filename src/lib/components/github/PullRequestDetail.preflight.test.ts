import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { PrAction } from "../../github/types";

describe("PullRequestDetail preflight, checks, annotations, logs, and cross-PR ordering", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");
  const createSource = readFileSync(new URL("./PullRequestCreate.svelte", import.meta.url), "utf8");
  const panelSource = readFileSync(new URL("../GitHubPanel.svelte", import.meta.url), "utf8");

  it("wires structured checks, expandable failure annotations, cached job logs, local preflight, and merge order IPCs", () => {
    expect(source).toContain('invoke<CheckRunAnnotationsReport>("cmd_github_pr_check_annotations"');
    expect(source).toContain('invoke<CheckRunLogsReport>("cmd_github_pr_check_logs"');
    expect(source).toContain('invoke<PrPreflightReport>("cmd_github_pr_preflight"');
    expect(source).toContain('invoke<PrOrderReport>("cmd_github_pr_order"');
    expect(source).toContain("Local Preflight");
    expect(source).toContain("Cross-PR Merge Order");
    expect(source).toContain('data-testid="pr-order-panel"');
    expect(source).toContain('data-testid="pr-check-logs"');
    expect(source).toContain('data-testid="pr-check-failed-steps"');
    expect(source).toContain('data-testid="pr-check-log-tail"');
    expect(source).toContain("Override preflight");
    expect(source).toContain("sharedPrOrder");
  });

  it("passes override_preflight and override_reason on create and merge actions", () => {
    expect(source).toContain("override_preflight: overridePreflight");
    expect(source).toContain("override_reason: trimmedReason");
    const mergeAction: PrAction = {
      kind: "merge",
      number: 42,
      method: "squash",
      delete_branch: false,
      head_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      override_preflight: true,
      override_reason: "Maintainer emergency override",
    };
    expect(mergeAction.override_preflight).toBe(true);
    expect(mergeAction.override_reason).toBe("Maintainer emergency override");

    const createAction: PrAction = {
      kind: "create",
      title: "Fix cache",
      body: "",
      base: "main",
      draft: false,
      override_preflight: true,
      override_reason: "Draft review requested",
    };
    expect(createAction.override_preflight).toBe(true);
    expect(createAction.override_reason).toBe("Draft review requested");
  });

  it("runs local preflight before opening a PR in PullRequestCreate.svelte", () => {
    expect(createSource).toContain('invoke<PrPreflightReport>("cmd_github_pr_preflight"');
    expect(createSource).toContain('data-testid="pr-create-preflight"');
    expect(createSource).toContain("override_preflight: overridePreflight");
    expect(createSource).toContain("override_reason: trimmedReason");
  });

  it("renders shared cached merge-order rank, dependency, and conflict badges on visiblePrs in GitHubPanel.svelte", () => {
    expect(panelSource).toContain('invoke<PrOrderReport>("cmd_github_pr_order"');
    expect(panelSource).toContain('data-testid="pr-order-rank"');
    expect(panelSource).toContain('data-testid="pr-order-deps"');
    expect(panelSource).toContain('data-testid="pr-order-conflicts"');
    expect(panelSource).toContain("sharedPrOrder={prOrder}");
  });
});
