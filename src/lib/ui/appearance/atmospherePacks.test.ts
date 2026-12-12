import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  ATMOSPHERE_PACKS,
  atmospherePackById,
  fallbackUrlForPackRef,
  isWithinFestiveWindow,
  packFallbackBackdropUrl,
} from "./atmospherePacks";
import { derivedPalette, measureFloor, worstContrast } from "./materialModel";
import { DIURNAL_PHASES, THEME_SCHEMA_V2_ID, isPackBackdropRef, resolveThemePhase, validateTheme } from "./themeSchema";
import { deriveTokens, SHIPPED_CONTRAST } from "../color/derive";
import { parseHex } from "../color/oklch";

describe("curated atmosphere packs (waylode-theme/2)", () => {
  it("validates every curated pack against waylode-theme/2 with full 4-phase coverage and provenance", () => {
    expect(ATMOSPHERE_PACKS.length).toBeGreaterThanOrEqual(4);
    for (const pack of ATMOSPHERE_PACKS) {
      expect(pack.theme.schema).toBe(THEME_SCHEMA_V2_ID);
      const checked = validateTheme(pack.theme);
      expect(checked.ok, `pack ${pack.id} failed validation`).toBe(true);
      expect(pack.theme.phases).toBeDefined();
      for (const phase of DIURNAL_PHASES) {
        const phaseDef = pack.theme.phases?.[phase];
        expect(phaseDef, `${pack.id}.${phase} missing`).toBeDefined();
        expect(isPackBackdropRef(phaseDef?.backdropRef)).toBe(true);
        const resolved = resolveThemePhase(pack.theme, phase);
        expect(resolved.provenance?.author.length).toBeGreaterThan(0);
        expect(resolved.provenance?.license).toBe("CC0-1.0");
        expect(resolved.provenance?.sourceUrl.startsWith("https://")).toBe(true);
      }
    }
  });

  it("enforces WCAG AA >= 4.5:1 contrast across every phase of every curated pack via deriveTokens & measureFloor", () => {
    for (const pack of ATMOSPHERE_PACKS) {
      for (const phase of DIURNAL_PHASES) {
        const resolved = resolveThemePhase(pack.theme, phase);
        const derived = deriveTokens(
          {
            base: resolved.colors.base,
            accent: resolved.colors.accent,
            contrast: resolved.colors.contrast ?? SHIPPED_CONTRAST,
          },
          resolved.appearance,
        );
        expect(derived.ok, `${pack.id} (${phase}) deriveTokens failed`).toBe(true);
        if (!derived.ok) continue;
        const fieldBlobs = (resolved.field?.hues ?? ["#1e293b"]).map((h) => parseHex(h)!);
        const palette = derivedPalette(resolved.appearance, derived.tokens, {
          blobs: fieldBlobs,
          gain: (resolved.appearance === "dark" ? 1 : 0.5) * (resolved.field?.gain ?? 0.5),
        });
        const floor = measureFloor(resolved.appearance, palette).floor;
        const textWorst = worstContrast(resolved.appearance, floor, palette.text, palette).ratio;
        const mutedWorst = worstContrast(resolved.appearance, floor, palette.textMuted, palette).ratio;
        expect(Math.min(textWorst, mutedWorst), `${pack.id} (${phase}) contrast below AA`).toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it("produces deterministic static SVG fallback data URLs for every pack phase without remote network requests", () => {
    for (const pack of ATMOSPHERE_PACKS) {
      for (const phase of DIURNAL_PHASES) {
        const url = packFallbackBackdropUrl(pack.id, phase);
        expect(url.startsWith("data:image/svg+xml,")).toBe(true);
        expect(url).not.toContain("http://");
        expect(url).not.toContain("https://");
        expect(fallbackUrlForPackRef(`pack:${pack.id}/${phase}`)).toBe(url);
      }
    }
    expect(atmospherePackById("pacific-coast")?.label).toBe("Pacific Coast");
    expect(fallbackUrlForPackRef("https://evil.example.com/bg.png")).toBeNull();
  });

  it("evaluates opt-in festive windows accurately including year-wrapping winter ranges", () => {
    const winter = { startMonth: 12, startDay: 15, endMonth: 1, endDay: 5 };
    expect(isWithinFestiveWindow(winter, new Date(2026, 11, 20))).toBe(true);
    expect(isWithinFestiveWindow(winter, new Date(2026, 0, 2))).toBe(true);
    expect(isWithinFestiveWindow(winter, new Date(2026, 6, 10))).toBe(false);

    const spring = { startMonth: 3, startDay: 20, endMonth: 4, endDay: 15 };
    expect(isWithinFestiveWindow(spring, new Date(2026, 2, 25))).toBe(true);
    expect(isWithinFestiveWindow(spring, new Date(2026, 4, 1))).toBe(false);
  });
});

describe("CSP connect-src security contract", () => {
  it("keeps src-tauri/tauri.conf.json connect-src restricted to 'self' ipc: http://ipc.localhost with no wildcard https:", () => {
    const confPath = resolve(process.cwd(), "src-tauri/tauri.conf.json");
    const conf = JSON.parse(readFileSync(confPath, "utf8")) as {
      app?: { security?: { csp?: Record<string, string> } };
    };
    const connectSrc = conf.app?.security?.csp?.["connect-src"] ?? "";
    expect(connectSrc).toBe("'self' ipc: http://ipc.localhost");
    expect(connectSrc).not.toContain("https:");
  });
});
