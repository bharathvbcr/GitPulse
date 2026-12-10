import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { FEATURE_CATALOG, isKnownFeature, isPinned } from "../features/catalog";
import { THEME_SCHEMA_ID, validateTheme, type GitPulseTheme } from "../ui/appearance/themeSchema";
import { TERMINAL_DOCK_MAX_HEIGHT, TERMINAL_DOCK_MIN_HEIGHT } from "../terminal/dockMetrics";
import { COMMIT_PANE_BOUNDS } from "../ui/paneHeight";
import { SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH } from "../sidebar/metrics";
import {
  PROFILE_ALLOWLIST_KEYS,
  PROFILE_SCHEMA_ID,
  WORKSPACE_PRESETS,
  describeLayoutErgonomics,
  exportProfileDocument,
  formatLayoutSummary,
  validateProfileImport,
} from "./profiles";

/** Rust's `validate_feature_id` shape (src-tauri/src/tool_config.rs). */
const RUST_SHAPE = /^(view:[a-z]+|section:[a-z]+:[a-z]+|(bg|surface|hide):-*[a-z][a-z-]*)$/;

describe("profiles export/import and presets", () => {
  it("exports an allow-listed profile and round-trips valid fields including panelModes while skipping invalid or extra keys", () => {
    interfaceStore.reset();
    interfaceStore.setSidebarSide("right");
    interfaceStore.setPanelModes({ sidebar: "overlay", dock: "docked" });

    const doc = exportProfileDocument(get(interfaceStore), "Workstation", ["view:mavi"]);
    expect(doc.schema).toBe(PROFILE_SCHEMA_ID);
    expect(doc.settings.sidebarSide).toBe("right");
    expect(doc.settings.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    expect(doc.settings.disabledFeatures).toEqual(["view:mavi"]);

    const dirtyDoc = {
      ...doc,
      settings: {
        ...doc.settings,
        zenMode: true,
        uiFontScale: 99, // invalid -> skip
        evilSecretKey: "sk-1234", // not allow-listed -> skip
      },
    };
    const validated = validateProfileImport(dirtyDoc);
    expect(validated.ok).toBe(true);
    expect(validated.patch.sidebarSide).toBe("right");
    expect(validated.patch.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    expect(validated.patch.zenMode).toBe(true);
    expect(validated.patch.uiFontScale).toBeUndefined();
    expect(validated.disabledFeatures).toEqual(["view:mavi"]);
    expect(validated.skippedFields).toEqual(expect.arrayContaining(["uiFontScale", "evilSecretKey"]));
    expect((validated.patch as Record<string, unknown>).evilSecretKey).toBeUndefined();
  });

  it("handles missing or partially invalid panelModes safely for backward-compatible waylode-profile/1 imports", () => {
    const legacy = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name: "Legacy",
      settings: { sidebarSide: "right", density: "compact" },
    });
    expect(legacy.ok).toBe(true);
    expect(legacy.patch.panelModes).toBeUndefined();
    expect(legacy.skippedFields).toEqual([]);

    const partial = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name: "Partial",
      settings: { panelModes: { sidebar: "overlay", dock: "floating" } },
    });
    expect(partial.ok).toBe(true);
    expect(partial.patch.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    expect(partial.skippedFields).toContain("panelModes.dock");

    const badType = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name: "Bad",
      settings: { panelModes: "overlay" },
    });
    expect(badType.ok).toBe(true);
    expect(badType.patch.panelModes).toBeUndefined();
    expect(badType.skippedFields).toContain("panelModes");
  });

  it("filters imported disabled ids through the catalog so one bad id cannot fail the whole save", () => {
    const imported = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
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
      schema: PROFILE_SCHEMA_ID,
      settings: { disabledFeatures: "view:mavi" },
    });
    expect(notAList.disabledFeatures).toBeNull();
    expect(notAList.skippedFields).toContain("disabledFeatures");
    const absent = validateProfileImport({ schema: PROFILE_SCHEMA_ID, settings: { zenMode: true } });
    expect(absent.disabledFeatures).toBeNull();
  });

  it("defines distinct built-in workspace presets with complete layout geometry", () => {
    expect(WORKSPACE_PRESETS.map((p) => p.id)).toEqual([
      "full-agentic",
      "pure-git",
      "minimal",
      "code-review",
      "compact-focus",
    ]);
    for (const preset of WORKSPACE_PRESETS) {
      expect(preset.prefsPatch.sidebarSide, preset.id).toMatch(/^(left|right)$/);
      expect(preset.prefsPatch.terminalDockPosition, preset.id).toMatch(/^(bottom|right)$/);
      expect(preset.prefsPatch.density, preset.id).toMatch(/^(compact|comfortable|spacious)$/);
      expect(preset.prefsPatch.diffLayout, preset.id).toMatch(/^(unified|split)$/);
      expect(preset.prefsPatch.panelModes, preset.id).toEqual({
        sidebar: expect.stringMatching(/^(docked|overlay)$/),
        dock: expect.stringMatching(/^(docked|overlay)$/),
      });
      expect(describeLayoutErgonomics(preset.prefsPatch).length).toBeGreaterThanOrEqual(4);
      expect(formatLayoutSummary(preset.prefsPatch)).toContain("Sidebar");
    }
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
    validateProfileImport({ schema: PROFILE_SCHEMA_ID, name: "Imported", settings });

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
      schema: PROFILE_SCHEMA_ID,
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
      const res = validateProfileImport({ schema: PROFILE_SCHEMA_ID, settings }, os);
      expect(res.patch.keymapOverrides, os).toEqual({ "palette.open": "⌘J" });
      expect(res.skippedFields.join()).toContain("dock.toggle (not a key this app can bind)");
    }
    const byDefault = validateProfileImport({ schema: PROFILE_SCHEMA_ID, settings });
    expect(byDefault.patch.keymapOverrides).toEqual({ "palette.open": "⌘J" });
  });

  it("reads CmdOrCtrl as the host's own modifier", () => {
    const doc = { schema: PROFILE_SCHEMA_ID, settings: { keymapOverrides: { "zen.toggle": "CmdOrCtrl+Q" } } };
    // Cmd+Q on a Mac and Ctrl+Q elsewhere are both reserved.
    for (const os of ["macos", "linux"] as const) {
      const res = validateProfileImport(doc, os);
      expect(res.patch.keymapOverrides, os).toEqual({});
    }
  });
});

