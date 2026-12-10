import { isViewTab, VIEW_TABS, type ViewTab } from "../repos/persist";
import type { GlobalSurfaceName } from "../features/catalog";
import { reconcileDisabled } from "../features/clamp";
import { get } from "svelte/store";
import { acceptedKeymapOverrides } from "../keyboard/keymap";
import type { HostOS } from "../platform";
import { hostPlatform } from "../stores/platformStore";
import { isThemePreference } from "../stores/themeRuntime";
import { clampSidebarWidth } from "../sidebar/metrics";
import { clampTerminalDockHeight } from "../terminal/dockMetrics";
import { clampPaneHeight, COMMIT_PANE_BOUNDS } from "../ui/paneHeight";
import { isPanelMode } from "../ui/panelModeSchema";
import { isAccentId } from "../ui/accents";
import type { Appearance } from "../ui/color/derive";
import { isBrandLogoPalette, isBrandLogoStyle } from "../ui/appearance/brandLogo";
import { isDensity } from "../ui/appearance/density";
import { normalizeFamily } from "../ui/appearance/fonts";
import type { GitPulseTheme } from "../ui/appearance/themeSchema";
import {
  isFieldLevel,
  isPortableBackdrop,
  validateCustomAccent,
  validateFieldHue,
  validateFloatBlur,
  validateMaterialIntensity,
  validatePortableBackdrop,
  validateRadiusScale,
  validateSavedThemesList,
  validateThemeSlot,
  validateWallpaperIntensity,
} from "../ui/appearance/validate";
import { sanitizeHiddenSections, sanitizeHiddenViews } from "../views/viewVisibility";
import { sanitizeViewOrder } from "../views/viewNav";
import type { InterfacePrefs, SavedInterfaceProfile } from "../stores/interfaceStore";

export const PROFILE_SCHEMA_V1 = "waylode-profile/1" as const;
export const PROFILE_SCHEMA_V2 = "waylode-profile/2" as const;
export const PROFILE_SCHEMA_ID = PROFILE_SCHEMA_V2;

export interface WorkspacePresetSpec {
  readonly id: string;
  readonly name: string;
  readonly summary: string;
  readonly prefsPatch: Partial<InterfacePrefs>;
  /**
   * What the preset turns off, as Settings → Features ids (spec 005). Applied
   * through the feature store, which Rust owns, never through interface
   * preferences. Presets only turn off views, sections, surfaces and
   * background work, never a protection or a `hide:*` element. A preset
   * disables through this list alone: it never also writes the cosmetic
   * `hiddenViews` / `hiddenSections` / `hiddenSurfaces` for the same thing.
   */
  readonly disabledFeatures: readonly string[];
}

/** Built-in workspace presets, also offered on first-run onboarding ("choose what you use"). */
export const WORKSPACE_PRESETS: readonly WorkspacePresetSpec[] = [
  {
    id: "full-agentic",
    name: "Full Agentic",
    summary: "Every view, surface, Mavi, DevMap, Manvi, and live background worker enabled.",
    disabledFeatures: [],
    prefsPatch: {
      hiddenViews: [],
      hiddenSections: [],
      hiddenSurfaces: [],
      statusBarMode: "full",
      showHarnessBadges: true,
      zenMode: false,
      activeProfileId: "full-agentic",
    },
  },
  {
    id: "pure-git",
    name: "Pure Git",
    summary: "Worktrees, commits, diffs, and Insights pulse without agent planes or AI policy chrome.",
    disabledFeatures: ["view:mavi", "surface:agents"],
    prefsPatch: {
      hiddenViews: [],
      statusBarMode: "full",
      showHarnessBadges: false,
      activeProfileId: "pure-git",
    },
  },
  {
    id: "minimal",
    name: "Minimal",
    summary: "Distraction-free Explorer and History graph with minimal status bar and background fetch paused.",
    disabledFeatures: [
      "view:mavi",
      "view:insights",
      "surface:fleet",
      "surface:agents",
      "bg:ci-watch",
      "bg:devmap-live-refresh",
    ],
    prefsPatch: {
      hiddenViews: [],
      statusBarMode: "minimal",
      showHarnessBadges: false,
      activeProfileId: "minimal",
    },
  },
];

