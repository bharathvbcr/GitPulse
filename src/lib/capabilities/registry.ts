import { defaultSectionFor, REGISTERED_VIEWS } from "../views/viewRegistry";
import {
  BACKGROUND_FEATURES,
  HIDE_FEATURES,
  SURFACE_FEATURES,
  hideFeatureId,
  sectionFeatureId,
  surfaceFeatureId,
  viewFeatureId,
} from "../features/catalog";

/**
 * The three lifecycle states a workspace capability can occupy.
 *
 * - `enabled`: active and visible in navigation / chrome / background.
 * - `hidden`: omitted from primary chrome (header tab or status bar), but still
 *   reachable via command palette / shortcuts, and any underlying protections or
 *   background sampling keep running.
 * - `disabled`: completely turned off across UI doors, shortcuts, menus, and
 *   any attached Rust background workers.
 */
export type CapabilityState = "enabled" | "hidden" | "disabled";

export type CapabilityKind = "view" | "section" | "surface" | "widget" | "background";

export interface CapabilityDefinition {
  /** Canonical ID: `view:*`, `section:*:*`, `surface:*`, `widget:*`, `hide:*`, or `bg:*`. */
  readonly id: string;
  readonly kind: CapabilityKind;
  readonly label: string;
  readonly summary: string;
  /** Additional search keywords for auto-generated Settings catalog entries. */
  readonly keywords: string;
  /** Valid states for this capability. Pinned items allow only `["enabled"]`. */
  readonly allowedStates: readonly CapabilityState[];
  /** True when the capability cannot be hidden or disabled. */
  readonly pinned: boolean;
  /** Explanation shown in Settings when `pinned` is true. */
  readonly pinnedReason?: string;
  /** Rust background worker module/hook governed by this capability, if any. */
  readonly rustWorkerHook?: string;
}

export type WidgetCapabilityName = "language" | "cadence" | "palette" | "shortcuts";

export function widgetCapabilityId(name: WidgetCapabilityName): string {
  return `widget:${name}`;
}

export const KNOWN_WIDGET_CAPABILITIES: readonly CapabilityDefinition[] = [
  {
    id: widgetCapabilityId("language"),
    kind: "widget",
    label: "Language mix",
    summary:
      "Dominant language breakdown in the status bar. Hiding removes only the status-bar readout.",
    keywords: "status bar language mix bar breakdown stats code percentage",
    allowedStates: ["enabled", "hidden"],
    pinned: false,
  },
  {
    id: widgetCapabilityId("cadence"),
    kind: "widget",
    label: "Commit cadence",
    summary:
      "30-day commit sparkline in the status bar. Hiding removes only the status-bar readout.",
    keywords: "status bar commit cadence sparkline activity graph",
    allowedStates: ["enabled", "hidden"],
    pinned: false,
  },
  {
    id: widgetCapabilityId("palette"),
    kind: "widget",
    label: "Command palette chip",
    summary:
      "Quick-open chip in the status bar. Hiding removes the chip; the command palette shortcut keeps working.",
    keywords: "status bar command palette chip button shortcut",
    allowedStates: ["enabled", "hidden"],
    pinned: false,
  },
  {
    id: widgetCapabilityId("shortcuts"),
    kind: "widget",
    label: "Shortcuts chip",
    summary:
      "Keyboard shortcuts chip in the status bar. Hiding removes the chip; keyboard shortcuts keep working.",
    keywords: "status bar keyboard shortcuts chip help button",
    allowedStates: ["enabled", "hidden"],
    pinned: false,
  },
];

const RUST_WORKER_HOOKS: Readonly<Record<string, string>> = {
  "bg:ci-watch": "workbench::ci_watch",
  "bg:devmap-live-refresh": "devmap::live",
};

const HIDE_KEYWORDS: Readonly<Record<string, string>> = {
  "hide:terminal": "terminal dock toggle shortcut menu chrome",
  "hide:manvi": "manvi badge status bar title bar harness policy local model",
  "hide:host-load": "host load gauge status bar cpu memory thermal disk",
};

const VIEW_AND_SECTION_CAPABILITIES: readonly CapabilityDefinition[] = REGISTERED_VIEWS.flatMap(
  (view) => {
    const landing = defaultSectionFor(view.id);
    const viewPinned = view.id === "work";
    const entries: CapabilityDefinition[] = [
      {
        id: viewFeatureId(view.id),
        kind: "view",
        label: view.label,
        summary: view.summary,
        keywords: `view tab header navigation ${view.id} ${view.label.toLowerCase()}`,
        allowedStates: viewPinned ? ["enabled"] : ["enabled", "hidden", "disabled"],
        pinned: viewPinned,
        pinnedReason: viewPinned
          ? "The conflict editor lives in Work, and its door must stay open."
          : undefined,
      },
    ];

    for (const section of view.sections ?? []) {
      const sectionPinned = section.id === landing;
      entries.push({
        id: sectionFeatureId(view.id, section.id),
        kind: "section",
        label: `${view.label} → ${section.label}`,
        summary: section.summary,
        keywords: `section tab ${view.id} ${section.id} ${view.label.toLowerCase()} ${section.label.toLowerCase()}`,
        allowedStates: sectionPinned ? ["enabled"] : ["enabled", "hidden", "disabled"],
        pinned: sectionPinned,
        pinnedReason: sectionPinned
          ? `${view.label}'s landing section, so an enabled view always has a pane.`
          : undefined,
      });
    }
    return entries;
  },
);

