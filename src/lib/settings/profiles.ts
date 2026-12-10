import { isViewTab, VIEW_TABS, type ViewTab } from "../repos/persist";
import type { GlobalSurfaceName } from "../features/catalog";
import { reconcileDisabled } from "../features/clamp";
import { get } from "svelte/store";
import { acceptedKeymapOverrides } from "../keyboard/keymap";
import type { HostOS } from "../platform";
import { hostPlatform } from "../stores/platformStore";
import { isAccentId } from "../ui/accents";
import { formatHex, parseHex } from "../ui/color/oklch";
import { normalizeFamily } from "../ui/appearance/fonts";
import { sanitizeHiddenSections, sanitizeHiddenViews } from "../views/viewVisibility";
import { sanitizeViewOrder } from "../views/viewNav";
import { DEFAULT_PANEL_MODES, isPanelMode, sanitizePanelModes } from "../ui/panelModeConfig";
import type { InterfacePrefs, SavedInterfaceProfile } from "../stores/interfaceStore";

export const PROFILE_SCHEMA_ID = "waylode-profile/1" as const;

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
      sidebarSide: "left",
      terminalDockPosition: "bottom",
      density: "comfortable",
      diffLayout: "unified",
      panelModes: { sidebar: "docked", dock: "docked" },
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
      hiddenSections: [],
      hiddenSurfaces: [],
      statusBarMode: "full",
      showHarnessBadges: false,
      zenMode: false,
      sidebarSide: "left",
      terminalDockPosition: "bottom",
      density: "comfortable",
      diffLayout: "unified",
      panelModes: { sidebar: "docked", dock: "docked" },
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
      hiddenSections: [],
      hiddenSurfaces: [],
      statusBarMode: "minimal",
      showHarnessBadges: false,
      zenMode: false,
      sidebarSide: "left",
      terminalDockPosition: "bottom",
      density: "compact",
      diffLayout: "unified",
      panelModes: { sidebar: "overlay", dock: "overlay" },
      activeProfileId: "minimal",
    },
  },
  {
    id: "code-review",
    name: "Code Review",
    summary: "Compact density with side-by-side split diffs, right-edge terminal dock, and overlay sidebar.",
    disabledFeatures: [],
    prefsPatch: {
      hiddenViews: [],
      hiddenSections: [],
      hiddenSurfaces: [],
      statusBarMode: "full",
      showHarnessBadges: true,
      zenMode: false,
      sidebarSide: "left",
      terminalDockPosition: "right",
      density: "compact",
      diffLayout: "split",
      panelModes: { sidebar: "overlay", dock: "docked" },
      activeProfileId: "code-review",
    },
  },
  {
    id: "compact-focus",
    name: "Compact Focus",
    summary: "High-density workspace with right-side overlay sidebar, overlay dock, and quiet background workers.",
    disabledFeatures: [
      "surface:fleet",
      "bg:ci-watch",
      "bg:devmap-live-refresh",
    ],
    prefsPatch: {
      hiddenViews: [],
      hiddenSections: [],
      hiddenSurfaces: [],
      statusBarMode: "minimal",
      showHarnessBadges: false,
      zenMode: false,
      sidebarSide: "right",
      terminalDockPosition: "bottom",
      density: "compact",
      diffLayout: "unified",
      panelModes: { sidebar: "overlay", dock: "overlay" },
      activeProfileId: "compact-focus",
    },
  },
];

export const PROFILE_ALLOWLIST_KEYS = [
  "accent",
  "customAccent",
  "density",
  "radiusScale",
  "fontUi",
  "fontMono",
  "uiFontScale",
  "reduceMotion",
  "reduceTransparency",
  "contrastPreference",
  "statusBarMode",
  "statusBarWidgets",
  "sidebarSide",
  "terminalDockPosition",
  "panelModes",
  "zenMode",
  "hiddenViews",
  "hiddenSections",
  "viewOrder",
  "hiddenSurfaces",
  "keymapOverrides",
  "showHarnessBadges",
  "showGraphAvatars",
  "diffLayout",
  "diffWordWrap",
  "diffSyntaxHighlight",
  "tabWidth",
] as const;

/**
 * The profile settings key for what is turned off. It is not an interface
 * preference: it travels in the document but is applied through the feature
 * store, and an import filters it through the same validation Rust applies.
 */
export const PROFILE_FEATURES_KEY = "disabledFeatures";

const ALLOWLIST_SET: ReadonlySet<string> = new Set([...PROFILE_ALLOWLIST_KEYS, PROFILE_FEATURES_KEY]);
const SURFACE_IDS: ReadonlySet<string> = new Set(["fleet", "tasks", "agents"]);

export interface ProfileDocument {
  readonly schema: typeof PROFILE_SCHEMA_ID;
  readonly name: string;
  readonly exportedAt: number;
  readonly settings: Record<string, unknown>;
}