export const PROFILE_APPEARANCE_KEYS = [
  "themePreference",
  "accent",
  "customAccent",
  "density",
  "radiusScale",
  "fontUi",
  "fontMono",
  "uiFontScale",
  "materialIntensity",
  "floatBlur",
  "fieldLevel",
  "fieldHue",
  "reduceMotion",
  "reduceTransparency",
  "backdrop",
  "wallpaperIntensity",
  "wallpaperMotion",
  "logoStyle",
  "logoPalette",
  "nativeGlass",
  "highRefresh",
] as const;

export const PROFILE_THEME_KEYS = [
  "customTheme",
  "customThemeByAppearance",
  "savedThemes",
] as const;

export const PROFILE_LAYOUT_KEYS = [
  "sidebarLayout",
  "panelModes",
  "terminalDockHeight",
  "commitPaneHeight",
  "statusBarMode",
  "statusBarWidgets",
  "sidebarSide",
  "terminalDockPosition",
  "zenMode",
  "hiddenViews",
  "hiddenSections",
  "viewOrder",
  "hiddenSurfaces",
  "showHarnessBadges",
  "showGraphAvatars",
  "diffLayout",
  "diffWordWrap",
  "diffSyntaxHighlight",
  "tabWidth",
] as const;

export const PROFILE_ALLOWLIST_KEYS = [
  ...PROFILE_APPEARANCE_KEYS,
  ...PROFILE_THEME_KEYS,
  ...PROFILE_LAYOUT_KEYS,
  "keymapOverrides",
] as const;

/**
 * The profile settings key for what is turned off. It is not an interface
 * preference: it travels in the document but is applied through the feature
 * store, and an import filters it through the same validation Rust applies.
 */
export const PROFILE_FEATURES_KEY = "disabledFeatures";

const APPEARANCE_KEY_SET: ReadonlySet<string> = new Set(PROFILE_APPEARANCE_KEYS);
const THEME_KEY_SET: ReadonlySet<string> = new Set(PROFILE_THEME_KEYS);
const LAYOUT_KEY_SET: ReadonlySet<string> = new Set(PROFILE_LAYOUT_KEYS);
const SURFACE_IDS: ReadonlySet<string> = new Set(["fleet", "tasks", "agents"]);
const TOP_LEVEL_V2_KEYS: ReadonlySet<string> = new Set([
  "schema",
  "name",
  "exportedAt",
  "appearance",
  "themes",
  "layout",
  "keymap",
  "disabledFeatures",
]);

export interface ProfileThemesSection {
  readonly customTheme: GitPulseTheme | null;
  readonly customThemeByAppearance: Readonly<Record<Appearance, GitPulseTheme | null>>;
  readonly savedThemes: readonly GitPulseTheme[];
}

export interface ProfileDocumentV2 {
  readonly schema: typeof PROFILE_SCHEMA_V2;
  readonly name: string;
  readonly exportedAt: number;
  readonly appearance: Record<string, unknown>;
  readonly themes: ProfileThemesSection;
  readonly layout: Record<string, unknown>;
  readonly keymap: Record<string, string>;
  readonly disabledFeatures: readonly string[];
}

export type ProfileDocument = ProfileDocumentV2;