function makeValidTheme(
  name: string,
  appearance: "dark" | "light",
  overrides: Partial<GitPulseTheme> = {},
): GitPulseTheme {
  const checked = validateTheme({
    schema: THEME_SCHEMA_ID,
    name,
    appearance,
    colors:
      appearance === "dark"
        ? { base: "#121722", accent: "#60a5fa", contrast: 0.6 }
        : { base: "#f5f7fb", accent: "#2563eb", contrast: 0.5 },
    ...overrides,
  });
  if (!checked.ok) throw new Error(`fixture invalid: ${JSON.stringify(checked.errors)}`);
  return checked.theme;
}

describe("extended waylode-profile/1 appearance, geometry, and cross-store snapshots", () => {
  it("round-trips all 16 newly allow-listed InterfacePrefs fields plus themePreference, sidebarLayout, and panelModes", () => {
    const darkTheme = makeValidTheme("Midnight", "dark", {
      ansi: { red: "#ef4444", blue: "#60a5fa" },
      syntax: { keyword: "#c084fc", string: "#4ade80" },
    });
    const lightTheme = makeValidTheme("Daylight", "light");
    const shelvedTheme = makeValidTheme("Shelf One", "dark");

    interfaceStore.reset();
    interfaceStore.applySettingsPatch({
      customTheme: darkTheme,
      customThemeByAppearance: { dark: darkTheme, light: lightTheme },
      materialIntensity: { light: 0.35, dark: 0.65 },
      floatBlur: 24,
      fieldLevel: "subtle",
      fieldHue: 135,
      backdrop: "nebula",
      wallpaperIntensity: 0.7,
      wallpaperMotion: true,
      savedThemes: [shelvedTheme],
      logoStyle: "lode-compass",
      logoPalette: "lodestar",
      nativeGlass: true,
      highRefresh: true,
      terminalDockHeight: 340,
      commitPaneHeight: 310,
      radiusScale: 1.25,
    });

    const doc = exportProfileDocument(
      get(interfaceStore),
      "Full Workstation",
      ["view:mavi"],
      {
        themePreference: "light",
        sidebarLayout: { width: 420, collapsed: true },
        panelModes: { sidebar: "overlay", dock: "docked" },
      },
    );

    for (const key of [
      "customTheme",
      "customThemeByAppearance",
      "materialIntensity",
      "floatBlur",
      "fieldLevel",
      "fieldHue",
      "backdrop",
      "wallpaperIntensity",
      "wallpaperMotion",
      "savedThemes",
      "logoStyle",
      "logoPalette",
      "nativeGlass",
      "highRefresh",
      "terminalDockHeight",
      "commitPaneHeight",
    ] as const) {
      expect(PROFILE_ALLOWLIST_KEYS).toContain(key);
      expect(doc.settings).toHaveProperty(key);
    }

    const roundTripped = validateProfileImport(JSON.parse(JSON.stringify(doc)));
    expect(roundTripped.ok).toBe(true);
    expect(roundTripped.skippedFields).toEqual([]);
    expect(roundTripped.patch.customTheme).toEqual(darkTheme);
    expect(roundTripped.patch.customThemeByAppearance).toEqual({
      dark: darkTheme,
      light: lightTheme,
    });
    expect(roundTripped.patch.materialIntensity).toEqual({ light: 0.35, dark: 0.65 });
    expect(roundTripped.patch.floatBlur).toBe(24);
    expect(roundTripped.patch.fieldLevel).toBe("subtle");
    expect(roundTripped.patch.fieldHue).toBe(135);
    expect(roundTripped.patch.backdrop).toBe("nebula");
    expect(roundTripped.patch.wallpaperIntensity).toBe(0.7);
    expect(roundTripped.patch.wallpaperMotion).toBe(true);
    expect(roundTripped.patch.savedThemes).toEqual([shelvedTheme]);
    expect(roundTripped.patch.logoStyle).toBe("lode-compass");
    expect(roundTripped.patch.logoPalette).toBe("lodestar");
    expect(roundTripped.patch.nativeGlass).toBe(true);
    expect(roundTripped.patch.highRefresh).toBe(true);
    expect(roundTripped.patch.terminalDockHeight).toBe(340);
    expect(roundTripped.patch.commitPaneHeight).toBe(310);
    expect(roundTripped.patch.radiusScale).toBe(1.25);

    expect(roundTripped.themePreference).toBe("light");
    expect(roundTripped.sidebarLayout).toEqual({ width: 420, collapsed: true });
    expect(roundTripped.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
  });

  it("rejects radiusScale values below 0.5 or above 1.25 and adds radiusScale to skippedFields", () => {
    for (const bad of [-0.1, 0, 0.49, 1.26, 2, Number.NaN, "1"]) {
      const res = validateProfileImport({
        schema: PROFILE_SCHEMA_ID,
        name: "Radius Check",
        settings: { radiusScale: bad },
      });
      expect(res.ok).toBe(true);
      expect(res.patch.radiusScale, String(bad)).toBeUndefined();
      expect(res.skippedFields, String(bad)).toContain("radiusScale");
    }

    for (const good of [0.5, 1, 1.25]) {
      const res = validateProfileImport({
        schema: PROFILE_SCHEMA_ID,
        name: "Radius Check",
        settings: { radiusScale: good },
      });
      expect(res.patch.radiusScale, String(good)).toBe(good);
      expect(res.skippedFields).not.toContain("radiusScale");
    }
  });

  it("never serializes backdrop: 'custom' on export and skips 'custom' on import with a clear skippedFields entry", () => {
    interfaceStore.reset();
    interfaceStore.applySettingsPatch({ backdrop: "custom" });
    const exported = exportProfileDocument(get(interfaceStore), "Local Wallpaper");
    expect(exported.settings.backdrop).toBe("none");

    const imported = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name: "Custom Wallpaper Import",
      settings: { backdrop: "custom", density: "compact" },
    });
    expect(imported.ok).toBe(true);
    expect(imported.patch.backdrop).toBeUndefined();
    expect(imported.patch.density).toBe("compact");
    expect(imported.skippedFields.some((entry) => entry.includes("backdrop"))).toBe(true);
  });

  it("accepts legacy waylode-profile/1 documents without new fields and returns null for absent external store sections", () => {
    const legacy = {
      schema: PROFILE_SCHEMA_ID,
      name: "Legacy Profile",
      exportedAt: 1700000000000,
      settings: {
        accent: "blue",
        density: "compact",
        zenMode: true,
        sidebarSide: "right",
      },
    };
    const res = validateProfileImport(legacy);
    expect(res.ok).toBe(true);
    expect(res.patch.accent).toBe("blue");
    expect(res.patch.density).toBe("compact");
    expect(res.patch.zenMode).toBe(true);
    expect(res.patch.sidebarSide).toBe("right");
    expect(res.disabledFeatures).toBeNull();
    expect(res.themePreference).toBeNull();
    expect(res.sidebarLayout).toBeNull();
    expect(res.panelModes).toBeNull();
    expect(res.skippedFields).toEqual([]);
  });

  it("validates untrusted themes in customTheme, customThemeByAppearance, and savedThemes and clamps geometry", () => {
    const validDark = makeValidTheme("Clean Dark", "dark");
    const validLight = makeValidTheme("Clean Light", "light");
    const hostileTheme = {
      schema: THEME_SCHEMA_ID,
      name: "url(https://evil.test/x)",
      appearance: "dark",
      colors: { base: "#101010", accent: "#60a5fa" },
      css: "body{display:none}",
    };

    const res = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name: "Mixed Validity",
      settings: {
        customTheme: hostileTheme,
        customThemeByAppearance: {
          dark: validLight, // wrong appearance for dark slot
          light: validLight,
        },
        savedThemes: [validDark, hostileTheme],
        materialIntensity: { light: 2, dark: -1 },
        floatBlur: 999,
        fieldLevel: "extreme",
        wallpaperIntensity: 0.01,
        logoStyle: "unknown-logo",
        logoPalette: "unknown-palette",
        terminalDockHeight: 50,
        commitPaneHeight: 99999,
        themePreference: "sepia",
        sidebarLayout: { width: 10, collapsed: "yes" },
        panelModes: { sidebar: "overlay", dock: "floating" },
      },
    });

    expect(res.ok).toBe(true);
    expect(res.patch.customTheme).toBeUndefined();
    expect(res.patch.customThemeByAppearance).toEqual({ dark: null, light: validLight });
    expect(res.patch.savedThemes).toEqual([validDark]);
    expect(res.patch.materialIntensity).toBeUndefined();
    expect(res.patch.floatBlur).toBeUndefined();
    expect(res.patch.fieldLevel).toBeUndefined();
    expect(res.patch.wallpaperIntensity).toBeUndefined();
    expect(res.patch.logoStyle).toBeUndefined();
    expect(res.patch.logoPalette).toBeUndefined();
    expect(res.patch.terminalDockHeight).toBe(TERMINAL_DOCK_MIN_HEIGHT);
    expect(res.patch.commitPaneHeight).toBe(COMMIT_PANE_BOUNDS.max);
    expect(res.themePreference).toBeNull();
    expect(res.sidebarLayout).toEqual({ width: SIDEBAR_MIN_WIDTH });
    expect(res.panelModes).toEqual({ sidebar: "overlay" });

    expect(res.skippedFields).toEqual(
      expect.arrayContaining([
        "customTheme",
        "customThemeByAppearance.dark",
        "savedThemes[1]",
        "materialIntensity",
        "floatBlur",
        "fieldLevel",
        "wallpaperIntensity",
        "logoStyle",
        "logoPalette",
        "themePreference",
        "sidebarLayout.collapsed",
        "panelModes.dock",
      ]),
    );

    const highBounds = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      settings: {
        terminalDockHeight: 99999,
        sidebarLayout: { width: 99999, collapsed: false },
      },
    });
    expect(highBounds.patch.terminalDockHeight).toBe(TERMINAL_DOCK_MAX_HEIGHT);
    expect(highBounds.sidebarLayout).toEqual({ width: SIDEBAR_MAX_WIDTH, collapsed: false });
  });
});
