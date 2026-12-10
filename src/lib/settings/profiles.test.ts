import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { FEATURE_CATALOG, isKnownFeature, isPinned } from "../features/catalog";
import { THEME_SCHEMA_ID, validateTheme, type GitPulseTheme } from "../ui/appearance/themeSchema";
import {
  PROFILE_SCHEMA_ID,
  PROFILE_SCHEMA_V1,
  PROFILE_SCHEMA_V2,
  WORKSPACE_PRESETS,
  buildSavedProfile,
  exportProfileDocument,
  upgradeProfileV1ToV2,
  validateProfileImport,
} from "./profiles";

/** Rust's `validate_feature_id` shape (src-tauri/src/tool_config.rs). */
const RUST_SHAPE = /^(view:[a-z]+|section:[a-z]+:[a-z]+|(bg|surface|hide):-*[a-z][a-z-]*)$/;

function makeTheme(name: string, appearance: "dark" | "light"): GitPulseTheme {
  const checked = validateTheme({
    schema: THEME_SCHEMA_ID,
    name,
    appearance,
    colors: {
      base: appearance === "dark" ? "#0e1320" : "#f7f8fc",
      accent: appearance === "dark" ? "#38bdf8" : "#0a63c9",
      contrast: 0.55,
    },
    ansi: { red: "#ff5555", brightCyan: "#8be9fd" },
    syntax: { keyword: "#ff79c6", string: "#f1fa8c" },
  });
  if (!checked.ok) throw new Error("fixture invalid");
  return checked.theme;
}

