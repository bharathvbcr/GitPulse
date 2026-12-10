import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { buildMobileAppConfig } from "../app.config";

const MOBILE_ROOT = path.resolve(__dirname, "..");

function readMobileFile(relPath: string): string {
  return fs.readFileSync(path.join(MOBILE_ROOT, relPath), "utf8");
}

function relativeLuminance(hex: string): number {
  const clean = hex.replace("#", "");
  const [r, g, b] = [0, 2, 4].map((offset) => {
    const channel = parseInt(clean.slice(offset, offset + 2), 16) / 255;
    return channel <= 0.03928
      ? channel / 12.92
      : Math.pow((channel + 0.055) / 1.055, 2.4);
  });
  return 0.2126 * r! + 0.7152 * g! + 0.0722 * b!;
}

function contrastRatio(fgHex: string, bgHex: string): number {
  const l1 = relativeLuminance(fgHex);
  const l2 = relativeLuminance(bgHex);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

describe("Mobile layout, safe-area, keyboard, nested diff, typography, touch-target, and contrast fixes", () => {
  it("configures android.softwareKeyboardLayoutMode to resize while preserving Opus invariants", () => {
    const cfg = buildMobileAppConfig({});
    expect(cfg.android?.softwareKeyboardLayoutMode).toBe("resize");
    expect(cfg.newArchEnabled).toBe(true);
    expect(cfg.android?.permissions).not.toContain("android.permission.USE_FULL_SCREEN_INTENT");
  });

  it("consumes useSafeAreaInsets in all five route screens and PtyAccessoryBar", () => {
    const files = [
      "app/index.tsx",
      "app/pair.tsx",
      "app/sessions/[key].tsx",
      "app/approvals/[ticketId].tsx",
      "app/pty/[sessionKey].tsx",
      "src/components/PtyAccessoryBar.tsx",
    ];
    for (const file of files) {
      const src = readMobileFile(file);
      expect(src, `${file} must import useSafeAreaInsets`).toContain("useSafeAreaInsets");
      expect(src, `${file} must call useSafeAreaInsets()`).toMatch(/useSafeAreaInsets\s*\(/);
    }
  });

  it("wraps pair.tsx and sessions/[key].tsx in KeyboardAvoidingView with keyboardShouldPersistTaps='handled'", () => {
    for (const file of ["app/pair.tsx", "app/sessions/[key].tsx"]) {
      const src = readMobileFile(file);
      expect(src).toContain("<KeyboardAvoidingView");
      expect(src).toContain('keyboardShouldPersistTaps="handled"');
    }
  });

  it("enables nestedScrollEnabled on DiffHunkList and SessionDetailScreen and removes fixed height: 360", () => {
    const diffSrc = readMobileFile("src/components/DiffHunkList.tsx");
    expect(diffSrc).toContain("nestedScrollEnabled");
    expect(diffSrc).toContain("useWindowDimensions");
    expect(diffSrc).not.toMatch(/height:\s*360\b/);

    const sessionSrc = readMobileFile("app/sessions/[key].tsx");
    expect(sessionSrc).toContain("nestedScrollEnabled");
  });

  it("replaces all hardcoded Courier fontFamily declarations with platform monospace token", () => {
    const tokensSrc = readMobileFile("src/theme/tokens.ts");
    expect(tokensSrc).toContain('ios: "Menlo"');
    expect(tokensSrc).toContain('android: "monospace"');

    const affectedFiles = [
      "app/index.tsx",
      "app/pair.tsx",
      "app/sessions/[key].tsx",
      "app/approvals/[ticketId].tsx",
      "src/components/DiffHunkList.tsx",
      "src/components/PtyAccessoryBar.tsx",
      "src/components/BlastRadiusCard.tsx",
      "src/components/SteeringBar.tsx",
    ];
    for (const file of affectedFiles) {
      const src = readMobileFile(file);
      expect(src, `${file} must not hardcode fontFamily: "Courier"`).not.toMatch(
        /fontFamily:\s*["']Courier["']/,
      );
      expect(src, `${file} should use fonts.mono`).toContain("fonts.mono");
    }
  });

  it("adds narrow-screen wrapping/truncation guards to horizontal rows", () => {
    const indexSrc = readMobileFile("app/index.tsx");
    expect(indexSrc).toContain("flexShrink: 1");
    expect(indexSrc).toContain('flexWrap: "wrap"');
    expect(indexSrc).toContain("numberOfLines={1}");

    const probeGapSrc = readMobileFile("src/components/ProbeGapCard.tsx");
    expect(probeGapSrc).toContain('flexWrap: "wrap"');
    expect(probeGapSrc).toContain("flexShrink: 1");
    expect(probeGapSrc).toContain("numberOfLines={1}");

    const subagentSrc = readMobileFile("src/components/SubagentTree.tsx");
    expect(subagentSrc).toContain("flexShrink: 1");
    expect(subagentSrc).toContain("numberOfLines={1}");

    const blastSrc = readMobileFile("src/components/BlastRadiusCard.tsx");
    expect(blastSrc).toContain('flexWrap: "wrap"');
    expect(blastSrc).toContain("flexShrink: 1");
  });

  it("enforces >= 44pt/48dp touch targets and WCAG AA >= 4.5:1 button contrast", () => {
    const tokensSrc = readMobileFile("src/theme/tokens.ts");
    expect(tokensSrc).toContain("ios: 44");
    expect(tokensSrc).toContain("android: 48");

    // Verify all remediated contrast pairs pass WCAG AA 4.5:1
    expect(contrastRatio("#F8FAFC", "#1E293B")).toBeGreaterThanOrEqual(4.5); // relockBtn
    expect(contrastRatio("#090D16", "#38BDF8")).toBeGreaterThanOrEqual(4.5); // cyan buttons
    expect(contrastRatio("#090D16", "#22C55E")).toBeGreaterThanOrEqual(4.5); // green buttons
    expect(contrastRatio("#090D16", "#EF4444")).toBeGreaterThanOrEqual(4.5); // danger button
    expect(contrastRatio("#090D16", "#F59E0B")).toBeGreaterThanOrEqual(4.5); // warning unlockBtn

    const ptySrc = readMobileFile("app/pty/[sessionKey].tsx");
    expect(ptySrc).toContain("styles.relockBtnText");
    expect(ptySrc).toMatch(/relockBtnText:\s*\{\s*color:\s*colors\.text/);

    const pairSrc = readMobileFile("app/pair.tsx");
    expect(pairSrc).toMatch(/btnTextDark:\s*\{\s*color:\s*colors\.bg/);

    const steeringSrc = readMobileFile("src/components/SteeringBar.tsx");
    expect(steeringSrc).toMatch(/btnTextDark:\s*\{[^}]*color:\s*colors\.bg/);

    const approvalSrc = readMobileFile("app/approvals/[ticketId].tsx");
    expect(approvalSrc).toMatch(/launchBtnText:\s*\{\s*color:\s*colors\.bg/);
  });
});
