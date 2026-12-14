import { defaultSectionFor, REGISTERED_VIEWS } from "../views/viewRegistry";

/**
 * What can be turned off (spec 005).
 *
 * Derived from VIEW_REGISTRY so a new view or section is disableable the day
 * it is registered; only the background workers are listed by hand, because
 * Rust owns them (`KNOWN_BACKGROUND_FEATURES` in src-tauri/src/tool_config.rs,
 * held equal to BACKGROUND_FEATURES by featureParity.test.ts).
 */
export type FeatureKind = "view" | "section" | "background" | "surface" | "hide";

export interface FeatureEntry {
  /** `view:<id>`, `section:<view>:<section>`, `bg:<name>`, `surface:<name>` or `hide:<name>`. */
  readonly id: string;
  readonly kind: FeatureKind;
  readonly label: string;
  readonly summary: string;
}

/** A feature whose id is listed by hand rather than derived from the view registry. */
export interface NamedFeature {
  readonly id: string;
  readonly label: string;
  readonly summary: string;
}

export type BackgroundFeature = NamedFeature;

export type GlobalSurfaceName = "fleet" | "tasks" | "agents";
export type HideName = "manvi" | "host-load";

export const BACKGROUND_FEATURES: readonly BackgroundFeature[] = [
  {
    id: "bg:ci-watch",
    label: "CI watch",
    summary: "Polls GitHub Actions for the runs you follow. Off means no gh call is made.",
  },
  {
    id: "bg:devmap-live-refresh",
    label: "Code map live refresh",
    summary:
      "Rebuilds the code map when files change. Manual builds and worktree seeding still run.",
  },
];

/**
 * Optional surfaces beside the repository views. Off closes every door to the
 * plane (header tab, palette, menu, shortcut), like a view.
 */
export const SURFACE_FEATURES: readonly NamedFeature[] = [
  {
    id: "surface:fleet",
    label: "Fleet",
    summary: "The cross-repository overview grid.",
  },
  {
    id: "surface:tasks",
    label: "Tasks",
    summary: "The global and workspace task boards.",
  },
];

/**
 * Interface elements a person can hide. These change what is drawn and
 * nothing else: no protection, policy or background work is switched off, so
 * each label starts with "Hide" and each summary says what keeps running.
 */
export const HIDE_FEATURES: readonly NamedFeature[] = [
  {
    id: "hide:manvi",
    label: "Hide the Manvi badge",
    summary:
      "Removes the Manvi status badge. The policy gate is not turned off: it keeps judging every agent command.",
  },
  {
    id: "hide:host-load",
    label: "Hide the host-load gauge",
    summary:
      "Removes the status-bar gauge. Host-load sampling and the protections built on it keep running.",
  },
];

export function surfaceFeatureId(name: GlobalSurfaceName): string {
  return `surface:${name}`;
}

export function hideFeatureId(name: HideName): string {
  return `hide:${name}`;
}

export function viewFeatureId(view: string): string {
  return `view:${view}`;
}

/** Identical to the native menu's section ids. */
export function sectionFeatureId(view: string, section: string): string {
  return `section:${view}:${section}`;
}

export interface PinnedFeature {
  readonly id: string;
  readonly reason: string;
}

const PINNED_SECTIONS: readonly PinnedFeature[] = REGISTERED_VIEWS.flatMap((view) => {
  const landing = defaultSectionFor(view.id);
  return landing === null
    ? []
    : [
        {
          id: sectionFeatureId(view.id, landing),
          reason: `${view.label}'s landing section, so an enabled view always has a pane.`,
        },
      ];
});

/**
 * Tier 1 Core Capabilities — never disableable. Users can hide their header
 * tabs cosmetically, while command palette, native menu, keyboard shortcuts,
 * and terminal dock doors always stay open.
 */
export const PINNED_FEATURES: readonly PinnedFeature[] = [
  {
    id: viewFeatureId("work"),
    reason: "The conflict editor lives in Work, and its door must stay open.",
  },
  {
    id: viewFeatureId("history"),
    reason: "Core Git commit history and diff inspection always stay reachable.",
  },
  {
    id: sectionFeatureId("history", "diff"),
    reason: "Core Git diff inspection always stays reachable.",
  },
  {
    id: viewFeatureId("mavi"),
    reason: "Core agent conversation controls always stay reachable.",
  },
  {
    id: surfaceFeatureId("agents"),
    reason: "The live Agents surface always stays reachable.",
  },
  {
    id: "hide:terminal",
    reason: "Terminal dock doors always stay open.",
  },
  ...PINNED_SECTIONS,
];

/** Surfaces that have no id because nothing can switch them off. */
export const PINNED_SURFACES: readonly string[] = [
  "Settings",
  "The command palette",
  "The status-bar alert strip",
  "The terminal dock",
];

const PINNED_IDS: ReadonlySet<string> = new Set(PINNED_FEATURES.map((entry) => entry.id));

export function isPinned(id: string): boolean {
  return PINNED_IDS.has(id);
}

export function pinnedReason(id: string): string | null {
  return PINNED_FEATURES.find((entry) => entry.id === id)?.reason ?? null;
}

const VIEW_AND_SECTION_ENTRIES: readonly FeatureEntry[] = REGISTERED_VIEWS.flatMap((view) => {
  const entries: FeatureEntry[] = [];
  const viewId = viewFeatureId(view.id);
  if (!isPinned(viewId)) {
    entries.push({
      id: viewId,
      kind: "view",
      label: view.label,
      summary: view.summary,
    });
  }
  for (const section of view.sections ?? []) {
    const sectionId = sectionFeatureId(view.id, section.id);
    if (isPinned(sectionId)) continue;
    entries.push({
      id: sectionId,
      kind: "section",
      label: `${view.label} → ${section.label}`,
      summary: section.summary,
    });
  }
  return entries;
});

/** Every id a user can turn off: registry order, surfaces, hides, then the background workers. */
export const FEATURE_CATALOG: readonly FeatureEntry[] = [
  ...VIEW_AND_SECTION_ENTRIES,
  ...SURFACE_FEATURES.map((feature) => ({ ...feature, kind: "surface" as const })),
  ...HIDE_FEATURES.map((feature) => ({ ...feature, kind: "hide" as const })),
  ...BACKGROUND_FEATURES.map((feature) => ({ ...feature, kind: "background" as const })),
];

const KNOWN_IDS: ReadonlySet<string> = new Set(FEATURE_CATALOG.map((entry) => entry.id));

export function isKnownFeature(id: string): boolean {
  return KNOWN_IDS.has(id);
}
