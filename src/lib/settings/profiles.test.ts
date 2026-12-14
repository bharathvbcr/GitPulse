import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { FEATURE_CATALOG, isKnownFeature, isPinned } from "../features/catalog";
import {
  PROFILE_SCHEMA_ID,
  WORKSPACE_PRESETS,
  exportProfileDocument,
  validateProfileImport,
} from "./profiles";

/** Rust's `validate_feature_id` shape (src-tauri/src/tool_config.rs). */
const RUST_SHAPE = /^(view:[a-z]+|section:[a-z]+:[a-z]+|(bg|surface|hide):-*[a-z][a-z-]*)$/;

describe("profiles export/import and presets", () => {
  it("exports an allow-listed profile and round-trips valid fields while skipping invalid or extra keys", () => {
    interfaceStore.reset();
    interfaceStore.setSidebarSide("right");

    const doc = exportProfileDocument(get(interfaceStore), "Workstation", ["view:mavi"]);
    expect(doc.schema).toBe(PROFILE_SCHEMA_ID);
    expect(doc.settings.sidebarSide).toBe("right");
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
    expect(validated.patch.zenMode).toBe(true);
    expect(validated.patch.uiFontScale).toBeUndefined();
    expect(validated.disabledFeatures).toEqual(["view:mavi"]);
    expect(validated.skippedFields).toEqual(expect.arrayContaining(["uiFontScale", "evilSecretKey"]));
    expect((validated.patch as Record<string, unknown>).evilSecretKey).toBeUndefined();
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

describe("extended waylode-profile/1 geometry, theme, panelModes, and layoutRef fields", () => {
  it("exports and validates terminalDockHeight, sidebarWidth, sidebarCollapsed, panelModes, themePreference, and layoutRef", () => {
    interfaceStore.reset();
    interfaceStore.setTerminalDockHeight(320);

    const doc = exportProfileDocument(get(interfaceStore), "Split Review", ["view:mavi"], {
      sidebarWidth: 280,
      sidebarCollapsed: true,
      panelModes: { sidebar: "overlay", dock: "docked" },
      themePreference: "dark",
      layoutRef: { source: "repo", name: "Dual Review" },
    });

    expect(doc.settings.terminalDockHeight).toBe(320);
    expect(doc.settings.sidebarWidth).toBe(280);
    expect(doc.settings.sidebarCollapsed).toBe(true);
    expect(doc.settings.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    expect(doc.settings.themePreference).toBe("dark");
    expect(doc.settings.layoutRef).toEqual({ source: "repo", name: "Dual Review" });

    const imported = validateProfileImport(doc);
    expect(imported.ok).toBe(true);
    expect(imported.patch.terminalDockHeight).toBe(320);
    expect(imported.sidebarWidth).toBe(280);
    expect(imported.sidebarCollapsed).toBe(true);
    expect(imported.panelModes).toEqual({ sidebar: "overlay", dock: "docked" });
    expect(imported.themePreference).toBe("dark");
    expect(imported.layoutRef).toEqual({ source: "repo", name: "Dual Review" });
    expect(imported.skippedFields).toEqual([]);
  });

  it("rejects malformed extended profile fields into skippedFields", () => {
    const imported = validateProfileImport({
      schema: PROFILE_SCHEMA_ID,
      name: "Bad Extended",
      settings: {
        terminalDockHeight: -5,
        sidebarWidth: "wide",
        sidebarCollapsed: "yes",
        panelModes: { sidebar: "floating", dock: "docked" },
        themePreference: "neon",
        layoutRef: { source: "evil", name: "x" },
      },
    });
    expect(imported.ok).toBe(true);
    expect(imported.patch.terminalDockHeight).toBeUndefined();
    expect(imported.sidebarWidth).toBeUndefined();
    expect(imported.sidebarCollapsed).toBeUndefined();
    expect(imported.panelModes).toBeUndefined();
    expect(imported.themePreference).toBeUndefined();
    expect(imported.layoutRef).toBeUndefined();
    expect(imported.skippedFields).toEqual(
      expect.arrayContaining([
        "terminalDockHeight",
        "sidebarWidth",
        "sidebarCollapsed",
        "panelModes",
        "themePreference",
        "layoutRef",
      ]),
    );
  });
});