export function exportProfileDocument(
  prefs: InterfacePrefs,
  name: string,
  disabledFeatures: readonly string[] = [],
): ProfileDocument {
  const settings: Record<string, unknown> = {};
  for (const key of PROFILE_ALLOWLIST_KEYS) {
    settings[key] = prefs[key];
  }
  settings[PROFILE_FEATURES_KEY] = [...disabledFeatures];
  return {
    schema: PROFILE_SCHEMA_ID,
    name: name.trim() || "Waylode Profile",
    exportedAt: Date.now(),
    settings,
  };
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

/**
 * Validates and sanitizes an imported `waylode-profile/1` document.
 * Applies every valid allow-listed field, lists and skips every invalid or
 * unknown field, and ignores everything outside `PROFILE_ALLOWLIST_KEYS`.
 */
export function validateProfileImport(
  raw: unknown,
  // The host the keymap is judged on, as App.svelte reads it.
  os: HostOS = get(hostPlatform).os,
): ProfileImportValidation {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return { ok: false, name: "", patch: {}, disabledFeatures: null, skippedFields: [], errors: ["Profile must be a JSON object."] };
  }
  const obj = raw as Record<string, unknown>;
  if (obj.schema !== PROFILE_SCHEMA_ID) {
    return {
      ok: false,
      name: "",
      patch: {},
      disabledFeatures: null,
      skippedFields: [],
      errors: [`Unsupported or missing schema; expected "${PROFILE_SCHEMA_ID}".`],
    };
  }
  const rawSettings = obj.settings;
  if (!rawSettings || typeof rawSettings !== "object" || Array.isArray(rawSettings)) {
    return { ok: false, name: "", patch: {}, disabledFeatures: null, skippedFields: [], errors: ["Profile settings must be an object."] };
  }

  const name = typeof obj.name === "string" && obj.name.trim() ? obj.name.trim().slice(0, 80) : "Imported Profile";
  const patch: { -readonly [K in keyof InterfacePrefs]?: InterfacePrefs[K] } = {};
  const skippedFields: string[] = [];
  let disabledFeatures: string[] | null = null;

  for (const [key, val] of Object.entries(rawSettings as Record<string, unknown>)) {
    if (!ALLOWLIST_SET.has(key)) {
      skippedFields.push(key);
      continue;
    }
    switch (key) {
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
      case PROFILE_FEATURES_KEY: {
        if (!Array.isArray(val)) { skippedFields.push(key); break; }
        // Rust refuses a save that carries an id it cannot parse, so nothing
        // the catalog does not list (or that is pinned on) is passed on.
        disabledFeatures = reconcileDisabled(val);
        const kept = new Set(disabledFeatures);
        for (const entry of val) {
          if (typeof entry !== "string" || !kept.has(entry)) {
            skippedFields.push(`${key}: ${typeof entry === "string" ? entry.slice(0, 64) : typeof entry}`);
          }
        }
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
      case "panelModes":
        if (val && typeof val === "object" && !Array.isArray(val)) {
          const rec = val as Record<string, unknown>;
          if (rec.sidebar !== undefined && !isPanelMode(rec.sidebar)) {
            skippedFields.push("panelModes.sidebar");
          }
          if (rec.dock !== undefined && !isPanelMode(rec.dock)) {
            skippedFields.push("panelModes.dock");
          }
          patch.panelModes = {
            sidebar: isPanelMode(rec.sidebar) ? rec.sidebar : DEFAULT_PANEL_MODES.sidebar,
            dock: isPanelMode(rec.dock) ? rec.dock : DEFAULT_PANEL_MODES.dock,
          };
        } else {
          skippedFields.push(key);
        }
        break;
      case "zenMode":
      case "reduceMotion":
      case "reduceTransparency":
      case "showHarnessBadges":
      case "showGraphAvatars":
      case "diffWordWrap":
      case "diffSyntaxHighlight":
        if (typeof val === "boolean") (patch as Record<string, unknown>)[key] = val;
        else skippedFields.push(key);
        break;
      case "uiFontScale":
        if (typeof val === "number" && Number.isFinite(val) && val >= 0.75 && val <= 1.5) {
          patch.uiFontScale = val;
        } else skippedFields.push(key);
        break;
      case "radiusScale":
        if (typeof val === "number" && Number.isFinite(val) && val >= 0 && val <= 2) {
          patch.radiusScale = val;
        } else skippedFields.push(key);
        break;
      case "statusBarMode":
        if (val === "full" || val === "minimal" || val === "hidden") patch.statusBarMode = val;
        else skippedFields.push(key);
        break;
      case "density":
        if (val === "compact" || val === "comfortable" || val === "spacious") patch.density = val;
        else skippedFields.push(key);
        break;
      case "contrastPreference":
        if (val === "auto" || val === "standard" || val === "more") patch.contrastPreference = val;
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
      case "keymapOverrides":
        if (val && typeof val === "object" && !Array.isArray(val)) {
          const clean: Record<string, string> = {};
          for (const [k, v] of Object.entries(val as Record<string, unknown>)) {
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
        } else skippedFields.push(key);
        break;
      case "accent":
        if (isAccentId(val)) patch.accent = val;
        else skippedFields.push(key);
        break;
      case "customAccent": {
        // A hex colour or "" (no custom accent); it is stored in canonical form.
        const parsed = typeof val === "string" && val !== "" ? parseHex(val) : null;
        if (val === "") patch.customAccent = "";
        else if (parsed) patch.customAccent = formatHex(parsed);
        else skippedFields.push(key);
        break;
      }
      case "fontUi":
      case "fontMono": {
        // A local family NAME only (letters, digits, spaces, hyphens), the validator the
        // theme file and Settings use: nothing that could reach a stylesheet as more.
        const family = normalizeFamily(val);
        if (family === null) skippedFields.push(key);
        else patch[key] = family;
        break;
      }
      case "statusBarWidgets":
        if (val && typeof val === "object" && !Array.isArray(val)) {
          const rec = val as Record<string, unknown>;
          patch.statusBarWidgets = {
            language: typeof rec.language === "boolean" ? rec.language : true,
            cadence: typeof rec.cadence === "boolean" ? rec.cadence : true,
            host_load: typeof rec.host_load === "boolean" ? rec.host_load : true,
            manvi: typeof rec.manvi === "boolean" ? rec.manvi : true,
            palette: typeof rec.palette === "boolean" ? rec.palette : true,
            shortcuts: typeof rec.shortcuts === "boolean" ? rec.shortcuts : true,
          };
        } else skippedFields.push(key);
        break;
      default:
        // An allow-listed key with no validator above is skipped, never copied.
        skippedFields.push(key);
        break;
    }
  }

  // One store decides what is off: what the profile turns off through the
  // feature list is not also written as a cosmetic hide.
  if (disabledFeatures !== null) {
    const off = new Set(disabledFeatures);
    if (patch.hiddenSurfaces) {
      patch.hiddenSurfaces = patch.hiddenSurfaces.filter((name) => !off.has(`surface:${name}`));
    }
    if (patch.hiddenViews) {
      patch.hiddenViews = patch.hiddenViews.filter((view) => !off.has(`view:${view}`));
    }
    if (patch.hiddenSections) {
      patch.hiddenSections = patch.hiddenSections.filter((key) => !off.has(`section:${key}`));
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
  return {
    id,
    name: name.trim() || "Custom Profile",
    schema: PROFILE_SCHEMA_ID,
    createdAt: Date.now(),
    payload: exportProfileDocument(prefs, name, disabledFeatures).settings,
  };
}

export function presetByProfileId(id: string): WorkspacePresetSpec | undefined {
  return WORKSPACE_PRESETS.find((p) => p.id === id);
}

export interface LayoutErgonomicsBadge {
  readonly id: string;
  readonly label: string;
}

/**
 * Summarizes the active layout geometry of a preset or saved profile payload
 * into short, consistent badges for Settings, Onboarding, and the Command
 * Palette. Falls back safely when older saved profiles omit newer fields.
 */
export function describeLayoutErgonomics(
  settings: Partial<
    Pick<InterfacePrefs, "sidebarSide" | "terminalDockPosition" | "density" | "diffLayout" | "panelModes">
  > | Record<string, unknown>,
): LayoutErgonomicsBadge[] {
  const rec = settings as Record<string, unknown>;
  const badges: LayoutErgonomicsBadge[] = [];
  if (rec.sidebarSide === "left" || rec.sidebarSide === "right") {
    badges.push({ id: "sidebar", label: `Sidebar ${rec.sidebarSide}` });
  }
  if (rec.terminalDockPosition === "bottom" || rec.terminalDockPosition === "right") {
    badges.push({ id: "dock", label: `Dock ${rec.terminalDockPosition}` });
  }
  if (rec.panelModes && typeof rec.panelModes === "object" && !Array.isArray(rec.panelModes)) {
    const modes = sanitizePanelModes(rec.panelModes);
    const label =
      modes.sidebar === modes.dock
        ? `${modes.sidebar === "overlay" ? "Overlay" : "Docked"} panels`
        : `Sidebar ${modes.sidebar} · Dock ${modes.dock}`;
    badges.push({ id: "panelModes", label });
  }
  if (rec.density === "compact" || rec.density === "comfortable" || rec.density === "spacious") {
    const densityLabel = rec.density[0].toUpperCase() + rec.density.slice(1);
    badges.push({ id: "density", label: densityLabel });
  }
  if (rec.diffLayout === "unified" || rec.diffLayout === "split") {
    badges.push({ id: "diffLayout", label: rec.diffLayout === "split" ? "Split diff" : "Unified diff" });
  }
  return badges;
}

export function formatLayoutSummary(
  settings: Partial<
    Pick<InterfacePrefs, "sidebarSide" | "terminalDockPosition" | "density" | "diffLayout" | "panelModes">
  > | Record<string, unknown>,
): string {
  return describeLayoutErgonomics(settings)
    .map((badge) => badge.label)
    .join(" · ");
}

export const DEFAULT_VIEW_ORDER: readonly ViewTab[] = [...VIEW_TABS];
