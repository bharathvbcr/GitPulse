import { describe, expect, it } from "vitest";
import {
  MAX_THEME_FILE_BYTES,
  describeAdjustedColors,
  exportCurrentTheme,
  importThemeText,
  themeFileName,
  themeToPatch,
} from "./themeFile";
import { APPEARANCE_DEFAULTS, planAppearance, type AppearancePrefs } from "./apply";
import { validateTheme } from "./themeSchema";

function prefs(changes: Partial<AppearancePrefs> = {}): AppearancePrefs {
  return { ...APPEARANCE_DEFAULTS, ...changes };
}

describe("export then import", () => {
  it("round-trips the window as it is", () => {
    const exported = exportCurrentTheme(
      prefs({ radiusScale: 1.25, fontUi: "Inter", fontMono: "JetBrains Mono", fieldHue: 40, fieldLevel: "subtle", customAccent: "#3b5bdb" }),
      "dark",
      "Round and blue",
    );
    expect(exported.ok).toBe(true);
    if (!exported.ok) return;
    expect(exported.fileName).toBe("round-and-blue.waylode-theme.json");
    const imported = importThemeText(exported.json);
    expect(imported.ok).toBe(true);
    if (!imported.ok) return;
    expect(imported.theme).toEqual(exported.theme);
    expect(imported.ignoredKeys).toEqual([]);
    expect(imported.theme.shape?.radiusScale).toBe(1.25);
    expect(imported.theme.fonts).toEqual({ ui: "Inter", mono: "JetBrains Mono" });
    expect(imported.theme.field?.gain).toBe(0.5);
  });

  it("writes the guard's result, not the colour that was asked for", () => {
    const exported = exportCurrentTheme(prefs({ customAccent: "#1d2a52" }), "dark", "Dim");
    expect(exported.ok).toBe(true);
    if (!exported.ok) return;
    expect(exported.theme.colors.accent).not.toBe("#1d2a52");
  });

  it("leaves out shape and fonts the window does not customize", () => {
    const exported = exportCurrentTheme(prefs(), "light", "Plain");
    expect(exported.ok).toBe(true);
    if (!exported.ok) return;
    expect(exported.theme.shape).toBeUndefined();
    expect(exported.theme.fonts).toBeUndefined();
    expect(exported.theme.appearance).toBe("light");
  });

  it("carries an applied theme's palette through, so it imports back to the same palette", () => {
    const first = exportCurrentTheme(prefs(), "dark", "Seed");
    if (!first.ok) throw new Error("fixture");
    const custom = { ...first.theme, colors: { ...first.theme.colors, base: "#101a2b", contrast: 0.6 } };
    const again = exportCurrentTheme(prefs({ customTheme: custom }), "dark", "Again");
    expect(again.ok).toBe(true);
    if (!again.ok) return;
    expect(again.theme.colors.base).toBe("#101a2b");
    expect(again.theme.colors.contrast).toBe(0.6);
  });
});