describe("profiles export/import and presets", () => {
  it("exports an allow-listed waylode-profile/2 document and round-trips every portable field", () => {
    interfaceStore.reset();
    const darkTheme = makeTheme("Night Owl", "dark");
    const lightTheme = makeTheme("Paper Day", "light");
    interfaceStore.setThemePreference("light");
    interfaceStore.setSidebarSide("right");
    interfaceStore.setSidebarWidth(340);
    interfaceStore.toggleSidebarCollapsed();
    interfaceStore.setPanelMode("sidebar", "overlay");
    interfaceStore.setPanelMode("dock", "overlay");
    interfaceStore.setTerminalDockHeight(320);
    interfaceStore.setCommitPaneHeight(280);
    interfaceStore.setMaterialIntensity("dark", 0.35);
    interfaceStore.setMaterialIntensity("light", 0.65);
    interfaceStore.setFloatBlur(20);
    interfaceStore.setFieldLevel("subtle");
    interfaceStore.setFieldHue(120);
    interfaceStore.setBackdrop("nebula");
    interfaceStore.setWallpaperIntensity(0.75);
    interfaceStore.setWallpaperMotion(true);
    interfaceStore.setLogoStyle("folded-ribbon");
    interfaceStore.setLogoPalette("gilded");
    interfaceStore.setNativeGlass(true);
    interfaceStore.setHighRefresh(true);
    interfaceStore.setRadiusScale(0.75);
    interfaceStore.saveTheme(darkTheme);
    interfaceStore.saveTheme(lightTheme);
    interfaceStore.patchAppearance({
      customTheme: darkTheme,
      customThemeByAppearance: { dark: darkTheme, light: lightTheme },
    });

    const doc = exportProfileDocument(get(interfaceStore), "Workstation", ["view:mavi"]);
    expect(doc.schema).toBe(PROFILE_SCHEMA_V2);
    expect(PROFILE_SCHEMA_ID).toBe(PROFILE_SCHEMA_V2);
    expect(doc.appearance.themePreference).toBe("light");
    expect(doc.appearance.materialIntensity).toEqual({ dark: 0.35, light: 0.65 });
    expect(doc.appearance.floatBlur).toBe(20);
    expect(doc.appearance.fieldLevel).toBe("subtle");
    expect(doc.appearance.fieldHue).toBe(120);
    expect(doc.appearance.backdrop).toBe("nebula");
    expect(doc.appearance.wallpaperIntensity).toBe(0.75);
    expect(doc.appearance.wallpaperMotion).toBe(true);
    expect(doc.appearance.logoStyle).toBe("folded-ribbon");
    expect(doc.appearance.logoPalette).toBe("gilded");
    expect(doc.appearance.nativeGlass).toBe(true);
    expect(doc.appearance.highRefresh).toBe(true);
    expect(doc.appearance.radiusScale).toBe(0.75);
    expect(doc.themes.customTheme).toEqual(darkTheme);
    expect(doc.themes.customThemeByAppearance).toEqual({ dark: darkTheme, light: lightTheme });
    expect(doc.themes.savedThemes).toHaveLength(2);
    expect(doc.layout.sidebarSide).toBe("right");
    expect(doc.layout.sidebarLayout).toEqual({ width: 340, collapsed: true });
    expect(doc.layout.panelModes).toEqual({ sidebar: "overlay", dock: "overlay" });
    expect(doc.layout.terminalDockHeight).toBe(320);
    expect(doc.layout.commitPaneHeight).toBe(280);
    expect(doc.disabledFeatures).toEqual(["view:mavi"]);

    const dirtyDoc = {
      ...doc,
      appearance: {
        ...doc.appearance,
        uiFontScale: 99, // invalid -> skip
      },
      layout: {
        ...doc.layout,
        zenMode: true,
        evilSecretKey: "sk-1234", // not allow-listed -> skip
      },
    };
    const validated = validateProfileImport(dirtyDoc);
    expect(validated.ok).toBe(true);
    expect(validated.patch.themePreference).toBe("light");
    expect(validated.patch.sidebarSide).toBe("right");
    expect(validated.patch.sidebarLayout).toEqual({ width: 340, collapsed: true });
    expect(validated.patch.panelModes).toEqual({ sidebar: "overlay", dock: "overlay" });
    expect(validated.patch.terminalDockHeight).toBe(320);
    expect(validated.patch.commitPaneHeight).toBe(280);
    expect(validated.patch.materialIntensity).toEqual({ dark: 0.35, light: 0.65 });
    expect(validated.patch.floatBlur).toBe(20);
    expect(validated.patch.fieldLevel).toBe("subtle");
    expect(validated.patch.fieldHue).toBe(120);
    expect(validated.patch.backdrop).toBe("nebula");
    expect(validated.patch.wallpaperIntensity).toBe(0.75);
    expect(validated.patch.wallpaperMotion).toBe(true);
    expect(validated.patch.logoStyle).toBe("folded-ribbon");
    expect(validated.patch.logoPalette).toBe("gilded");
    expect(validated.patch.nativeGlass).toBe(true);
    expect(validated.patch.highRefresh).toBe(true);
    expect(validated.patch.radiusScale).toBe(0.75);
    expect(validated.patch.customTheme).toEqual(darkTheme);
    expect(validated.patch.customThemeByAppearance).toEqual({ dark: darkTheme, light: lightTheme });
    expect(validated.patch.savedThemes).toHaveLength(2);
    expect(validated.patch.zenMode).toBe(true);
    expect(validated.patch.uiFontScale).toBeUndefined();
    expect(validated.disabledFeatures).toEqual(["view:mavi"]);
    expect(validated.skippedFields).toEqual(expect.arrayContaining(["uiFontScale", "evilSecretKey"]));
    expect((validated.patch as Record<string, unknown>).evilSecretKey).toBeUndefined();

    // Build saved profile stores v2 schema and structured payload.
    const saved = buildSavedProfile(get(interfaceStore), "p1", "Workstation", ["view:mavi"]);
    expect(saved.schema).toBe(PROFILE_SCHEMA_V2);
    expect(saved.payload.appearance).toBeDefined();
    expect(saved.payload.themes).toBeDefined();
    expect(saved.payload.layout).toBeDefined();
  });

  it("upgrades legacy waylode-profile/1 documents in memory and preserves valid settings", () => {
    const v1 = {
      schema: PROFILE_SCHEMA_V1,
      name: "Legacy Machine",
      exportedAt: 123456,
      settings: {
        accent: "teal",
        density: "compact",
        radiusScale: 1.25,
        sidebarSide: "right",
        zenMode: true,
        keymapOverrides: { "palette.open": "⌘J" },
        disabledFeatures: ["view:mavi"],
        evilSecretKey: "sk-legacy",
      },
    };
    const upgraded = upgradeProfileV1ToV2(v1);
    expect(upgraded.ok).toBe(true);
    if (!upgraded.ok) return;
    expect(upgraded.document.schema).toBe(PROFILE_SCHEMA_V2);
    expect(upgraded.unknownKeys).toEqual(["evilSecretKey"]);

    const validated = validateProfileImport(v1);
    expect(validated.ok).toBe(true);
    expect(validated.name).toBe("Legacy Machine");
    expect(validated.patch.accent).toBe("teal");
    expect(validated.patch.density).toBe("compact");
    expect(validated.patch.radiusScale).toBe(1.25);
    expect(validated.patch.sidebarSide).toBe("right");
    expect(validated.patch.zenMode).toBe(true);
    expect(validated.patch.keymapOverrides).toEqual({ "palette.open": "⌘J" });
    expect(validated.disabledFeatures).toEqual(["view:mavi"]);
    expect(validated.skippedFields).toContain("evilSecretKey");
  });

  it("enforces RADIUS_SCALE_RANGE [0.5, 1.25] on both v2 and upgraded v1 imports", () => {
    for (const okScale of [0.5, 1, 1.25]) {
      const v2 = validateProfileImport({ schema: PROFILE_SCHEMA_V2, appearance: { radiusScale: okScale } });
      expect(v2.patch.radiusScale).toBe(okScale);
      expect(v2.skippedFields).not.toContain("radiusScale");
    }
    for (const badScale of [-1, 0, 0.49, 1.26, 2, Number.NaN, "1"]) {
      const v2 = validateProfileImport({ schema: PROFILE_SCHEMA_V2, appearance: { radiusScale: badScale } });
      expect(v2.patch.radiusScale, String(badScale)).toBeUndefined();
      expect(v2.skippedFields, String(badScale)).toContain("radiusScale");

      const v1 = validateProfileImport({ schema: PROFILE_SCHEMA_V1, settings: { radiusScale: badScale } });
      expect(v1.patch.radiusScale, `v1:${String(badScale)}`).toBeUndefined();
      expect(v1.skippedFields, `v1:${String(badScale)}`).toContain("radiusScale");
    }
  });

  it("never exports or imports backdrop: 'custom' because custom wallpapers stay in IndexedDB", () => {
    interfaceStore.reset();
    interfaceStore.setBackdrop("custom");
    const doc = exportProfileDocument(get(interfaceStore), "Custom Wallpaper");
    expect("backdrop" in doc.appearance).toBe(false);

    const imported = validateProfileImport({
      schema: PROFILE_SCHEMA_V2,
      appearance: { backdrop: "custom" },
    });
    expect(imported.ok).toBe(true);
    expect(imported.patch.backdrop).toBeUndefined();
    expect(imported.skippedFields).toContain("backdrop");
  });

  it("validates embedded customTheme, customThemeByAppearance, and savedThemes with validateTheme", () => {
    const validDark = makeTheme("Valid Dark", "dark");
    const validLight = makeTheme("Valid Light", "light");
    const hostile = {
      schema: THEME_SCHEMA_ID,
      name: "Bad",
      appearance: "dark",
      colors: { base: "#111111", accent: "url(https://evil.test)" },
      css: "body{display:none}",
    };

    const res = validateProfileImport({
      schema: PROFILE_SCHEMA_V2,
      themes: {
        customTheme: hostile,
        customThemeByAppearance: {
          dark: validLight, // wrong appearance for dark slot -> skip
          light: validLight,
        },
        savedThemes: [validDark, hostile, validLight],
      },
    });
    expect(res.ok).toBe(true);
    expect(res.patch.customTheme).toBeUndefined();
    expect(res.patch.customThemeByAppearance).toEqual({ dark: null, light: validLight });
    expect(res.patch.savedThemes).toEqual([validDark, validLight]);
    expect(res.skippedFields).toContain("themes.customTheme");
    expect(res.skippedFields).toContain("themes.customThemeByAppearance.dark");
    expect(res.skippedFields.some((f) => f.startsWith("themes.savedThemes"))).toBe(true);
  });

  it("filters imported disabled ids through the catalog so one bad id cannot fail the whole save", () => {
    const imported = validateProfileImport({
      schema: PROFILE_SCHEMA_V1,
      name: "Hostile",
      settings: {
        disabledFeatures: [
          "view:mavi",
          "view:mavi", // duplicate: Rust refuses a list that names an id twice
          "view:work", // pinned: never disableable
          "manvi", // agy's old id: not in the grammar
          "hide:host_load", // wrong separator
          "BG:ci-watch",
          "bg:from-the-future", // well-formed but unknown to this build
          42,
          "surface:fleet",
        ],
      },
    });
    expect(imported.ok).toBe(true);
    expect(imported.disabledFeatures).toEqual(["view:mavi", "surface:fleet"]);
    for (const id of imported.disabledFeatures ?? []) expect(id).toMatch(RUST_SHAPE);
    expect(imported.skippedFields.some((field) => field.includes("manvi"))).toBe(true);
    expect(imported.skippedFields.some((field) => field.includes("view:work"))).toBe(true);
  });

  it("refuses a disabled list that is not a list, and leaves it unset when the profile has none", () => {
    const notAList = validateProfileImport({
      schema: PROFILE_SCHEMA_V1,
      settings: { disabledFeatures: "view:mavi" },
    });
    expect(notAList.disabledFeatures).toBeNull();
    expect(notAList.skippedFields).toContain("disabledFeatures");
    const absent = validateProfileImport({ schema: PROFILE_SCHEMA_V1, settings: { zenMode: true } });
    expect(absent.disabledFeatures).toBeNull();
  });

  it("defines distinct built-in onboarding presets", () => {
    expect(WORKSPACE_PRESETS.map((p) => p.id)).toEqual(["full-agentic", "pure-git", "minimal"]);
  });

  it("only turns off ids the one grammar knows, and never a hide or a pinned id", () => {
    const known = new Set(FEATURE_CATALOG.map((entry) => entry.id));
    for (const preset of WORKSPACE_PRESETS) {
      expect(new Set(preset.disabledFeatures).size, preset.id).toBe(preset.disabledFeatures.length);
      for (const id of preset.disabledFeatures) {
        expect(known.has(id), preset.id + ": " + id).toBe(true);
        expect(isKnownFeature(id)).toBe(true);
        expect(isPinned(id), preset.id + ": " + id).toBe(false);
        expect(id, preset.id).toMatch(RUST_SHAPE);
        expect(id.startsWith("hide:"), preset.id + " must not hide " + id).toBe(false);
      }
      expect(preset.disabledFeatures.length).toBeLessThanOrEqual(64);
    }
  });
});

