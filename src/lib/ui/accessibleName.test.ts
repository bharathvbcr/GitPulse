import { describe, expect, it } from "vitest";
import {
  accessibleName,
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
