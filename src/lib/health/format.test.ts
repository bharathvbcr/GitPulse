// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  dependabotBadgeClass,
  formatAuditCounts,
  formatAuditCoverage,
  normalizeSeverity,
  severityLabel,
  toneLabel,
  updateKind,
} from "./format";
import type { HealthTone } from "./summary";

describe("health format", () => {
  it("normalizes npm and cargo severity labels", () => {
    expect(normalizeSeverity("CRITICAL")).toBe("critical");
    expect(normalizeSeverity("medium")).toBe("moderate");
    expect(normalizeSeverity("whatever")).toBe("info");
  });

  it("classifies semver gaps between current and latest", () => {
    expect(updateKind("1.2.3", "2.0.0")).toBe("major");
    expect(updateKind("1.2.3", "1.3.0")).toBe("minor");
    expect(updateKind("1.2.3", "1.2.4")).toBe("patch");
    expect(updateKind("1.2.3", "1.2.3")).toBe("same");
    expect(updateKind("v5.6.0", "5.9.2")).toBe("minor");
    expect(updateKind("not-a-version", "1.0.0")).toBe("unknown");
    expect(
      updateKind("7.0.0-dev.20260514.1", "7.0.0-dev.20260707.2"),
    ).toBe("prerelease");
    expect(updateKind("1.0.0-rc.1", "1.0.0")).toBe("prerelease");
  });

  it("summarises audit counts without implying a clean scan when empty", () => {
    // UPDATED: a bare zero used to read as "No known vulnerabilities", which
    // claimed a clean scan even when no scanner had run. Absence of the ran
    // signal now fails closed to "Audit did not run".
    expect(
      formatAuditCounts({ critical: 0, high: 0, moderate: 0, low: 0, total: 0 }),
    ).toBe("Audit did not run");
    expect(
      formatAuditCounts(
        { critical: 0, high: 0, moderate: 0, low: 0, total: 0 },
        { ran: false },
      ),
    ).toBe("Audit did not run");
    expect(
      formatAuditCounts(
        { critical: 0, high: 0, moderate: 0, low: 0, total: 0 },
        { complete: true, ran: true },
      ),
    ).toBe("No known vulnerabilities");
    expect(
      formatAuditCounts(
        { critical: 0, high: 0, moderate: 0, low: 0, total: 0 },
        { complete: false, ran: true },
      ),
    ).toBe("Audit incomplete");
    expect(
      formatAuditCounts({ critical: 1, high: 2, moderate: 0, low: 4, total: 7 }),
    ).toBe("1 critical · 2 high · 4 low");
  });

  it("reports unranked findings separately instead of calling them informational", () => {
    expect(
      formatAuditCounts({
        critical: 0,
        high: 0,
        moderate: 0,
        low: 0,
        unknown: 3,
        total: 3,
      }),
    ).toBe("3 unranked");
    expect(
      formatAuditCounts({
        critical: 1,
        high: 0,
        moderate: 0,
        low: 0,
        unknown: 2,
        total: 3,
      }),
    ).toBe("1 critical · 2 unranked");
  });

  /**
   * The breakdown is the only thing most readers look at, so it has to
   * account for every finding in the total. `info` was absent from the
   * parameter type entirely, so TypeScript never noticed that informational
   * findings were counted into `total` and then dropped from the summary —
   * the Rust side pins exactly this shape in `AuditSummary::from_vulns`
   * (critical 1, unknown 1, info 1, total 3).
   */
  it("accounts for every finding in the total, informational ones included", () => {
    expect(
      formatAuditCounts({
        critical: 1,
        high: 0,
        moderate: 0,
        low: 0,
        info: 1,
        unknown: 1,
        total: 3,
      }),
    ).toBe("1 critical · 1 info · 1 unranked");
  });

  /**
   * Derived rather than spot-checked: whatever buckets exist, the numbers the
   * summary prints must add up to the total it is summarising. A future
   * severity bucket that nobody wires into the parts list shows up here as a
   * sum mismatch instead of silently vanishing from the UI.
   */
  it("prints a breakdown that sums to the total, for every bucket combination", () => {
    const buckets = ["critical", "high", "moderate", "low", "info", "unknown"] as const;
    // 2^6 subsets, each bucket carrying a distinct count so a dropped bucket
    // cannot be masked by an equal one elsewhere.
    for (let mask = 1; mask < 1 << buckets.length; mask += 1) {
      const summary = {
        critical: 0,
        high: 0,
        moderate: 0,
        low: 0,
        info: 0,
        unknown: 0,
        total: 0,
      };
      buckets.forEach((bucket, index) => {
        if (mask & (1 << index)) {
          summary[bucket] = index + 1;
          summary.total += index + 1;
        }
      });
      const rendered = formatAuditCounts(summary, { complete: true, ran: true });
      const printed = [...rendered.matchAll(/(\d+)\s/g)].reduce(
        (sum, match) => sum + Number(match[1]),
        0,
      );
      expect(printed, `mask ${mask} rendered ${rendered}`).toBe(summary.total);
    }
  });

  /**
   * A total larger than the buckets explain means the backend grew a bucket
   * this formatter does not know about. Saying so is the honest outcome;
   * printing only the buckets it recognises understates the finding count.
   */
  it("names the remainder when the buckets do not explain the total", () => {
    expect(
      formatAuditCounts({
        critical: 1,
        high: 0,
        moderate: 0,
        low: 0,
        info: 0,
        unknown: 0,
        total: 4,
      }),
    ).toBe("1 critical · 3 unclassified");
  });

  it("ranks unrated severities as info, not alarming", () => {
    expect(normalizeSeverity("unknown")).toBe("info");
  });
});

