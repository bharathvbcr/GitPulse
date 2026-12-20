import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { PrAction } from "../../github/types";

describe("PullRequestDetail preflight, checks, annotations, and cross-PR ordering", () => {
  const source = readFileSync(new URL("./PullRequestDetail.svelte", import.meta.url), "utf8");

  it("wires structured checks, expandable failure annotations, local preflight, and merge order IPCs", () => {
    expect(source).toContain('invoke<CheckRunAnnotationsReport>("cmd_github_pr_check_annotations"');
    expect(source).toContain('invoke<PrPreflightReport>("cmd_github_pr_preflight"');
    expect(source).toContain('invoke<PrOrderReport>("cmd_github_pr_order"');
    expect(source).toContain("Local Preflight");
    expect(source).toContain("Cross-PR Merge Order");
    expect(source).toContain('data-testid="pr-order-panel"');
    expect(source).toContain("Override preflight");
  });

  it("passes override_preflight on merge actions and supports typed PrAction merge payload", () => {
    expect(source).toContain("override_preflight: overridePreflight");
    const action: PrAction = {
      kind: "merge",
      number: 42,
      method: "squash",
      delete_branch: false,
      head_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      override_preflight: true,
    };
    expect(action.override_preflight).toBe(true);
  });
});
