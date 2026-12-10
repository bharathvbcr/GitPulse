import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import SplitHandle from "../components/SplitHandle.svelte";
import {
  clampSplitValue,
  defaultSplitPresets,
  formatSplitAnnouncement,
  isPresetActive,
} from "./splitHandle";

describe("splitHandle helpers", () => {
  it("clamps values into [min, max] and handles inverted or non-finite inputs", () => {
    expect(clampSplitValue(280, 200, 480)).toBe(280);
    expect(clampSplitValue(120, 200, 480)).toBe(200);
    expect(clampSplitValue(600, 200, 480)).toBe(480);
    expect(clampSplitValue(300, 480, 200)).toBe(300);
    expect(clampSplitValue(Number.NaN, 200, 480)).toBe(200);
  });

  it("generates three in-range presets for vertical and horizontal orientations", () => {
    const vertical = defaultSplitPresets("vertical", 200, 480, 280);
    expect(vertical.map((p) => p.label)).toEqual(["Compact", "Default", "Wide"]);
    expect(vertical[1].value).toBe(280);
    expect(vertical[0].value).toBeGreaterThanOrEqual(200);
    expect(vertical[0].value).toBeLessThan(280);
    expect(vertical[2].value).toBeGreaterThan(280);
    expect(vertical[2].value).toBeLessThanOrEqual(480);

    const horizontal = defaultSplitPresets("horizontal", 140, 600, 260);
    expect(horizontal.map((p) => p.label)).toEqual(["Compact", "Default", "Tall"]);
    expect(horizontal[1].value).toBe(260);
    expect(horizontal[0].value).toBeLessThan(260);
    expect(horizontal[2].value).toBeGreaterThan(260);
  });

  it("matches active presets within 1 unit for rounded percentages", () => {
    expect(isPresetActive(50, 50)).toBe(true);
    expect(isPresetActive(50.4, 50)).toBe(true);
    expect(isPresetActive(49, 50)).toBe(true);
    expect(isPresetActive(45, 50)).toBe(false);
  });

  it("formats concise live-region announcements stripping parenthetical hints", () => {
    expect(formatSplitAnnouncement("Resize sidebar", 320, "px")).toBe("Resize sidebar: 320px");
    expect(
      formatSplitAnnouncement("Resize HTML code and preview panes (double-click to reset)", 55, "%"),
    ).toBe("Resize HTML code and preview panes: 55%");
  });
});

describe("SplitHandle component", () => {
  it("renders a focusable separator, single-pointer trigger button, and status region", () => {
    const { body } = render(SplitHandle, {
      props: {
        orientation: "vertical",
        label: "Resize sidebar",
        value: 280,
        min: 200,
        max: 480,
        defaultValue: 280,
        onValueChange: () => {},
      },
    });
    expect(body).toContain('role="separator"');
    expect(body).toContain('tabindex="0"');
    expect(body).toContain('aria-orientation="vertical"');
    expect(body).toContain('aria-label="Resize sidebar"');
    expect(body).toContain('aria-valuemin="200"');
    expect(body).toContain('aria-valuemax="480"');
    expect(body).toContain('aria-valuenow="280"');
    expect(body).toContain('aria-haspopup="dialog"');
    expect(body).toContain('aria-expanded="false"');
    expect(body).toContain('role="status"');
    expect(body).toContain('aria-live="polite"');
  });

  it("compiles SplitHandle and SplitHandlePopover with zero accessibility warnings", () => {
    for (const rel of ["../components/SplitHandle.svelte", "../components/SplitHandlePopover.svelte"]) {
      const source = readFileSync(new URL(rel, import.meta.url), "utf8");
      const { warnings } = compile(source, { filename: rel, generate: "client" });
      const a11yWarnings = warnings.filter((w) => w.code.startsWith("a11y"));
      expect(a11yWarnings, `${rel} had a11y warnings`).toEqual([]);
    }
  });
});
