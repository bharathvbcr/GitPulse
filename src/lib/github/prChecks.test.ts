import { describe, expect, it } from "vitest";
import type { PullRequestCheck } from "./types";
import {
  checkTone,
  checkToneClass,
  formatCheckConclusion,
  formatReviewDecision,
  MAX_POPOVER_CHECKS,
  partitionPopoverChecks,
  safeCheckUrl,
  sortPrChecks,
  summarizePrChecks,
} from "./prChecks";

function check(name: string, status: string, extra: Partial<PullRequestCheck> = {}): PullRequestCheck {
  return {
    name,
    status,
    conclusion: status.toUpperCase(),
    details_url: `https://github.com/acme/repo/runs/${name}`,
    ...extra,
  };
}

describe("safeCheckUrl", () => {
  it("accepts valid https URLs and rejects all non-https schemes", () => {
    expect(safeCheckUrl("https://github.com/bharathvbcr/GitPulse/actions/runs/1")).toBe(
      "https://github.com/bharathvbcr/GitPulse/actions/runs/1",
    );
    expect(safeCheckUrl("http://github.com/bharathvbcr/GitPulse/actions/runs/1")).toBeNull();
    expect(safeCheckUrl("javascript:alert(1)")).toBeNull();
    expect(safeCheckUrl("file:///etc/passwd")).toBeNull();
    expect(safeCheckUrl("")).toBeNull();
    expect(safeCheckUrl("   ")).toBeNull();
    expect(safeCheckUrl(null)).toBeNull();
  });
});

describe("sortPrChecks", () => {
  it("orders failures, then pending, then unknown, then passing", () => {
    const ordered = sortPrChecks([
      check("pass-1", "success"),
      check("pending-1", "pending"),
      check("fail-1", "failure"),
      check("unknown-1", "unknown"),
      check("fail-2", "failure"),
    ]);
    expect(ordered.map((c) => c.name)).toEqual(["fail-1", "fail-2", "pending-1", "unknown-1", "pass-1"]);
  });
});

describe("summarizePrChecks", () => {
  it("summarizes counts with failures winning over pending and passing", () => {
    const checks = [
      check("a", "success"),
      check("b", "failure"),
      check("c", "pending"),
      check("d", "failure"),
    ];
    expect(summarizePrChecks(checks, "failure")).toEqual({
      label: "2/4 failed",
      tone: "danger",
      total: 4,
      failed: 2,
      pending: 1,
      passed: 1,
      unknown: 0,
    });
  });

  it("summarizes pending and all-passing check lists", () => {
    expect(summarizePrChecks([check("a", "pending"), check("b", "success")], "pending").label).toBe("1/2 pending");
    expect(summarizePrChecks([check("a", "success"), check("b", "success")], "success").label).toBe("2/2 passed");
  });

  it("falls back to ci_status when checks are absent or empty", () => {
    expect(summarizePrChecks([], "none")).toMatchObject({ label: "CI none", tone: "neutral", total: 0 });
    expect(summarizePrChecks(undefined, "failure")).toMatchObject({ label: "CI failure", tone: "danger", total: 0 });
  });
});

describe("partitionPopoverChecks", () => {
  it("caps rows at 8, prioritizing failures and pending, and counts hidden passing checks", () => {
    const checks: PullRequestCheck[] = [
      check("p1", "success"),
      check("p2", "success"),
      check("p3", "success"),
      check("p4", "success"),
      check("p5", "success"),
      check("p6", "success"),
      check("p7", "success"),
      check("p8", "success"),
      check("fail-a", "failure"),
      check("fail-b", "failure"),
      check("pend-a", "pending"),
    ];
    const slice = partitionPopoverChecks(checks, MAX_POPOVER_CHECKS);
    expect(slice.rows).toHaveLength(8);
    expect(slice.rows.slice(0, 3).map((c) => c.name)).toEqual(["fail-a", "fail-b", "pend-a"]);
    expect(slice.hiddenPassing).toBe(3);
    expect(slice.hiddenOther).toBe(0);
  });
});

describe("check formatting helpers", () => {
  it("maps tones and formats conclusions and review decisions", () => {
    expect(checkTone("failure")).toBe("danger");
    expect(checkTone("pending")).toBe("warn");
    expect(checkTone("success")).toBe("ok");
    expect(checkToneClass("failure")).toBe("text-danger");
    expect(formatCheckConclusion(check("x", "failure", { conclusion: "TIMED_OUT" }))).toBe("timed out");
    expect(formatReviewDecision("CHANGES_REQUESTED")).toBe("changes requested");
    expect(formatReviewDecision("")).toBe("");
  });
});