export function exportProfileDocument(
  prefs: InterfacePrefs,
  name: string,
  disabledFeatures: readonly string[] = [],
): ProfileDocumentV2 {
  const appearance: Record<string, unknown> = {};
  for (const key of PROFILE_APPEARANCE_KEYS) {
    if (key === "backdrop") {
      // Custom wallpapers stay in IndexedDB and are never exported in portable JSON.
      if (isPortableBackdrop(prefs.backdrop)) {
        appearance.backdrop = prefs.backdrop;
      }
      continue;
    }
    if (key === "materialIntensity") {
      appearance.materialIntensity = {
        dark: prefs.materialIntensity.dark,
        light: prefs.materialIntensity.light,
      };
      continue;
    }
    appearance[key] = prefs[key];
  }

  const themes: ProfileThemesSection = {
    customTheme: prefs.customTheme,
    customThemeByAppearance: {
      dark: prefs.customThemeByAppearance?.dark ?? null,
      light: prefs.customThemeByAppearance?.light ?? null,
    },
    savedThemes: [...prefs.savedThemes],
  };

  const layout: Record<string, unknown> = {};
  for (const key of PROFILE_LAYOUT_KEYS) {
    if (key === "sidebarLayout") {
      layout.sidebarLayout = {
        width: prefs.sidebarLayout.width,
        collapsed: prefs.sidebarLayout.collapsed,
      };
      continue;
    }
    if (key === "panelModes") {
      layout.panelModes = {
        sidebar: prefs.panelModes.sidebar,
        dock: prefs.panelModes.dock,
      };
      continue;
    }
    if (key === "statusBarWidgets") {
      layout.statusBarWidgets = { ...prefs.statusBarWidgets };
      continue;
    }
    const val = prefs[key];
    layout[key] = Array.isArray(val) ? [...val] : val;
  }

  return {
    schema: PROFILE_SCHEMA_V2,
    name: name.trim() || "Waylode Profile",
    exportedAt: Date.now(),
    appearance,
    themes,
    layout,
    keymap: { ...prefs.keymapOverrides },
    disabledFeatures: [...disabledFeatures],
  };
}

export interface ProfileUpgradeResult {
  readonly ok: true;
  readonly document: Record<string, unknown>;
  readonly unknownKeys: readonly string[];
}

export interface ProfileUpgradeError {
  readonly ok: false;
  readonly error: string;
}

/**
 * Upgrades a legacy flat `waylode-profile/1` document into a sectioned
 * `waylode-profile/2` object in memory for unified validation.
 */
export function upgradeProfileV1ToV2(
  raw: Record<string, unknown>,
): ProfileUpgradeResult | ProfileUpgradeError {
  const rawSettings = raw.settings;
  if (!rawSettings || typeof rawSettings !== "object" || Array.isArray(rawSettings)) {
    return { ok: false, error: "Profile settings must be an object." };
  }
  const appearance: Record<string, unknown> = {};
  const themes: Record<string, unknown> = {};
  const layout: Record<string, unknown> = {};
  const unknownKeys: string[] = [];
  let hasKeymap = false;
  let keymap: unknown;
  let hasDisabledFeatures = false;
  let disabledFeatures: unknown;

  for (const [key, val] of Object.entries(rawSettings as Record<string, unknown>)) {
    if (APPEARANCE_KEY_SET.has(key)) {
      appearance[key] = val;
    } else if (THEME_KEY_SET.has(key)) {
      themes[key] = val;
    } else if (LAYOUT_KEY_SET.has(key)) {
      layout[key] = val;
    } else if (key === "keymapOverrides") {
      hasKeymap = true;
      keymap = val;
    } else if (key === PROFILE_FEATURES_KEY) {
      hasDisabledFeatures = true;
      disabledFeatures = val;
    } else {
      unknownKeys.push(key);
    }
  }

  const upgraded: Record<string, unknown> = {
    schema: PROFILE_SCHEMA_V2,
    ...(raw.name !== undefined ? { name: raw.name } : {}),
    ...(raw.exportedAt !== undefined ? { exportedAt: raw.exportedAt } : {}),
    appearance,
    ...(Object.keys(themes).length > 0 ? { themes } : {}),
    layout,
    ...(hasKeymap ? { keymap } : {}),
    ...(hasDisabledFeatures ? { disabledFeatures } : {}),
  };

  return { ok: true, document: upgraded, unknownKeys };
}