const SURFACE_CAPABILITIES: readonly CapabilityDefinition[] = SURFACE_FEATURES.map((surface) => ({
  id: surface.id,
  kind: "surface",
  label: surface.label,
  summary: surface.summary,
  keywords: `surface global workspace tab ${surface.id} ${surface.label.toLowerCase()}`,
  allowedStates: ["enabled", "hidden", "disabled"],
  pinned: false,
}));

const HIDE_WIDGET_CAPABILITIES: readonly CapabilityDefinition[] = HIDE_FEATURES.map((hide) => ({
  id: hide.id,
  kind: "widget",
  label: hide.label.replace(/^Hide (?:the )?/i, (m) => (m ? "" : "")).replace(/^./, (c) => c.toUpperCase()),
  summary: hide.summary,
  keywords: `${HIDE_KEYWORDS[hide.id] ?? ""} ${hide.id} ${hide.label.toLowerCase()}`,
  allowedStates: ["enabled", "hidden"],
  pinned: false,
}));

const BACKGROUND_CAPABILITIES: readonly CapabilityDefinition[] = BACKGROUND_FEATURES.map((bg) => ({
  id: bg.id,
  kind: "background",
  label: bg.label,
  summary: bg.summary,
  keywords: `background worker rust daemon ${bg.id} ${bg.label.toLowerCase()}`,
  allowedStates: ["enabled", "disabled"],
  pinned: false,
  rustWorkerHook: RUST_WORKER_HOOKS[bg.id],
}));

/**
 * Single declarative registry of every workspace capability across views,
 * sections, global surfaces, UI-only widgets/chrome, and Rust background workers.
 */
export const CAPABILITY_REGISTRY: readonly CapabilityDefinition[] = [
  ...VIEW_AND_SECTION_CAPABILITIES,
  ...SURFACE_CAPABILITIES,
  ...KNOWN_WIDGET_CAPABILITIES,
  ...HIDE_WIDGET_CAPABILITIES,
  ...BACKGROUND_CAPABILITIES,
];

export const CAPABILITY_BY_ID: ReadonlyMap<string, CapabilityDefinition> = new Map(
  CAPABILITY_REGISTRY.map((entry) => [entry.id, entry]),
);

export const PINNED_CAPABILITY_IDS: ReadonlySet<string> = new Set(
  CAPABILITY_REGISTRY.filter((entry) => entry.pinned).map((entry) => entry.id),
);

/** Settings catalog `data-setting` id derived from a capability id. */
export function capabilitySettingId(capabilityId: string): string {
  return `cap:${capabilityId}`;
}

export function isKnownCapability(id: string): boolean {
  return CAPABILITY_BY_ID.has(id);
}

export function isCapabilityPinned(id: string): boolean {
  return PINNED_CAPABILITY_IDS.has(id);
}

export function isCapabilityState(value: unknown): value is CapabilityState {
  return value === "enabled" || value === "hidden" || value === "disabled";
}

/**
 * Clamps a requested state to the capability's `allowedStates` and pinning rules.
 *
 * - Pinned capabilities always resolve to `"enabled"`.
 * - UI-only capabilities (`allowedStates: ["enabled", "hidden"]`) clamp
 *   `"disabled"` to `"hidden"` so safety protections and sampling never stop.
 * - Background workers (`allowedStates: ["enabled", "disabled"]`) clamp
 *   `"hidden"` to `"enabled"`.
 * - Unknown capabilities keep their requested state so forward-compatible IDs
 *   round-trip without loss.
 */
export function clampCapabilityState(id: string, requested: CapabilityState): CapabilityState {
  const def = CAPABILITY_BY_ID.get(id);
  if (!def) return requested;
  if (def.pinned) return "enabled";
  if (def.allowedStates.includes(requested)) return requested;
  if (requested === "disabled" && def.allowedStates.includes("hidden")) {
    return "hidden";
  }
  return "enabled";
}

export function capabilityAllowedStates(id: string): readonly CapabilityState[] {
  return CAPABILITY_BY_ID.get(id)?.allowedStates ?? ["enabled", "hidden", "disabled"];
}

export function isWidgetOrHideId(id: string): boolean {
  return id.startsWith("widget:") || id.startsWith("hide:");
}

export const CAPABILITY_ID_HELPERS = {
  view: viewFeatureId,
  section: sectionFeatureId,
  surface: surfaceFeatureId,
  hide: hideFeatureId,
  widget: widgetCapabilityId,
} as const;