describe("importing an untrusted file", () => {
  const good = {
    schema: "gitpulse-theme/1",
    name: "Dusk",
    appearance: "dark",
    colors: { base: "#14101f", accent: "#c08cff" },
  };

  it("accepts a small valid file", () => {
    const result = importThemeText(JSON.stringify(good));
    expect(result.ok).toBe(true);
  });

  it.each([
    ["a CSS string in a colour", { ...good, colors: { ...good.colors, accent: "red; background: url(//evil)" } }],
    ["url() in the name", { ...good, name: "url(https://evil.example/x)" }],
    ["a filter key", { ...good, filter: "blur(4px)" }],
    ["a blur key", { ...good, blur: 40 }],
    ["a z-index key", { ...good, zIndex: 9999 }],
    ["a stylesheet key", { ...good, css: "body{display:none}" }],
    ["a font URL", { ...good, fonts: { ui: "https://evil.example/f.woff2", mono: "Menlo" } }],
    ["a CSS function in a font", { ...good, fonts: { ui: "Inter", mono: "var(--x)" } }],
    ["the wrong schema", { ...good, schema: "gitpulse-theme/2" }],
    ["a missing accent", { ...good, colors: { base: "#14101f" } }],
  ])("refuses %s, and says why", (_label, file) => {
    const result = importThemeText(JSON.stringify(file));
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.errors.length).toBeGreaterThan(0);
    expect(result.reason.length).toBeGreaterThan(0);
  });

  it("refuses text that is not JSON", () => {
    const result = importThemeText("not json {");
    expect(result).toMatchObject({ ok: false, reason: "The file isn't valid JSON." });
  });

  it("refuses a file larger than a theme needs without parsing it", () => {
    const result = importThemeText(" ".repeat(MAX_THEME_FILE_BYTES + 1));
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.reason).toContain("larger than");
  });

  it("reports unknown keys but still applies the rest", () => {
    const result = importThemeText(JSON.stringify({ ...good, flavor: "mint" }));
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    expect(result.ignoredKeys).toEqual(["flavor"]);
  });

  it("never half-applies: a failed import returns no theme at all", () => {
    const result = importThemeText(JSON.stringify({ ...good, colors: { base: "#14101f", accent: 7 } }));
    expect(result.ok).toBe(false);
    expect("theme" in result).toBe(false);
  });

  it("rejects a native theme whose palette fails deriveTokens with failing keys and ratios", () => {
    const unfixable = {
      schema: "waylode-theme/1",
      name: "Midtone Unreadable",
      appearance: "dark",
      colors: { base: "#808080", accent: "#818181" },
    };
    const result = importThemeText(JSON.stringify(unfixable));
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.errors.length).toBeGreaterThan(0);
    expect(result.errors.some((error) => error.path === "--c-accent")).toBe(true);
    expect(result.reason).toContain("--c-text");
    expect(result.reason).toMatch(/\d+\.\d+:1 of 4\.5:1/);
  });

  it("rejects a native theme with an unfixable ANSI or syntax color", () => {
    const unfixableAnsi = {
      schema: "waylode-theme/1",
      name: "Black ANSI red on Dark",
      appearance: "dark",
      colors: { base: "#0b0e17", accent: "#809eff" },
      // A text role: ANSI black itself is the background-side neutral on a
      // dark theme and is taken as declared.
      ansi: { red: "#000000" },
    };
    const result = importThemeText(JSON.stringify(unfixableAnsi));
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.errors.some((error) => error.path === "--gp-ansi-red")).toBe(true);
    expect(result.reason).toContain("--gp-ansi-red");
  });

  it("accepts a native theme with adjustable syntax, ANSI, and colliding status colors without mutating the file", () => {
    const file = {
      schema: "waylode-theme/1",
      name: "Adjustable Native",
      appearance: "dark",
      colors: {
        base: "#0b0e17",
        accent: "#ff5c6c",
        danger: "#ff6670",
      },
      syntax: { keyword: "#4b4068" },
      ansi: { blue: "#2e4170" },
    };
    const result = importThemeText(JSON.stringify(file));
    expect(result.ok).toBe(true);
    if (!result.ok) return;
    // Original author values stay intact in the imported theme object.
    expect(result.theme.colors.danger).toBe("#ff6670");
    expect(result.theme.syntax?.keyword).toBe("#4b4068");
    expect(result.theme.ansi?.blue).toBe("#2e4170");
    expect(result.adjustedKeys).toContain("--c-danger");
    expect(result.adjustedKeys).toContain("--c-syntax-keyword");
    expect(result.adjustedKeys).toContain("--gp-ansi-blue");
    expect(describeAdjustedColors(result.adjustedKeys)).toBe(
      " Adjusted syntax, ANSI, and status colors for contrast and readability.",
    );
  });

  it("formats describeAdjustedColors for empty, single, and pair categories", () => {
    expect(describeAdjustedColors(undefined)).toBe("");
    expect(describeAdjustedColors(["--c-accent"])).toBe("");
    expect(describeAdjustedColors(["--c-syntax-keyword"])).toBe(
      " Adjusted syntax colors for contrast and readability.",
    );
    expect(describeAdjustedColors(["--gp-ansi-red", "--c-warn"])).toBe(
      " Adjusted ANSI and status colors for contrast and readability.",
    );
  });
});

