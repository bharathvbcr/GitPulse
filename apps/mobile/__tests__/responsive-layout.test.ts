import fs from "node:fs";
import path from "node:path";
import { describe, expect, it, vi } from "vitest";
import { buildMobileAppConfig } from "../app.config";

vi.mock("@shopify/flash-list", () => ({
  FlashList: () => null,
}));

vi.mock("react-native-safe-area-context", () => ({
  useSafeAreaInsets: () => ({ top: 0, right: 0, bottom: 0, left: 0 }),
}));

vi.mock("react-native", () => ({
  Platform: {
    OS: "ios",
    select: <T,>(spec: { ios?: T; android?: T; default?: T }) =>
      spec.ios ?? spec.default,
  },
  StyleSheet: {
    create: <T,>(styles: T) => styles,
    flatten: (style: unknown) => style,
  },
}));

const MOBILE_ROOT = path.resolve(__dirname, "..");

function hexToRelativeLuminance(hex: string): number {
  const clean = hex.replace("#", "");
  const r = Number.parseInt(clean.slice(0, 2), 16) / 255;
  const g = Number.parseInt(clean.slice(2, 4), 16) / 255;
  const b = Number.parseInt(clean.slice(4, 6), 16) / 255;
  const linearize = (c: number) =>
    c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  return 0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b);
}

function contrastRatio(fgHex: string, bgHex: string): number {
  const l1 = hexToRelativeLuminance(fgHex);
  const l2 = hexToRelativeLuminance(bgHex);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

function collectTsFiles(dir: string): string[] {
  const results: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...collectTsFiles(full));
    } else if (entry.isFile() && /\.(ts|tsx)$/.test(entry.name)) {
      results.push(full);
    }
  }
  return results;
}