describe("health format — audit coverage honesty (regression)", () => {
  it("never renders a known-incomplete audit as a bare finding count", () => {
    // A capped/partial scan that happens to have findings must still say so.
    // Previously `complete` was consulted only when total === 0, so an
    // incomplete scan with findings rendered identically to a full one.
    const summary = { critical: 1, high: 2, moderate: 0, low: 4, total: 7 };
    const incomplete = formatAuditCounts(summary, { complete: false, ran: true });
    const complete = formatAuditCounts(summary, { complete: true, ran: true });

    expect(complete).toBe("1 critical · 2 high · 4 low");
    expect(incomplete).not.toBe(complete);
    expect(incomplete).toContain("1 critical");
    expect(incomplete).toMatch(/incomplete/i);
  });

  it("keeps the bare count when the caller states no coverage opinion", () => {
    // Callers that pass no options get the unchanged legacy rendering.
    expect(
      formatAuditCounts({ critical: 1, high: 2, moderate: 0, low: 4, total: 7 }),
    ).toBe("1 critical · 2 high · 4 low");
  });
});

describe("dependabotBadgeClass — severity casing (regression)", () => {
  it("ranks GitHub severities case-insensitively, as the Rust parser does", () => {
    // github/mod.rs passes `security_vulnerability.severity` through verbatim
    // and only lowercases for ranking, so "HIGH"/"Critical" reach the UI.
    const lower = dependabotBadgeClass([{ severity: "high" }]);
    expect(lower).toBe("text-danger");
    expect(dependabotBadgeClass([{ severity: "HIGH" }])).toBe(lower);
    expect(dependabotBadgeClass([{ severity: "Critical" }])).toBe(lower);
    expect(dependabotBadgeClass([{ severity: " high " }])).toBe(lower);
  });

  it("maps GitHub's 'medium' onto the moderate tier and leaves the rest muted", () => {
    expect(dependabotBadgeClass([{ severity: "medium" }])).toBe("text-warn");
    expect(dependabotBadgeClass([{ severity: "MEDIUM" }])).toBe("text-warn");
    expect(dependabotBadgeClass([{ severity: "low" }])).toBe("text-info");
    expect(dependabotBadgeClass([{ severity: "" }])).toBe("text-info");
    expect(dependabotBadgeClass([])).toBe("");
  });

  it("maps CodeQL rule.severity onto the npm/GitHub tiers the rest of Health uses", () => {
    expect(normalizeSeverity("error")).toBe("high");
    expect(normalizeSeverity("ERROR")).toBe("high");
    expect(normalizeSeverity("warning")).toBe("moderate");
    expect(normalizeSeverity("NOTE")).toBe("info");
    expect(normalizeSeverity("none")).toBe("info");
    expect(dependabotBadgeClass([{ severity: "error" }])).toBe("text-danger");
    expect(dependabotBadgeClass([{ severity: "warning" }])).toBe("text-warn");
  });

  it("takes the worst severity in the list, not the first", () => {
    expect(
      dependabotBadgeClass([{ severity: "low" }, { severity: "CRITICAL" }]),
    ).toBe("text-danger");
  });
});