describe("themeToPatch", () => {
  it("brings the theme's shape and fonts along and drops a stale custom accent", () => {
    const parsed = validateTheme({
      schema: "gitpulse-theme/1",
      name: "Soft",
      appearance: "dark",
      colors: { base: "#14101f", accent: "#c08cff" },
      shape: { radiusScale: 0.5 },
      fonts: { ui: "Inter", mono: "ui-monospace" },
    });
    if (!parsed.ok) throw new Error("fixture");
    const patch = themeToPatch(parsed.theme);
    expect(patch.customAccent).toBe("");
    expect(patch.radiusScale).toBe(0.5);
    expect(patch.fontUi).toBe("Inter");
    // "ui-monospace" is the file's word for the system monospace font.
    expect(patch.fontMono).toBe("");
    expect(patch.customTheme).toBe(parsed.theme);
  });

  it("applied, the imported palette reaches the plan", () => {
    const parsed = validateTheme({
      schema: "gitpulse-theme/1",
      name: "Soft",
      appearance: "dark",
      colors: { base: "#14101f", accent: "#c08cff" },
    });
    if (!parsed.ok) throw new Error("fixture");
    const plan = planAppearance(prefs(themeToPatch(parsed.theme)), { theme: "dark", nativeMaterial: true });
    expect(plan.vars["--c-bg"]).toBeDefined();
  });

  it("updates customThemeByAppearance[theme.appearance] so planAppearance applies it over an existing preset while keeping the opposite mode", () => {
    const existingDark = validateTheme({
      schema: "waylode-theme/1",
      name: "Existing Dark Preset",
      appearance: "dark",
      colors: { base: "#0a1018", accent: "#38bdf8" },
    });
    const existingLight = validateTheme({
      schema: "waylode-theme/1",
      name: "Existing Light Preset",
      appearance: "light",
      colors: { base: "#f4f6fa", accent: "#2563eb" },
    });
    const importedDark = validateTheme({
      schema: "waylode-theme/1",
      name: "Imported Nebula",
      appearance: "dark",
      colors: { base: "#1f0e28", accent: "#f472b6" },
    });
    if (!existingDark.ok || !existingLight.ok || !importedDark.ok) throw new Error("fixture");

    const before = prefs({
      customTheme: existingDark.theme,
      customThemeByAppearance: { dark: existingDark.theme, light: existingLight.theme },
    });
    const patch = themeToPatch(importedDark.theme, before);
    expect(patch.customTheme).toBe(importedDark.theme);
    expect(patch.customThemeByAppearance).toEqual({
      dark: importedDark.theme,
      light: existingLight.theme,
    });

    const after = { ...before, ...patch };
    const beforePlan = planAppearance(before, { theme: "dark", nativeMaterial: true });
    const afterPlan = planAppearance(after, { theme: "dark", nativeMaterial: true });
    expect(afterPlan.vars["--c-bg"]).not.toBe(beforePlan.vars["--c-bg"]);
  });
});

describe("exportCurrentTheme per-appearance resolution and ansi/syntax preservation", () => {
  it("resolves customThemeByAppearance[appearance] before customTheme and preserves ansi and syntax maps", () => {
    const darkSlot = validateTheme({
      schema: "waylode-theme/1",
      name: "Slot Dark",
      appearance: "dark",
      colors: { base: "#111624", accent: "#60a5fa", contrast: 0.55 },
      ansi: { red: "#ef4444", green: "#22c55e", brightBlue: "#93c5fd" },
      syntax: { keyword: "#c084fc", string: "#4ade80", function: "#38bdf8" },
    });
    const fallbackSingle = validateTheme({
      schema: "waylode-theme/1",
      name: "Stale Single",
      appearance: "dark",
      colors: { base: "#201010", accent: "#fb7185" },
    });
    if (!darkSlot.ok || !fallbackSingle.ok) throw new Error("fixture");

    const exported = exportCurrentTheme(
      prefs({
        customTheme: fallbackSingle.theme,
        customThemeByAppearance: { dark: darkSlot.theme, light: null },
      }),
      "dark",
      "Exported Slot Dark",
    );
    expect(exported.ok).toBe(true);
    if (!exported.ok) return;

    expect(exported.theme.colors.base).toBe("#111624");
    expect(exported.theme.ansi).toEqual({ red: "#ef4444", green: "#22c55e", brightBlue: "#93c5fd" });
    expect(exported.theme.syntax).toEqual({
      keyword: "#c084fc",
      string: "#4ade80",
      function: "#38bdf8",
    });

    const revalidated = validateTheme(JSON.parse(exported.json));
    expect(revalidated.ok).toBe(true);
    if (!revalidated.ok) return;
    expect(revalidated.theme.ansi).toEqual(exported.theme.ansi);
    expect(revalidated.theme.syntax).toEqual(exported.theme.syntax);
  });
});

describe("themeFileName", () => {
  it("slugifies the name", () => {
    const parsed = validateTheme({
      schema: "gitpulse-theme/1",
      name: "My  Théme (v2)",
      appearance: "dark",
      colors: { base: "#14101f", accent: "#c08cff" },
    });
    if (!parsed.ok) throw new Error("fixture");
    expect(themeFileName(parsed.theme)).toBe("my-théme-v2.waylode-theme.json");
  });
});