describe("an imported profile cannot reach the keymap or the stylesheet unchecked", () => {
  const profile = (settings: Record<string, unknown>) =>
    validateProfileImport({ schema: PROFILE_SCHEMA_V1, name: "Imported", settings });

  it("drops keymap overrides that would hijack typing, with the reason, and keeps the rest", () => {
    const res = profile({
      keymapOverrides: {
        "zen.toggle": "A",
        "dock.toggle": "Escape",
        "surface.fleet": "⌘Q",
        "palette.open": "⌘J",
        "view.code": "⌃⇧7",
        "ghost.action": "⌘J",
      },
    });
    expect(res.ok).toBe(true);
    expect(res.patch.keymapOverrides).toEqual({ "palette.open": "⌘J", "view.code": "⌃⇧7" });
    const skipped = res.skippedFields.join("\n");
    expect(skipped).toContain("keymapOverrides: zen.toggle");
    expect(skipped).toContain("keymapOverrides: dock.toggle");
    expect(skipped).toContain("keymapOverrides: surface.fleet");
    expect(skipped).toContain("keymapOverrides: ghost.action");
  });

  it("refuses two overrides that collide instead of storing both", () => {
    const res = profile({ keymapOverrides: { "dock.toggle": "⌃J", "zen.toggle": "⌃J" } });
    expect(res.patch.keymapOverrides).toEqual({ "dock.toggle": "⌃J" });
    expect(res.skippedFields.join()).toContain("zen.toggle (already used by dock.toggle)");
  });

  it("accepts only a known accent id and a hex custom accent, stored canonically", () => {
    expect(profile({ accent: "blue" }).patch.accent).toBe("blue");
    for (const bad of ["red; } body { display: none", "url(https://x)", 7, ""]) {
      const res = profile({ accent: bad });
      expect(res.patch.accent, String(bad)).toBeUndefined();
      expect(res.skippedFields).toContain("accent");
    }
    expect(profile({ customAccent: "#AABBCC" }).patch.customAccent).toBe("#aabbcc");
    expect(profile({ customAccent: "" }).patch.customAccent).toBe("");
    for (const bad of ["red", "#12", "#zzzzzz", "#fff; background: url(x)", "expression(1)", 5]) {
      const res = profile({ customAccent: bad });
      expect(res.patch.customAccent, String(bad)).toBeUndefined();
      expect(res.skippedFields).toContain("customAccent");
    }
  });

  it("accepts only a font family name for fontUi and fontMono", () => {
    expect(profile({ fontUi: "Inter" }).patch.fontUi).toBe("Inter");
    expect(profile({ fontMono: "JetBrains Mono" }).patch.fontMono).toBe("JetBrains Mono");
    expect(profile({ fontUi: "" }).patch.fontUi).toBe("");
    for (const bad of [
      "x; background: url(https://evil.test/a)",
      "x}body{display:none}",
      "x{",
      "url(https://evil.test/a.woff)",
      "a".repeat(200),
      "x\\\";}",
      "x\\7d y",
      "Inter, sans-serif",
      42,
    ]) {
      for (const key of ["fontUi", "fontMono"] as const) {
        const res = profile({ [key]: bad });
        expect(res.patch[key], String(bad)).toBeUndefined();
        expect(res.skippedFields).toContain(key);
      }
    }
  });

  it("an allow-listed key nobody validates is skipped, never copied through", () => {
    const res = profile({ density: "compact", someFutureKey: "x" });
    expect(res.patch.density).toBe("compact");
    expect(res.skippedFields).toContain("someFutureKey");
  });
});

