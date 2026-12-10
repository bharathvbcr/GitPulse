import { describe, expect, it } from "vitest";
import {
  createSessionVerificationTracker,
  describeAgentVerification,
} from "./agentVerification";
import { computeCoverageDelta } from "./delta";
import type { CoverageReport } from "./types";

function report(percentage: number, linesHit: number, linesFound = 100): CoverageReport {
  return {
    families: [],
    languages: [],
    artifacts: [],
    files: [
      {
        path: "src/app.ts",
        language: "TypeScript",
        color_hex: "#3178c6",
        lines_found: linesFound,
        lines_hit: linesHit,
        percentage,
      },
    ],
    overall: { lines_found: linesFound, lines_hit: linesHit, percentage },
    truncated: false,
    limit_notices: [],
    go_modules: [],
    go_modules_partial: false,
  };
}

describe("createSessionVerificationTracker", () => {
  it("triggers once per exited session ID and deduplicates across remounts", () => {
    const tracker = createSessionVerificationTracker(4);
    expect(tracker.hasHandled("sess-1")).toBe(false);
    expect(tracker.markHandled("sess-1")).toBe(true);
    expect(tracker.hasHandled("sess-1")).toBe(true);
    // Remounting or re-rendering with the same exited session must not trigger again.
    expect(tracker.markHandled("sess-1")).toBe(false);
    // A new session triggers once.
    expect(tracker.markHandled("sess-2")).toBe(true);
    expect(tracker.markHandled("sess-2")).toBe(false);
  });

  it("evicts oldest session IDs when bounded capacity is exceeded", () => {
    const tracker = createSessionVerificationTracker(2);
    expect(tracker.markHandled("s1")).toBe(true);
    expect(tracker.markHandled("s2")).toBe(true);
    expect(tracker.markHandled("s3")).toBe(true);
    expect(tracker.hasHandled("s1")).toBe(false);
    expect(tracker.hasHandled("s2")).toBe(true);
    expect(tracker.hasHandled("s3")).toBe(true);
  });
});

describe("describeAgentVerification", () => {
  it("returns running copy while the session has not exited", () => {
    const copy = describeAgentVerification("running", false, null);
    expect(copy.outcome).toBe("running");
    expect(copy.message).toContain("rescan automatically");
  });

  it("returns verifying copy after exit while scanning is in progress", () => {
    const copy = describeAgentVerification("exited", true, null);
    expect(copy.outcome).toBe("verifying");
    expect(copy.message).toContain("verifying");
  });

  it("returns verified copy with overall delta when coverage changed", () => {
    const delta = computeCoverageDelta(report(60.0, 60), report(63.2, 64));
    const copy = describeAgentVerification("exited", false, delta);
    expect(copy.outcome).toBe("verified");
    expect(copy.message).toContain("+3.2%");
    expect(copy.message).toContain("+4 lines");
  });

  it("returns unchanged copy when scan finished with no measured change", () => {
    const delta = computeCoverageDelta(report(60.0, 60), report(60.0, 60));
    const copy = describeAgentVerification("exited", false, delta);
    expect(copy.outcome).toBe("unchanged");
    expect(copy.message).toContain("no change");
  });
});
