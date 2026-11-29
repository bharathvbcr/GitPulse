import { defaultSectionFor, REGISTERED_VIEWS } from "../views/viewRegistry";

/**
 * What can be turned off (spec 005).
 *
 * Derived from VIEW_REGISTRY so a new view or section is disableable the day
 * it is registered; only the background workers are listed by hand, because
 * Rust owns them (`KNOWN_BACKGROUND_FEATURES` in src-tauri/src/tool_config.rs,
 * held equal to BACKGROUND_FEATURES by featureParity.test.ts).
 */
export type FeatureKind = "view" | "section" | "background";

export interface FeatureEntry {
  /** `view:<id>`, `section:<view>:<section>` or `bg:<name>`. */
  readonly id: string;
  readonly kind: FeatureKind;
  readonly label: string;
  readonly summary: string;
}

export interface BackgroundFeature {
  readonly id: string;
  readonly label: string;
  readonly summary: string;
}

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

/** Never disableable: a user must not be able to disable their way out. */
export const PINNED_FEATURES: readonly PinnedFeature[] = [
  {
    id: viewFeatureId("work"),
    reason: "The conflict editor lives in Work, and its door must stay open.",
  },
  ...PINNED_SECTIONS,
];

/** Surfaces that have no id because nothing can switch them off. */
export const PINNED_SURFACES: readonly string[] = [
  "Settings",
  "The command palette",
  "The status-bar alert strip",
];

const PINNED_IDS: ReadonlySet<string> = new Set(PINNED_FEATURES.map((entry) => entry.id));

export function isPinned(id: string): boolean {
  return PINNED_IDS.has(id);
}

export function pinnedReason(id: string): string | null {
  return PINNED_FEATURES.find((entry) => entry.id === id)?.reason ?? null;
}

const VIEW_AND_SECTION_ENTRIES: readonly FeatureEntry[] = REGISTERED_VIEWS.flatMap((view) => {
  const landing = defaultSectionFor(view.id);
  const entries: FeatureEntry[] = [];
  if (view.id !== "work") {
    entries.push({
      id: viewFeatureId(view.id),
      kind: "view",
      label: view.label,
      summary: view.summary,
    });
  }
  for (const section of view.sections ?? []) {
    if (section.id === landing) continue;
    entries.push({
      id: sectionFeatureId(view.id, section.id),
      kind: "section",
      label: `${view.label} → ${section.label}`,
      summary: section.summary,
    });
  }
  return entries;
});

/** Every id a user can turn off, in registry order, then the background workers. */
export const FEATURE_CATALOG: readonly FeatureEntry[] = [
  ...VIEW_AND_SECTION_ENTRIES,
  ...BACKGROUND_FEATURES.map((feature) => ({ ...feature, kind: "background" as const })),
];

const KNOWN_IDS: ReadonlySet<string> = new Set(FEATURE_CATALOG.map((entry) => entry.id));

export function isKnownFeature(id: string): boolean {
  return KNOWN_IDS.has(id);
}