describe("hidden is cosmetic and disabled is the one off switch", () => {
  it("no built-in preset writes the cosmetic hide lists, so none disables through two stores", () => {
    for (const preset of WORKSPACE_PRESETS) {
      for (const key of ["hiddenSurfaces", "hiddenSections", "hiddenViews"] as const) {
        expect(preset.prefsPatch[key] ?? [], preset.id + " " + key).toEqual([]);
      }
    }
  });

  it("an import that turns a surface, view or section off drops the matching cosmetic hide", () => {
    const res = validateProfileImport({
      schema: PROFILE_SCHEMA_V1,
      settings: {
        disabledFeatures: ["surface:fleet", "view:mavi", "section:code:map"],
        hiddenSurfaces: ["fleet", "tasks"],
        hiddenViews: ["mavi", "insights"],
        hiddenSections: ["code:map", "insights:storage"],
      },
    });
    expect(res.patch.hiddenSurfaces).toEqual(["tasks"]);
    expect(res.patch.hiddenViews).toEqual(["insights"]);
    expect(res.patch.hiddenSections).toEqual(["insights:storage"]);
    expect(res.disabledFeatures).toEqual(["surface:fleet", "view:mavi", "section:code:map"]);
  });
});

describe("an imported keymap is judged on the real host", () => {
  const settings = { keymapOverrides: { "palette.open": "⌘J", "dock.toggle": "⌘Banana" } };

  it("uses the host it is given, and the host store's by default", () => {
    for (const os of ["macos", "linux", "windows"] as const) {
      const res = validateProfileImport({ schema: PROFILE_SCHEMA_V1, settings }, os);
      expect(res.patch.keymapOverrides, os).toEqual({ "palette.open": "⌘J" });
      expect(res.skippedFields.join()).toContain("dock.toggle (not a key this app can bind)");
    }
    const byDefault = validateProfileImport({ schema: PROFILE_SCHEMA_V1, settings });
    expect(byDefault.patch.keymapOverrides).toEqual({ "palette.open": "⌘J" });
  });

  it("reads CmdOrCtrl as the host's own modifier", () => {
    const doc = { schema: PROFILE_SCHEMA_V1, settings: { keymapOverrides: { "zen.toggle": "CmdOrCtrl+Q" } } };
    // Cmd+Q on a Mac and Ctrl+Q elsewhere are both reserved.
    for (const os of ["macos", "linux"] as const) {
      const res = validateProfileImport(doc, os);
      expect(res.patch.keymapOverrides, os).toEqual({});
    }
  });
});
