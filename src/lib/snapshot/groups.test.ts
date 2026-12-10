import { describe, expect, it } from "vitest";
import { groupBySeverity, secretsHeadline, shortOid } from "./groups";
import type { RiskFlag } from "./types";

const flag = (severity: RiskFlag["severity"], path: string): RiskFlag => ({
  path,
  rule: `rule.${path}`,
  category: "agent_config",
  severity,
  reason: `${severity} reason`,
});

describe("snapshot grouping", () => {
  it("orders most severe first and omits severities with no flags", () => {
    const groups = groupBySeverity([
      flag("low", "a.txt"),
      flag("critical", ".claude/settings.json"),
      flag("high", "CLAUDE.md"),
    ]);
    expect(groups.map((g) => g.severity)).toEqual(["critical", "high", "low"]);
  });

  it("words the three secret scan states distinctly", () => {
    const states = [
      secretsHeadline({ status: "scanned", findings: [] }),
      secretsHeadline({ status: "partial", reason: "binary files are not scanned", findings: [] }),
      secretsHeadline({ status: "not_scanned", reason: "no diff" }),
      secretsHeadline({
        status: "scanned",
        findings: [{ path: "a", line: 1, kind: "token", redacted: "ghp_***" }],
      }),
    ];
    expect(states.map((s) => s.tone)).toEqual(["clean", "unverified", "unverified", "found"]);
    expect(new Set(states.map((s) => s.text)).size).toBe(4);
  });

  it("truncates object ids to 12 characters", () => {
    expect(shortOid("a".repeat(40))).toBe("a".repeat(12));
  });
});
