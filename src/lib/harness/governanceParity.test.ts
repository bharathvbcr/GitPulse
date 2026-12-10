import { describe, expect, it } from "vitest";
import type { GovernanceSummary } from "../stores/harnessStore";
import {
  formatNonStrictBanner,
  governancePostureTier,
  governanceReasonText,
  harnessPostureLabel,
} from "./availability";

/**
 * Cross-surface parity cases mirroring `TestGovernanceSummaryMatchesTUIStrictSummary`
 * in `Manvi/manvi/serve/server_test.go` and `tui.Status.StrictSummary` / `DrawStrictBanner`
 * in `Manvi/manvi/ui/tui/statusbar.go`.
 */
describe("cross-surface governance parity", () => {
  const cases: Array<{
    name: string;
    summary: GovernanceSummary;
    expectedTier: string;
    expectedBanner: string | null;
    expectedReasons: string;
  }> = [
    {
      name: "strict devcouncil run with no relaxations",
      summary: {
        posture_tier: "strict",
        serve_posture: "devcouncil",
        strict_run: true,
        non_strict_reasons: [],
        weakened_flags: [],
        degraded_checks: [],
        active_grant_count: 0,
      },
      expectedTier: "strict",
      expectedBanner: null,
      expectedReasons: "",
    },
    {
      name: "dev host run",
      summary: {
        posture_tier: "dev",
        serve_posture: "host",
        strict_run: false,
        non_strict_reasons: ["posture=dev"],
        weakened_flags: [],
        degraded_checks: [],
        active_grant_count: 0,
      },
      expectedTier: "dev",
      expectedBanner: "not a strict run: posture=dev",
      expectedReasons: "posture=dev",
    },
    {
      name: "yolo run with weakened flags, degraded checks, and active grants",
      summary: {
        posture_tier: "yolo",
        serve_posture: "host",
        strict_run: false,
        non_strict_reasons: [
          "posture=yolo",
          "weakened: harness.rules, harness.sandbox",
          "2 degraded checks",
          "3 active grants",
        ],
        weakened_flags: ["harness.rules", "harness.sandbox"],
        degraded_checks: ["diff", "git"],
        active_grant_count: 3,
      },
      expectedTier: "yolo",
      expectedBanner:
        "not a strict run: posture=yolo; weakened: harness.rules, harness.sandbox; 2 degraded checks; 3 active grants",
      expectedReasons:
        "posture=yolo; weakened: harness.rules, harness.sandbox; 2 degraded checks; 3 active grants",
    },
    {
      name: "strict posture with singular degraded check and active grant",
      summary: {
        posture_tier: "strict",
        serve_posture: "devcouncil",
        strict_run: false,
        non_strict_reasons: ["1 degraded check", "1 active grant"],
        weakened_flags: [],
        degraded_checks: ["diff"],
        active_grant_count: 1,
      },
      expectedTier: "strict",
      expectedBanner: "not a strict run: 1 degraded check; 1 active grant",
      expectedReasons: "1 degraded check; 1 active grant",
    },
  ];

  for (const tc of cases) {
    it(`matches Manvi TUI wording for: ${tc.name}`, () => {
      expect(governancePostureTier(tc.summary)).toBe(tc.expectedTier);
      expect(governanceReasonText(tc.summary)).toBe(tc.expectedReasons);
      expect(formatNonStrictBanner(tc.summary)).toBe(tc.expectedBanner);
    });
  }

  it("maps legacy serve postures explicitly onto canonical tiers when governance is absent", () => {
    expect(governancePostureTier(null, "devcouncil")).toBe("strict");
    expect(governancePostureTier(null, "host")).toBe("dev");
    expect(governancePostureTier(null, "yolo")).toBe("yolo");
    expect(harnessPostureLabel("devcouncil")).toContain("strict");
    expect(harnessPostureLabel("host")).toContain("dev");
    expect(harnessPostureLabel("yolo")).toContain("yolo");
  });
});