describe("Responsive mobile layout, safe areas, keyboard config, and accessibility", () => {
  it("sets android.softwareKeyboardLayoutMode to resize while preserving security invariants", () => {
    const cfg = buildMobileAppConfig({});
    expect(cfg.android?.softwareKeyboardLayoutMode).toBe("resize");
    expect(cfg.newArchEnabled).toBe(true);
    expect(cfg.android?.permissions).not.toContain("android.permission.USE_FULL_SCREEN_INTENT");
  });

  it("provides WCAG AA >= 4.5:1 contrast for accent, success, warning, and relock button pairs", async () => {
    const { colors, fonts, touchTargets } = await import("../src/theme/tokens");

    expect(contrastRatio(colors.onAccent, colors.accent)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(colors.onSuccess, colors.success)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(colors.text, colors.surfaceElevated)).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio(colors.bg, colors.warning)).toBeGreaterThanOrEqual(4.5);

    expect(fonts.mono).toBe("Menlo");
    expect(touchTargets.minHeight).toBeGreaterThanOrEqual(44);
  });

  it("has zero hardcoded fontFamily: 'Courier' occurrences in apps/mobile/app and apps/mobile/src", () => {
    const files = [
      ...collectTsFiles(path.join(MOBILE_ROOT, "app")),
      ...collectTsFiles(path.join(MOBILE_ROOT, "src")),
    ];

    const offenders: string[] = [];
    for (const file of files) {
      const content = fs.readFileSync(file, "utf8");
      if (/fontFamily\s*:\s*["']Courier["']/.test(content)) {
        offenders.push(path.relative(MOBILE_ROOT, file));
      }
    }
    expect(offenders).toEqual([]);
  });

  it("wraps all five mobile routes in ScreenContainer and applies insets to PtyAccessoryBar", () => {
    const routes = [
      "app/index.tsx",
      "app/pair.tsx",
      "app/sessions/[key].tsx",
      "app/approvals/[ticketId].tsx",
      "app/pty/[sessionKey].tsx",
    ];
    for (const rel of routes) {
      const src = fs.readFileSync(path.join(MOBILE_ROOT, rel), "utf8");
      expect(src, `${rel} should use ScreenContainer`).toContain("ScreenContainer");
    }

    const screenContainerSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/components/ScreenContainer.tsx"),
      "utf8",
    );
    expect(screenContainerSrc).toContain("useSafeAreaInsets");
    expect(screenContainerSrc).toContain("KeyboardAvoidingView");
    expect(screenContainerSrc).toContain('Platform.OS === "ios" ? "padding" : "height"');

    const ptyBarSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/components/PtyAccessoryBar.tsx"),
      "utf8",
    );
    expect(ptyBarSrc).toContain("useSafeAreaInsets");
    expect(ptyBarSrc).toContain("insets.bottom");
    expect(ptyBarSrc).toContain("touchTargets.minHeight");
  });

  it("uses a single top-level FlashList without nested ScrollView on sessions/[key].tsx", () => {
    const sessionSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/sessions/[key].tsx"),
      "utf8",
    );
    expect(sessionSrc).toContain("<FlashList");
    expect(sessionSrc).toContain("ListHeaderComponent");
    expect(sessionSrc).toContain("keyboardAvoiding");
    expect(sessionSrc).toContain('keyboardShouldPersistTaps="handled"');
    expect(sessionSrc).not.toContain("<ScrollView");
  });

  it("enables keyboardAvoiding and keyboardShouldPersistTaps on pair.tsx and high-contrast relockBtn on pty/[sessionKey].tsx", () => {
    const pairSrc = fs.readFileSync(path.join(MOBILE_ROOT, "app/pair.tsx"), "utf8");
    expect(pairSrc).toContain("keyboardAvoiding");
    expect(pairSrc).toContain('keyboardShouldPersistTaps="handled"');
    expect(pairSrc).toContain("colors.onAccent");
    expect(pairSrc).toContain("colors.onSuccess");

    const ptySrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/pty/[sessionKey].tsx"),
      "utf8",
    );
    expect(ptySrc).toContain("relockBtnText");
    expect(ptySrc).toMatch(/relockBtnText:\s*\{[^}]*color:\s*colors\.text/);
  });

  it("flattenDiffFiles produces file-header rows followed by parsed unified diff lines", async () => {
    const { flattenDiffFiles } = await import("../src/components/DiffHunkList");
    const rows = flattenDiffFiles([
      {
        path: "src/components/DiffHunkList.tsx",
        additions: 2,
        deletions: 1,
        unified_diff: [
          "@@ -10,3 +10,4 @@ export function DiffHunkList() {",
          " const a = 1;",
          "-const b = 2;",
          "+const b = 3;",
          "+const c = 4;",
        ].join("\n"),
      },
    ]);

    expect(rows[0]).toEqual({
      kind: "file-header",
      id: "file-header:src/components/DiffHunkList.tsx",
      path: "src/components/DiffHunkList.tsx",
      additions: 2,
      deletions: 1,
    });
    expect(rows.slice(1).every((r) => r.kind === "line")).toBe(true);
    expect(rows.length).toBe(6);
  });

  it("preserves caller shorthand padding in ScreenContainer when safe-area insets are zero or non-zero", async () => {
    const { computeOuterInsetStyle } = await import("../src/components/ScreenContainer");

    // Zero insets must not emit explicit 0 edge paddings that override shorthand `padding: 24`.
    expect(
      computeOuterInsetStyle(
        { padding: 24 },
        { top: 0, right: 0, bottom: 0, left: 0 },
        ["left", "right", "bottom"],
        false,
      ),
    ).toEqual({});

    // Non-zero insets add onto caller-provided padding on selected edges only.
    expect(
      computeOuterInsetStyle(
        { padding: 24 },
        { top: 47, right: 44, bottom: 34, left: 44 },
        ["left", "right", "bottom"],
        false,
      ),
    ).toEqual({
      paddingLeft: 68,
      paddingRight: 68,
      paddingBottom: 58,
    });

    // When `scroll` is true, bottom inset stays on the ScrollView contentContainerStyle path.
    expect(
      computeOuterInsetStyle(
        { paddingHorizontal: 16 },
        { top: 0, right: 10, bottom: 34, left: 10 },
        ["left", "right", "bottom"],
        true,
      ),
    ).toEqual({
      paddingLeft: 26,
      paddingRight: 26,
    });
  });

  it("bounds docked SteeringBar height with internal scrolling and keeps a minimum list height", () => {
    const steeringSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "src/components/SteeringBar.tsx"),
      "utf8",
    );
    expect(steeringSrc).toContain("maxHeight:");
    expect(steeringSrc).toContain("<ScrollView");
    expect(steeringSrc).toContain('keyboardShouldPersistTaps="handled"');

    const sessionSrc = fs.readFileSync(
      path.join(MOBILE_ROOT, "app/sessions/[key].tsx"),
      "utf8",
    );
    expect(sessionSrc).toMatch(/listWrap:\s*\{[^}]*minHeight:/);
  });
});