describe("health tone presentation", () => {
  const tones: HealthTone[] = ["clear", "note", "unknown", "warn", "critical"];

  it("gives every tone its own accessible label", () => {
    expect(new Set(tones.map(toneLabel)).size).toBe(tones.length);
  });

  it("never renders a check that could not run like one that came back clear", () => {
    expect(toneLabel("unknown")).toBe("not established");
    expect(toneLabel("unknown")).not.toBe(toneLabel("clear"));
  });
});

describe("formatAuditCoverage", () => {
  it("says nothing when no census was sent or nothing was found to audit", () => {
    expect(formatAuditCoverage(undefined)).toBeNull();
    expect(formatAuditCoverage({ found: 0, audited: 0, unaudited: [] })).toBeNull();
  });

  it("prints both numbers, and names what was not audited", () => {
    expect(formatAuditCoverage({ found: 3, audited: 3, unaudited: [] })).toBe("3 of 3 audited");
    expect(
      formatAuditCoverage({ found: 3, audited: 1, unaudited: ["cargo:Cargo.lock", "go:go.mod"] }),
    ).toBe("1 of 3 audited; not audited: cargo:Cargo.lock, go:go.mod");
  });

  it("never reads a shortfall as complete when the names are missing", () => {
    expect(formatAuditCoverage({ found: 2, audited: 1, unaudited: [] })).toBe(
      "1 of 2 audited; not audited: unknown",
    );
  });

  it("bounds the list and strips control characters from target paths", () => {
    const unaudited = Array.from({ length: 8 }, (_, i) => `npm:pkg${i}\nINJECTED/package-lock.json`);
    const line = formatAuditCoverage({ found: 9, audited: 1, unaudited }) ?? "";
    expect(line).not.toContain("\n");
    expect(line).toContain("1 of 9 audited");
    expect(line).toContain("and 3 more");
  });
});

describe("severityLabel", () => {
  it("prints one case for the three vocabularies on the page", () => {
    // GitHub says HIGH, the local audit says high, CodeQL says warning.
    expect(severityLabel("HIGH")).toBe("High");
    expect(severityLabel("high")).toBe("High");
    expect(severityLabel(" Moderate ")).toBe("Moderate");
    expect(severityLabel("warning")).toBe("Warning");
  });

  it("changes the case only: it keeps the source's own word", () => {
    // normalizeSeverity maps warning to moderate for ranking; a label that did
    // the same would show a word the reader cannot search for.
    expect(severityLabel("warning")).not.toBe("Moderate");
    expect(severityLabel("error")).toBe("Error");
  });

  it("calls a missing severity unranked, never a guess", () => {
    expect(severityLabel("")).toBe("Unranked");
    expect(severityLabel("   ")).toBe("Unranked");
    expect(severityLabel(null)).toBe("Unranked");
    expect(severityLabel(undefined)).toBe("Unranked");
  });
});
