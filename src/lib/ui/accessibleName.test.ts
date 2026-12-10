import { describe, expect, it } from "vitest";
import {
  accessibleName,
  formatLabelInName,
  formatMetricLabel,
  hasLabelInName,
  normalizeAccessibleText,
  startsWithVisibleLabel,
  visibleLabel,
} from "./accessibleName";

describe("visibleLabel", () => {
  it("joins visible tokens with single spaces and drops empty/falsey entries", () => {
    expect(visibleLabel("Dock", "Shell", 1)).toBe("Dock Shell 1");
    expect(visibleLabel("Dock", null, undefined, false, "", "  ", 2)).toBe("Dock 2");
    expect(visibleLabel("  M ", 5, " Modified  ")).toBe("M 5 Modified");
  });

  it("collapses internal whitespace inside tokens", () => {
    expect(visibleLabel("Cloud  ·   Claude\nSonnet")).toBe("Cloud · Claude Sonnet");
  });
});

describe("accessibleName", () => {
  it("starts with the exact visible label before trailing context", () => {
    expect(accessibleName("Shell", "new session type")).toBe("Shell, new session type");
    expect(accessibleName("13px", "reset terminal text size")).toBe(
      "13px, reset terminal text size",
    );
    expect(accessibleName("a1b2c3d", "copy full SHA")).toBe("a1b2c3d, copy full SHA");
  });

  it("joins multiple visible tokens without inserting punctuation between them", () => {
    expect(accessibleName(["Dock", "Shell", 1], "1 session")).toBe("Dock Shell 1, 1 session");
    expect(accessibleName(["Dock", "Shell", 2], "2 sessions")).toBe("Dock Shell 2, 2 sessions");
    expect(accessibleName(["Dock", null, false])).toBe("Dock");
    expect(accessibleName(["M", 5, "Modified"])).toBe("M 5 Modified");
    expect(accessibleName(["Manvi", "Not checked"], "policy checks connected")).toBe(
      "Manvi Not checked, policy checks connected",
    );
  });

  it("joins multiple context entries with commas and handles empty visible text", () => {
    expect(accessibleName("25% 12% 18G", ["host metrics", "normal"])).toBe(
      "25% 12% 18G, host metrics, normal",
    );
    expect(accessibleName("", "Host metrics")).toBe("Host metrics");
    expect(accessibleName([null, undefined, false], "Fallback")).toBe("Fallback");
    expect(accessibleName("Dock", [null, "", false])).toBe("Dock");
  });
});

describe("normalizeAccessibleText, hasLabelInName, and startsWithVisibleLabel", () => {
  it("normalizes case, punctuation, and whitespace", () => {
    expect(normalizeAccessibleText("Manvi, Automatic · chat")).toBe("manvi automatic chat");
    expect(normalizeAccessibleText("25%  12%  18G  54°  180G")).toBe("25 12 18g 54 180g");
  });

  it("validates label-in-name parity and flags mismatched overrides", () => {
    expect(hasLabelInName("Dock Shell 1", "Dock Shell 1, 1 session")).toBe(true);
    expect(startsWithVisibleLabel("Dock Shell 1", "Dock Shell 1, 1 session")).toBe(true);

    expect(hasLabelInName("M 5", "M 5 Modified")).toBe(true);
    expect(startsWithVisibleLabel("M 5", "M 5 Modified")).toBe(true);
    expect(startsWithVisibleLabel("M 5 Modified", "M 5 Modified")).toBe(true);

    expect(hasLabelInName("13px", "Reset terminal text size")).toBe(false);
    expect(startsWithVisibleLabel("13px", "Reset terminal text size")).toBe(false);

    expect(hasLabelInName("a1b2c3d", "Copy commit SHA")).toBe(false);
    expect(startsWithVisibleLabel("a1b2c3d", "Copy commit SHA")).toBe(false);

    expect(hasLabelInName("M 5", "Modified (5)")).toBe(false);
    expect(startsWithVisibleLabel("Dock Shell 1", "Dock, Shell")).toBe(false);
  });

  it("treats icon-only controls with empty visible text as passing", () => {
    expect(hasLabelInName("", "Close dialog")).toBe(true);
    expect(startsWithVisibleLabel("   ", "Close dialog")).toBe(true);
  });
});

describe("formatLabelInName", () => {
  it("prefixes the exact visible text before any disambiguating suffix", () => {
    expect(formatLabelInName("Waylode", "choose repository")).toBe("Waylode choose repository");
    expect(formatLabelInName("GitPulse", "choose repository")).toBe("GitPulse choose repository");
    expect(formatLabelInName("Turns", "checkpoints")).toBe("Turns checkpoints");
    expect(formatLabelInName("Copy prompt", "for health agent")).toBe("Copy prompt for health agent");
    expect(formatLabelInName("Copied", "for health agent")).toBe("Copied for health agent");
  });

  it("returns the visible text alone when suffix is omitted, empty, or whitespace", () => {
    expect(formatLabelInName("Archive")).toBe("Archive");
    expect(formatLabelInName("Archive", undefined)).toBe("Archive");
    expect(formatLabelInName("Archive", null)).toBe("Archive");
    expect(formatLabelInName("Archive", "")).toBe("Archive");
    expect(formatLabelInName("Archive", "   ")).toBe("Archive");
  });

  it("includes numeric tallies after the base label when present", () => {
    expect(formatLabelInName("Archive", "34")).toBe("Archive 34");
    expect(formatLabelInName("Inbox", "2")).toBe("Inbox 2");
  });

  it("trims surrounding whitespace while preserving the visible text verbatim at the start", () => {
    const label = formatLabelInName("  Copy prompt  ", "  for health agent  ");
    expect(label).toBe("Copy prompt for health agent");
    expect(label.startsWith("Copy prompt")).toBe(true);
  });

  it("falls back to suffix when visibleText is empty", () => {
    expect(formatLabelInName("", "choose repository")).toBe("choose repository");
    expect(formatLabelInName("   ", "   ")).toBe("");
  });
});

describe("formatMetricLabel", () => {
  it("places the visible metric label before its numeric value", () => {
    expect(formatMetricLabel("Changed", 12)).toBe("Changed 12");
    expect(formatMetricLabel("Staged", 4)).toBe("Staged 4");
    expect(formatMetricLabel("Conflicts", 0)).toBe("Conflicts 0");
    expect(formatMetricLabel("Stashes", 2)).toBe("Stashes 2");
  });

  it("uses unknown when the metric value is null, undefined, or empty", () => {
    expect(formatMetricLabel("Changed", null)).toBe("Changed unknown");
    expect(formatMetricLabel("Stashes", undefined)).toBe("Stashes unknown");
    expect(formatMetricLabel("Conflicts", "")).toBe("Conflicts unknown");
  });

  it("always starts with the exact visible metric label", () => {
    for (const [label, value] of [
      ["Changed", 12],
      ["Staged", 0],
      ["Conflicts", null],
      ["Stashes", "3"],
    ] as const) {
      expect(formatMetricLabel(label, value).startsWith(label)).toBe(true);
    }
  });
});
