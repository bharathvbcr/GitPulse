import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { buildMobileAppConfig } from "../app.config";
import { summarizeDiffFiles } from "../src/diff/mobileDiff";
import {
  BUTTON_VARIANTS,
  CHIP_PALETTE,
  MIN_TOUCH_TARGET_ANDROID,
  MIN_TOUCH_TARGET_IOS,
  getMinTouchTargetHeight,
  getMonoFontFamily,
} from "../src/ui/constants";

const MOBILE_ROOT = path.resolve(__dirname, "..");

function parseHexRgb(hex: string): [number, number, number] {
  const clean = hex.replace(/^#/, "");
  const r = Number.parseInt(clean.slice(0, 2), 16);
  const g = Number.parseInt(clean.slice(2, 4), 16);
  const b = Number.parseInt(clean.slice(4, 6), 16);
  return [r, g, b];
}

function relativeLuminance(hex: string): number {
  const [r, g, b] = parseHexRgb(hex).map((channel) => {
    const s = channel / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r! + 0.7152 * g! + 0.0722 * b!;
}

function wcagContrastRatio(fgHex: string, bgHex: string): number {
  const l1 = relativeLuminance(fgHex);
  const l2 = relativeLuminance(bgHex);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

function listFilesRecursive(dir: string): string[] {
  const results: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...listFilesRecursive(fullPath));
    } else if (entry.name.endsWith(".ts") || entry.name.endsWith(".tsx")) {
      results.push(fullPath);
    }
  }
  return results;
}

describe("Mobile UI kit accessibility guardrails", () => {
  it("enforces >= 44pt iOS and >= 48dp Android touch-target minimums", () => {
    expect(MIN_TOUCH_TARGET_IOS).toBeGreaterThanOrEqual(44);
    expect(MIN_TOUCH_TARGET_ANDROID).toBeGreaterThanOrEqual(48);
    expect(getMinTouchTargetHeight("ios")).toBeGreaterThanOrEqual(44);
    expect(getMinTouchTargetHeight("android")).toBeGreaterThanOrEqual(48);
  });

  it("selects platform monospace fonts (Menlo on iOS, monospace on Android)", () => {
    expect(getMonoFontFamily("ios")).toBe("Menlo");
    expect(getMonoFontFamily("android")).toBe("monospace");
    expect(getMonoFontFamily("web")).toBe("monospace");
  });

  it("satisfies WCAG AA (>= 4.5:1) contrast for every Button variant", () => {
    for (const [variant, palette] of Object.entries(BUTTON_VARIANTS)) {
      const ratio = wcagContrastRatio(palette.fg, palette.contrastBg);
      expect(ratio, `Button variant "${variant}" contrast ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(
        4.5,
      );
    }
  });

  it("satisfies WCAG AA (>= 4.5:1) contrast for Chip default and selected states", () => {
    for (const [state, palette] of Object.entries(CHIP_PALETTE)) {
      const ratio = wcagContrastRatio(palette.fg, palette.bg);
      expect(ratio, `Chip state "${state}" contrast ${ratio.toFixed(2)}:1`).toBeGreaterThanOrEqual(
        4.5,
      );
    }
  });
});

describe("Diff summary aggregation for DiffSummaryCard", () => {
  it("handles empty diff lists", () => {
    expect(summarizeDiffFiles([])).toEqual({
      fileCount: 0,
      totalAdditions: 0,
      totalDeletions: 0,
      previewPaths: [],
      hiddenFileCount: 0,
    });
  });

  it("aggregates file counts, additions, deletions, and caps preview paths", () => {
    const files = [
      { path: "DiffHunkList.tsx", additions: 20, deletions: 10 },
      { path: "PtyAccessoryBar.tsx", additions: 15, deletions: 6 },
      { path: "tokens.ts", additions: 7, deletions: 3 },
      { path: "Button.tsx", additions: 40, deletions: 0 },
      { path: "Chip.tsx", additions: 30, deletions: 0 },
      { path: "ScreenLayout.tsx", additions: 50, deletions: 0 },
    ];
    const summary = summarizeDiffFiles(files, 5);
    expect(summary.fileCount).toBe(6);
    expect(summary.totalAdditions).toBe(162);
    expect(summary.totalDeletions).toBe(19);
    expect(summary.previewPaths).toEqual([
      "DiffHunkList.tsx",
      "PtyAccessoryBar.tsx",
      "tokens.ts",
      "Button.tsx",
      "Chip.tsx",
    ]);
    expect(summary.hiddenFileCount).toBe(1);
  });
});

describe("Mobile layout, keyboard, and font regressions", () => {
  it("configures android.softwareKeyboardLayoutMode = 'resize' in app.config.ts", () => {
    const cfg = buildMobileAppConfig({});
    expect(cfg.android?.softwareKeyboardLayoutMode).toBe("resize");
  });

  it("eliminates all hardcoded Courier font references across app/ and src/", () => {
    const files = [
      ...listFilesRecursive(path.join(MOBILE_ROOT, "app")),
      ...listFilesRecursive(path.join(MOBILE_ROOT, "src")),
    ];
    for (const file of files) {
      const src = fs.readFileSync(file, "utf8");
      expect(src, `Hardcoded Courier found in ${path.relative(MOBILE_ROOT, file)}`).not.toMatch(
        /fontFamily:\s*["']Courier["']/,
      );
    }
  });

  it("routes all six screens through ScreenLayout and registers the full-screen diff route", () => {
    const layoutSrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/_layout.tsx"), "utf8");
    expect(layoutSrc).toContain('name="sessions/[key]/diff"');

    const screens = [
      "app/index.tsx",
      "app/pair.tsx",
      "app/approvals/[ticketId].tsx",
      "app/pty/[sessionKey].tsx",
      "app/sessions/[key].tsx",
      "app/sessions/[key]/diff.tsx",
    ];
    for (const relPath of screens) {
      const src = fs.readFileSync(path.join(MOBILE_ROOT, relPath), "utf8");
      expect(src, `${relPath} must use ScreenLayout`).toContain("<ScreenLayout");
    }
  });

  it("moves DiffHunkList out of SessionDetailScreen into the full-screen diff route", () => {
    const sessionDetailSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/sessions/[key].tsx"),
      "utf8",
    );
    expect(sessionDetailSrc).toContain("DiffSummaryCard");
    expect(sessionDetailSrc).not.toContain("DiffHunkList");

    const fullDiffSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/sessions/[key]/diff.tsx"),
      "utf8",
    );
    expect(fullDiffSrc).toContain("<DiffHunkList");
    expect(fullDiffSrc).toContain("scroll={false}");

    const diffListSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/components/DiffHunkList.tsx"),
      "utf8",
    );
    expect(diffListSrc).not.toContain("height: 360");
    expect(diffListSrc).toContain("useSafeAreaInsets");
    expect(diffListSrc).toContain("flex: 1");

    const ptyBarSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/components/PtyAccessoryBar.tsx"),
      "utf8",
    );
    expect(ptyBarSrc).toContain("useSafeAreaInsets");
    expect(ptyBarSrc).toContain("<Button");
  });
});
