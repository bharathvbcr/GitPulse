import { describe, expect, it } from "vitest";
import { badgedIconLabel, extendVisibleLabel } from "./accessibleLabel";

describe("extendVisibleLabel", () => {
  it("returns the trimmed visible label when context is omitted or blank", () => {
    expect(extendVisibleLabel("Copy prompt")).toBe("Copy prompt");
    expect(extendVisibleLabel("  Copy prompt  ")).toBe("Copy prompt");
    expect(extendVisibleLabel("Copy prompt", "")).toBe("Copy prompt");
    expect(extendVisibleLabel("Copy prompt", "   ")).toBe("Copy prompt");
  });

  it("prefixes the returned accessible name with the exact visible label", () => {
    expect(extendVisibleLabel("Copy prompt", "for coverage agent")).toBe("Copy prompt for coverage agent");
    expect(extendVisibleLabel("Turns", "— agent checkpoints")).toBe("Turns — agent checkpoints");
    expect(extendVisibleLabel("Show parent terminal", "for claude-1, which sub-1 runs under")).toBe(
      "Show parent terminal for claude-1, which sub-1 runs under",
    );
  });

  it("trims surrounding whitespace on both inputs", () => {
    expect(extendVisibleLabel("  Run  ", "  in Claude Code  ")).toBe("Run in Claude Code");
  });

  it("returns context when visibleLabel is empty", () => {
    expect(extendVisibleLabel("", "fallback label")).toBe("fallback label");
  });
});

describe("badgedIconLabel", () => {
  it("returns the base label alone when count is zero, negative, or non-finite", () => {
    expect(badgedIconLabel("Open Diagnostics", 0, "error")).toBe("Open Diagnostics");
    expect(badgedIconLabel("Inbox", -2, "unread notification")).toBe("Inbox");
    expect(badgedIconLabel("Archive", Number.NaN, "archived task")).toBe("Archive");
    expect(badgedIconLabel("Archive", Number.POSITIVE_INFINITY, "archived task")).toBe("Archive");
  });

  it("uses the singular unit when count is 1", () => {
    expect(badgedIconLabel("Open Diagnostics", 1, "error")).toBe("Open Diagnostics, 1 error");
    expect(badgedIconLabel("Inbox", 1, "unread notification")).toBe("Inbox, 1 unread notification");
    expect(badgedIconLabel("Archive", 1, "entry", "entries")).toBe("Archive, 1 entry");
  });

  it("pluralizes by appending 's' by default or using the custom plural form", () => {
    expect(badgedIconLabel("Open Diagnostics", 3, "error")).toBe("Open Diagnostics, 3 errors");
    expect(badgedIconLabel("Inbox", 12, "unread notification")).toBe("Inbox, 12 unread notifications");
    expect(badgedIconLabel("Archive", 4, "entry", "entries")).toBe("Archive, 4 entries");
  });

  it("trims whitespace around label and unit arguments", () => {
    expect(badgedIconLabel("  Open Diagnostics  ", 2, "  error  ")).toBe("Open Diagnostics, 2 errors");
  });
});
