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

export interface BackgroundFeature extends NamedFeature {
  /** True when the job is off by default and must be explicitly opted into. */
  readonly defaultOff?: boolean;
}

export type GlobalSurfaceName = "fleet" | "tasks" | "agents";
export type HideName = "terminal" | "manvi" | "host-load";

/**
 * Default-on background work. Mirrored by `KNOWN_BACKGROUND_FEATURES` in
 * `src-tauri/src/tool_config.rs` (held equal by `featureParity.test.ts`).
 */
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
  {
    id: "bg:github-alerts",
    label: "Check GitHub alerts on launch",
    summary:
      "On by default. Fetches Dependabot and code scanning alerts via the GitHub CLI when a repository opens. Critical and high findings raise a warning. Requires Insights → Health.",
  },
];

/**
 * Opt-in (default-off) background work. Fails closed when absent or unreadable.
 * Mirrored by `KNOWN_OPT_IN_BACKGROUND_FEATURES` in `src-tauri/src/tool_config.rs`
 * (held equal by `featureParity.test.ts`).
 */
export const OPT_IN_BACKGROUND_FEATURES: readonly BackgroundFeature[] = [
  {
    id: "bg:auto-coverage",
    label: "Generate coverage automatically",
    summary:
      "Off by default. Runs repository test suites once per session when coverage is missing and writes coverage artifacts into the working tree.",
    defaultOff: true,
  },
  {
    id: "bg:update-check",
    label: "Check for new releases",
    summary:
      "Off by default. Contacts the public repository at most once a day for release tags. Beta channel stays in Updates.",
    defaultOff: true,
  },
];

const OPT_IN_IDS: ReadonlySet<string> = new Set(
  OPT_IN_BACKGROUND_FEATURES.map((entry) => entry.id),
);

/** True when `id` is an opt-in (default-off) feature tracked in `features.enabled`. */
export function isOptInFeature(id: string): boolean {
  return OPT_IN_IDS.has(id);
}

/**
 * Whole surfaces beside the repository views. Off closes every door to the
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
  {
    id: "surface:agents",
    label: "Agents",
    summary: "The plane of live agent sessions, their worktrees and what needs you.",
  },
];

/**
 * Interface elements a person can hide. These change what is drawn and
 * nothing else: no protection, policy or background work is switched off, so
 * each label starts with "Hide" and each summary says what keeps running.
 */
export const HIDE_FEATURES: readonly NamedFeature[] = [
  {
    id: "hide:terminal",
    label: "Hide the terminal dock toggle",
    summary:
      "Removes the dock toggle's palette command, menu item and shortcut. A dock that is already open stays, and terminal sessions and agent hooks keep running.",
  },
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

/** Every id a user can toggle: registry order, surfaces, hides, then the background workers. */
export const FEATURE_CATALOG: readonly FeatureEntry[] = [
  ...VIEW_AND_SECTION_ENTRIES,
  ...SURFACE_FEATURES.map((feature) => ({ ...feature, kind: "surface" as const })),
  ...HIDE_FEATURES.map((feature) => ({ ...feature, kind: "hide" as const })),
  ...BACKGROUND_FEATURES.map((feature) => ({ ...feature, kind: "background" as const })),
  ...OPT_IN_BACKGROUND_FEATURES.map((feature) => ({ ...feature, kind: "background" as const })),
];

const KNOWN_IDS: ReadonlySet<string> = new Set(FEATURE_CATALOG.map((entry) => entry.id));

export function isKnownFeature(id: string): boolean {
  return KNOWN_IDS.has(id);
}