export interface ProfileImportValidation {
  readonly ok: boolean;
  readonly name: string;
  readonly patch: Partial<InterfacePrefs>;
  /**
   * The ids the profile turns off, kept to the ones this build knows and may
   * turn off; null when the profile does not carry the field. The caller
   * applies it through the feature store.
   */
  readonly disabledFeatures: readonly string[] | null;
  readonly skippedFields: readonly string[];
  readonly errors: readonly string[];
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return Boolean(value) && typeof value === "object" && !Array.isArray(value);
}

/**
 * Validates and sanitizes an imported `waylode-profile/2` document (or legacy
 * `waylode-profile/1` document upgraded in memory via `upgradeProfileV1ToV2`).
 * Applies every valid allow-listed field, lists and skips every invalid or
 * unknown field, and validates all embedded themes through `validateTheme`.
 */
export function validateProfileImport(
  raw: unknown,
  // The host the keymap is judged on, as App.svelte reads it.
  os: HostOS = get(hostPlatform).os,
): ProfileImportValidation {
  if (!isPlainObject(raw)) {
    return { ok: false, name: "", patch: {}, disabledFeatures: null, skippedFields: [], errors: ["Profile must be a JSON object."] };
  }

  let doc: Record<string, unknown>;
  const skippedFields: string[] = [];

  if (raw.schema === PROFILE_SCHEMA_V1) {
    const upgraded = upgradeProfileV1ToV2(raw);
    if (!upgraded.ok) {
      return { ok: false, name: "", patch: {}, disabledFeatures: null, skippedFields: [], errors: [upgraded.error] };
    }
    doc = upgraded.document;
    skippedFields.push(...upgraded.unknownKeys);
  } else if (raw.schema === PROFILE_SCHEMA_V2) {
    doc = raw;
  } else {
    return {
      ok: false,
      name: "",
      patch: {},
      disabledFeatures: null,
      skippedFields: [],
      errors: [`Unsupported or missing schema; expected "${PROFILE_SCHEMA_V2}" or "${PROFILE_SCHEMA_V1}".`],
    };
  }

  for (const key of Object.keys(doc)) {
    if (!TOP_LEVEL_V2_KEYS.has(key)) {
      skippedFields.push(key);
    }
  }

  const name = typeof doc.name === "string" && doc.name.trim() ? doc.name.trim().slice(0, 80) : "Imported Profile";
  const patch: { -readonly [K in keyof InterfacePrefs]?: InterfacePrefs[K] } = {};
  let disabledFeatures: string[] | null = null;

  // --- appearance section ---------------------------------------------------
  if (doc.appearance !== undefined) {
    if (!isPlainObject(doc.appearance)) {
      skippedFields.push("appearance");
    } else {
      for (const [key, val] of Object.entries(doc.appearance)) {
        if (!APPEARANCE_KEY_SET.has(key)) {
          skippedFields.push(key);
          continue;
        }
        switch (key) {
          case "themePreference":
            if (isThemePreference(val)) patch.themePreference = val;
            else skippedFields.push(key);
            break;
          case "accent":
            if (isAccentId(val)) patch.accent = val;
            else skippedFields.push(key);
            break;
          case "customAccent": {
            const hex = validateCustomAccent(val);
            if (hex !== null) patch.customAccent = hex;
            else skippedFields.push(key);
            break;
          }
          case "density":
            if (isDensity(val)) patch.density = val;
            else skippedFields.push(key);
            break;
          case "radiusScale": {
            const scale = validateRadiusScale(val);
            if (scale !== null) patch.radiusScale = scale;
            else skippedFields.push(key);
            break;
          }
          case "fontUi":
          case "fontMono": {
            const family = normalizeFamily(val);
            if (family === null) skippedFields.push(key);
            else patch[key] = family;
            break;
          }
          case "uiFontScale":
            if (typeof val === "number" && Number.isFinite(val) && val >= 0.75 && val <= 1.5) {
              patch.uiFontScale = val;
            } else skippedFields.push(key);
            break;
          case "materialIntensity": {
            const intensity = validateMaterialIntensity(val);
            if (intensity !== null) patch.materialIntensity = intensity;
            else skippedFields.push(key);
            break;
          }
          case "floatBlur": {
            const blur = validateFloatBlur(val);
            if (blur !== null) patch.floatBlur = blur;
            else skippedFields.push(key);
            break;
          }
          case "fieldLevel":
            if (isFieldLevel(val)) patch.fieldLevel = val;
            else skippedFields.push(key);
            break;
          case "fieldHue": {
            const hue = validateFieldHue(val);
            if (hue !== null) patch.fieldHue = hue;
            else skippedFields.push(key);
            break;
          }
          case "backdrop": {
            // Custom raster wallpapers live in IndexedDB and are never imported.
            const backdrop = validatePortableBackdrop(val);
            if (backdrop !== null) patch.backdrop = backdrop;
            else skippedFields.push(key);
            break;
          }
          case "wallpaperIntensity": {
            const intensity = validateWallpaperIntensity(val);
            if (intensity !== null) patch.wallpaperIntensity = intensity;
            else skippedFields.push(key);
            break;
          }
          case "logoStyle":
            if (isBrandLogoStyle(val)) patch.logoStyle = val;
            else skippedFields.push(key);
            break;
          case "logoPalette":
            if (isBrandLogoPalette(val)) patch.logoPalette = val;
            else skippedFields.push(key);
            break;
          case "reduceMotion":
          case "reduceTransparency":
          case "wallpaperMotion":
          case "nativeGlass":
          case "highRefresh":
            if (typeof val === "boolean") (patch as Record<string, unknown>)[key] = val;
            else skippedFields.push(key);
            break;
          default:
            skippedFields.push(key);
            break;
        }
      }
    }
  }

  // --- themes section -------------------------------------------------------
  if (doc.themes !== undefined) {
    if (!isPlainObject(doc.themes)) {
      skippedFields.push("themes");
    } else {
      for (const [key, val] of Object.entries(doc.themes)) {
        if (!THEME_KEY_SET.has(key)) {
          skippedFields.push(`themes.${key}`);
          continue;
        }
        switch (key) {
          case "customTheme": {
            const checked = validateThemeSlot(val);
            if (checked.ok) patch.customTheme = checked.theme;
            else skippedFields.push("themes.customTheme");
            break;
          }
          case "customThemeByAppearance": {
            if (!isPlainObject(val)) {
              skippedFields.push("themes.customThemeByAppearance");
              break;
            }
            const nextSlots: Record<Appearance, GitPulseTheme | null> = { dark: null, light: null };
            let anySlotValid = false;
            for (const [slotKey, slotVal] of Object.entries(val)) {
              if (slotKey !== "dark" && slotKey !== "light") {
                skippedFields.push(`themes.customThemeByAppearance.${slotKey}`);
                continue;
              }
              const checked = validateThemeSlot(slotVal, slotKey);
              if (checked.ok) {
                nextSlots[slotKey] = checked.theme;
                anySlotValid = true;
              } else {
                skippedFields.push(`themes.customThemeByAppearance.${slotKey}`);
              }
            }
            if (anySlotValid) {
              patch.customThemeByAppearance = nextSlots;
            }
            break;
          }
          case "savedThemes": {
            const checked = validateSavedThemesList(val);
            if (!checked.ok) {
              skippedFields.push("themes.savedThemes");
            } else {
              patch.savedThemes = checked.themes;
              if (checked.droppedCount > 0) {
                skippedFields.push(`themes.savedThemes (${checked.droppedCount} invalid or duplicate)`);
              }
            }
            break;
          }
          default:
            skippedFields.push(`themes.${key}`);
            break;
        }
      }
      // Keep customThemeByAppearance in sync if only customTheme was supplied.
      if (patch.customTheme !== undefined && patch.customThemeByAppearance === undefined) {
        patch.customThemeByAppearance = {
          dark: patch.customTheme?.appearance === "dark" ? patch.customTheme : null,
          light: patch.customTheme?.appearance === "light" ? patch.customTheme : null,
        };
      }
    }
  }

  // --- layout section -------------------------------------------------------
  if (doc.layout !== undefined) {
    if (!isPlainObject(doc.layout)) {
      skippedFields.push("layout");
    } else {
      for (const [key, val] of Object.entries(doc.layout)) {
        if (!LAYOUT_KEY_SET.has(key)) {
          skippedFields.push(key);
          continue;
        }
        switch (key) {
          case "sidebarLayout": {
            if (
              isPlainObject(val) &&
              typeof val.width === "number" &&
              Number.isFinite(val.width) &&
              typeof val.collapsed === "boolean"
            ) {
              patch.sidebarLayout = {
                width: clampSidebarWidth(val.width),
                collapsed: val.collapsed,
              };
            } else {
              skippedFields.push(key);
            }
            break;
          }
          case "panelModes": {
            if (isPlainObject(val) && isPanelMode(val.sidebar) && isPanelMode(val.dock)) {
              patch.panelModes = { sidebar: val.sidebar, dock: val.dock };
            } else {
              skippedFields.push(key);
            }
            break;
          }
          case "terminalDockHeight":
            if (typeof val === "number" && Number.isFinite(val) && val > 0) {
              patch.terminalDockHeight = clampTerminalDockHeight(val);
            } else skippedFields.push(key);
            break;
          case "commitPaneHeight":
            if (typeof val === "number" && Number.isFinite(val) && val > 0) {
              patch.commitPaneHeight = clampPaneHeight(val, COMMIT_PANE_BOUNDS);
            } else skippedFields.push(key);
            break;
          case "hiddenViews": {
            if (!Array.isArray(val)) { skippedFields.push(key); break; }
            const valid = sanitizeHiddenViews(val);
            if (valid.length !== val.length && val.some((x) => !isViewTab(x))) {
              skippedFields.push(key);
              break;
            }
            patch.hiddenViews = valid;
            break;
          }
          case "hiddenSections": {
            if (!Array.isArray(val)) { skippedFields.push(key); break; }
            const cleaned = sanitizeHiddenSections(val);
            if (cleaned.length !== val.length) { skippedFields.push(key); break; }
            patch.hiddenSections = cleaned;
            break;
          }
          case "viewOrder": {
            if (!Array.isArray(val) || val.some((v) => !isViewTab(v))) {
              skippedFields.push(key);
              break;
            }
            patch.viewOrder = sanitizeViewOrder(val as ViewTab[]);
            break;
          }
          case "hiddenSurfaces": {
            if (!Array.isArray(val) || val.some((v) => typeof v !== "string" || !SURFACE_IDS.has(v))) {
              skippedFields.push(key);
              break;
            }
            patch.hiddenSurfaces = [...new Set(val)] as GlobalSurfaceName[];
            break;
          }
          case "sidebarSide":
            if (val === "left" || val === "right") patch.sidebarSide = val;
            else skippedFields.push(key);
            break;
          case "terminalDockPosition":
            if (val === "bottom" || val === "right") patch.terminalDockPosition = val;
            else skippedFields.push(key);
            break;
          case "zenMode":
          case "showHarnessBadges":
          case "showGraphAvatars":
          case "diffWordWrap":
          case "diffSyntaxHighlight":
            if (typeof val === "boolean") (patch as Record<string, unknown>)[key] = val;
            else skippedFields.push(key);
            break;
          case "statusBarMode":
            if (val === "full" || val === "minimal" || val === "hidden") patch.statusBarMode = val;
            else skippedFields.push(key);
            break;
          case "diffLayout":
            if (val === "unified" || val === "split") patch.diffLayout = val;
            else skippedFields.push(key);
            break;
          case "tabWidth":
            if (val === 2 || val === 4 || val === 8) patch.tabWidth = val;
            else skippedFields.push(key);
            break;
          case "statusBarWidgets":
            if (isPlainObject(val)) {
              patch.statusBarWidgets = {
                language: typeof val.language === "boolean" ? val.language : true,
                cadence: typeof val.cadence === "boolean" ? val.cadence : true,
                host_load: typeof val.host_load === "boolean" ? val.host_load : true,
                manvi: typeof val.manvi === "boolean" ? val.manvi : true,
                palette: typeof val.palette === "boolean" ? val.palette : true,
                shortcuts: typeof val.shortcuts === "boolean" ? val.shortcuts : true,
              };
            } else skippedFields.push(key);
            break;
          default:
            skippedFields.push(key);
            break;
        }
      }
    }
  }

  // --- keymap section -------------------------------------------------------
  if (doc.keymap !== undefined) {
    if (isPlainObject(doc.keymap)) {
      const clean: Record<string, string> = {};
      for (const [k, v] of Object.entries(doc.keymap)) {
        if (typeof v === "string" && k.length <= 80 && v.length <= 64) clean[k] = v;
        else skippedFields.push(`keymapOverrides: ${k.slice(0, 80)}`);
      }
      // The same judge Settings and the key handler use: a bare letter, Escape,
      // a reserved chord or a conflict is dropped, with the reason, and the
      // rest of the profile still applies.
      const { accepted, rejected } = acceptedKeymapOverrides(clean, os);
      for (const problem of rejected) {
        skippedFields.push(`keymapOverrides: ${problem.actionId} (${problem.reason})`);
      }
      patch.keymapOverrides = accepted;
    } else {
      skippedFields.push("keymap");
    }
  }

  // --- disabledFeatures section ---------------------------------------------
  if (doc.disabledFeatures !== undefined) {
    if (!Array.isArray(doc.disabledFeatures)) {
      skippedFields.push(PROFILE_FEATURES_KEY);
    } else {
      // Rust refuses a save that carries an id it cannot parse, so nothing
      // the catalog does not list (or that is pinned on) is passed on.
      disabledFeatures = reconcileDisabled(doc.disabledFeatures);
      const kept = new Set(disabledFeatures);
      for (const entry of doc.disabledFeatures) {
        if (typeof entry !== "string" || !kept.has(entry)) {
          skippedFields.push(`${PROFILE_FEATURES_KEY}: ${typeof entry === "string" ? entry.slice(0, 64) : typeof entry}`);
        }
      }
    }
  }

  // One store decides what is off: what the profile turns off through the
  // feature list is not also written as a cosmetic hide.
  if (disabledFeatures !== null) {
    const off = new Set(disabledFeatures);
    if (patch.hiddenSurfaces) {
      patch.hiddenSurfaces = patch.hiddenSurfaces.filter((surface) => !off.has(`surface:${surface}`));
    }
    if (patch.hiddenViews) {
      patch.hiddenViews = patch.hiddenViews.filter((view) => !off.has(`view:${view}`));
    }
    if (patch.hiddenSections) {
      patch.hiddenSections = patch.hiddenSections.filter((section) => !off.has(`section:${section}`));
    }
  }

  return { ok: true, name, patch, disabledFeatures, skippedFields, errors: [] };
}

export function buildSavedProfile(
  prefs: InterfacePrefs,
  id: string,
  name: string,
  disabledFeatures: readonly string[] = [],
): SavedInterfaceProfile {
  const doc = exportProfileDocument(prefs, name, disabledFeatures);
  return {
    id,
    name: name.trim() || "Custom Profile",
    schema: PROFILE_SCHEMA_V2,
    createdAt: Date.now(),
    payload: {
      appearance: doc.appearance,
      themes: doc.themes,
      layout: doc.layout,
      keymap: doc.keymap,
      disabledFeatures: doc.disabledFeatures,
    },
  };
}

export function presetByProfileId(id: string): WorkspacePresetSpec | undefined {
  return WORKSPACE_PRESETS.find((p) => p.id === id);
}

export const DEFAULT_VIEW_ORDER: readonly ViewTab[] = [...VIEW_TABS];
