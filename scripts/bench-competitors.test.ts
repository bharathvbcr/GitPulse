import { describe, expect, it } from "vitest";
import { COMPETITOR_REGISTRY, checkCompetitorEligibility } from "./bench-competitors.mjs";

describe("bench-competitors", () => {
  it("omits tools whose license blocks automated benchmarking", () => {
    const gitkraken = COMPETITOR_REGISTRY.find((c) => c.id === "gitkraken");
    expect(gitkraken).toBeDefined();
    const res = checkCompetitorEligibility(gitkraken!, () => ({ available: true, version: "10.0.0" }));
    expect(res.eligible).toBe(false);
    expect(res.reason).toMatch(/EULA|license/i);
  });

  it("omits uninstalled tools with a clear reason", () => {
    const zed = COMPETITOR_REGISTRY.find((c) => c.id === "zed");
    expect(zed).toBeDefined();
    const res = checkCompetitorEligibility(zed!, () => ({ available: false, version: null }));
    expect(res.eligible).toBe(false);
    expect(res.reason).toMatch(/not installed/i);
  });

  it("marks eligible installed tools with exact version string", () => {
    const git = COMPETITOR_REGISTRY.find((c) => c.id === "git_log_cli");
    expect(git).toBeDefined();
    const res = checkCompetitorEligibility(git!, () => ({ available: true, version: "git version 2.56.0" }));
    expect(res.eligible).toBe(true);
    expect(res.version).toBe("git version 2.56.0");
  });
});
