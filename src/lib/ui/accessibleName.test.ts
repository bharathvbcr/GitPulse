import { describe, expect, it } from "vitest";
import { formatLabelInName, formatMetricLabel } from "./accessibleName";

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
