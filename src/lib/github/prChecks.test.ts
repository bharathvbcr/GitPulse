import { describe, expect, it } from "vitest";
import {
  checkBucketLabel,
  checkBucketTone,
  formatByteSize,
  formatCheckCountsLabel,
  formatCheckCountsTooltip,
  sortPrChecks,
} from "./prChecks";
import type { PrCheckItem } from "./types";

describe("prChecks helpers", () => {
  it("formats compact check counts without extra gh calls", () => {
    expect(formatCheckCountsLabel("unknown", undefined)).toBe("CI unknown");
    expect(
      formatCheckCountsLabel("none", { total: 0, passed: 0, failed: 0, pending: 0, neutral: 0 }),
    ).toBe("CI none");
    expect(
      formatCheckCountsLabel("success", { total: 5, passed: 5, failed: 0, pending: 0, neutral: 0 }),
    ).toBe("5/5 passed");
    expect(
      formatCheckCountsLabel("failure", { total: 7, passed: 4, failed: 2, pending: 1, neutral: 0 }),
    ).toBe("2 failed · 1 pending · 4/7 passed");
    expect(
      formatCheckCountsLabel("pending", { total: 3, passed: 2, failed: 0, pending: 1, neutral: 0 }),
    ).toBe("1 pending · 2/3 passed");
    expect(
      formatCheckCountsLabel("success", { total: 2, passed: 0, failed: 0, pending: 0, neutral: 2 }),
    ).toBe("2/2 skipped");
  });

  it("formats check count tooltips", () => {
    expect(formatCheckCountsTooltip(null)).toBe("");
    expect(
      formatCheckCountsTooltip({ total: 4, passed: 2, failed: 1, pending: 0, neutral: 1 }),
    ).toBe("4 checks: 2 passed, 1 failed, 0 pending, 1 skipped/neutral");
  });

  it("sorts checks failure-first while keeping relative order within buckets", () => {
    const checks: PrCheckItem[] = [
      { name: "lint", workflow_name: "CI", bucket: "success", state: "SUCCESS", details_url: "", run_id: 1 },
      { name: "skipped", workflow_name: "CI", bucket: "neutral", state: "SKIPPED", details_url: "", run_id: 2 },
      { name: "build", workflow_name: "CI", bucket: "pending", state: "IN_PROGRESS", details_url: "", run_id: 3 },
      { name: "e2e", workflow_name: "CI", bucket: "failure", state: "FAILURE", details_url: "", run_id: 4 },
      { name: "external", workflow_name: "", bucket: "failure", state: "ERROR", details_url: "https://ci.example/1", run_id: null },
    ];
    const sorted = sortPrChecks(checks);
    expect(sorted.map((c) => c.name)).toEqual(["e2e", "external", "build", "lint", "skipped"]);
  });

  it("maps bucket tones, labels, and byte sizes", () => {
    expect(checkBucketTone("failure")).toBe("danger");
    expect(checkBucketTone("pending")).toBe("warn");
    expect(checkBucketTone("success")).toBe("ok");
    expect(checkBucketTone("neutral")).toBe("neutral");

    expect(checkBucketLabel({ bucket: "failure", state: "TIMED_OUT" })).toBe("timed out");
    expect(checkBucketLabel({ bucket: "pending", state: "" })).toBe("pending");

    expect(formatByteSize(512)).toBe("512 B");
    expect(formatByteSize(131072)).toBe("128 KB");
    expect(formatByteSize(1_572_864)).toBe("1.5 MB");
  });
});
