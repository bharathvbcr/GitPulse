import { describe, expect, it } from "vitest";
import {
  checkBucketTone,
  checkStatusLabel,
  ciStatusClass,
  formatCheckCountParts,
  formatCheckCountsTitle,
  isSafeCheckUrl,
} from "./prChecks";

describe("prChecks helpers", () => {
  it("formats non-zero check counts in failure-first order", () => {
    const parts = formatCheckCountParts({
      passed: 4,
      failed: 2,
      pending: 1,
      skipped: 1,
      unknown: 1,
      total: 9,
    });
    expect(parts.map((p) => p.label)).toEqual([
      "2 failed",
      "1 pending",
      "1 unknown",
      "4 passed",
      "1 skipped",
    ]);
    expect(parts.map((p) => p.statusTone)).toEqual([
      "failure",
      "pending",
      "unknown",
      "success",
      "skipped",
    ]);
    expect(
      formatCheckCountsTitle({
        passed: 4,
        failed: 2,
        pending: 0,
        skipped: 0,
        unknown: 0,
        total: 6,
      }),
    ).toBe("2 failed, 4 passed (6 total checks)");
  });

  it("returns empty parts and empty title when counts are absent or zero", () => {
    expect(formatCheckCountParts(undefined)).toEqual([]);
    expect(
      formatCheckCountParts({
        passed: 0,
        failed: 0,
        pending: 0,
        skipped: 0,
        unknown: 0,
        total: 0,
      }),
    ).toEqual([]);
    expect(formatCheckCountsTitle(null)).toBe("No status checks reported");
  });

  it("maps buckets and raw states to readable labels and tones", () => {
    expect(checkBucketTone("failed")).toBe("danger");
    expect(checkBucketTone("pending")).toBe("warn");
    expect(checkBucketTone("passed")).toBe("ok");
    expect(checkBucketTone("skipped")).toBe("neutral");
    expect(checkBucketTone("unknown")).toBe("neutral");

    expect(checkStatusLabel({ bucket: "failed", status: "COMPLETED", conclusion: "TIMED_OUT" })).toBe("timed out");
    expect(checkStatusLabel({ bucket: "pending", status: "IN_PROGRESS", conclusion: "" })).toBe("in progress");
    expect(checkStatusLabel({ bucket: "passed", status: "COMPLETED", conclusion: "SUCCESS" })).toBe("passed");
    expect(checkStatusLabel({ bucket: "unknown", status: "", conclusion: "" })).toBe("unknown");

    expect(ciStatusClass("success")).toBe("text-ok");
    expect(ciStatusClass("failure")).toBe("text-danger");
    expect(ciStatusClass("pending")).toBe("text-warn");
    expect(ciStatusClass("none")).toBe("text-textMuted");
  });

  it("accepts only http/https URLs without control characters", () => {
    expect(isSafeCheckUrl("https://github.com/acme/app/actions/runs/1")).toBe(true);
    expect(isSafeCheckUrl("http://ci.internal/job/42")).toBe(true);
    expect(isSafeCheckUrl("javascript:alert(1)")).toBe(false);
    expect(isSafeCheckUrl("file:///etc/passwd")).toBe(false);
    expect(isSafeCheckUrl("https://github.com/bad\nurl")).toBe(false);
    expect(isSafeCheckUrl("")).toBe(false);
  });
});
