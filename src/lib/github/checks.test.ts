import { describe, expect, it } from "vitest";
import { categorizeChecks, excerptPrBody, isSafeHttpsUrl, summarizeCheckCounts } from "./checks";
import type { CheckItem } from "./types";

describe("checks helpers", () => {
  it("accepts only clean https:// URLs for clickable check logs", () => {
    expect(isSafeHttpsUrl("https://github.com/bharathvbcr/GitPulse/actions/runs/1")).toBe(true);
    expect(isSafeHttpsUrl("http://github.com/bharathvbcr/GitPulse/actions/runs/1")).toBe(false);
    expect(isSafeHttpsUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeHttpsUrl("https://example.com/has space")).toBe(false);
    expect(isSafeHttpsUrl("")).toBe(false);
    expect(isSafeHttpsUrl(undefined)).toBe(false);
  });

  it("categorizes and counts checks by bucket while preserving order", () => {
    const checks: CheckItem[] = [
      { name: "lint", bucket: "success", state: "SUCCESS" },
      { name: "clippy", bucket: "failure", state: "FAILURE", details_url: "https://github.com/a/b/1" },
      { name: "build", bucket: "pending", state: "IN_PROGRESS" },
      { name: "test", bucket: "failure", state: "TIMED_OUT" },
      { name: "mystery", bucket: "unknown", state: "" },
    ];
    const grouped = categorizeChecks(checks);
    expect(grouped.failure.map((c) => c.name)).toEqual(["clippy", "test"]);
    expect(grouped.pending.map((c) => c.name)).toEqual(["build"]);
    expect(grouped.success.map((c) => c.name)).toEqual(["lint"]);
    expect(grouped.unknown.map((c) => c.name)).toEqual(["mystery"]);
    expect(summarizeCheckCounts(checks)).toEqual({
      total: 5,
      failure: 2,
      pending: 1,
      success: 1,
      unknown: 1,
    });
  });

  it("compacts and truncates PR body excerpts with an ellipsis", () => {
    expect(excerptPrBody("  hello \n\n  world  ")).toBe("hello world");
    expect(excerptPrBody("   ")).toBe("");
    const long = "word ".repeat(80);
    const excerpt = excerptPrBody(long, 40);
    expect(excerpt.length).toBeLessThanOrEqual(40);
    expect(excerpt.endsWith("…")).toBe(true);
  });
});
