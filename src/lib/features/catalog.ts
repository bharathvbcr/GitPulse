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
export type HideName = "terminal" | "manvi" | "host-load";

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
    id: "bg:docs-live-refresh",
    label: "Docs live refresh",
    summary:
      "Rebuilds the markdown document vault when tracked docs change. Manual refreshes still run.",
  },
  {
    id: "bg:metrics-refresh",
    label: "Metrics refresh",
    summary:
      "Revalidates repository LOC, coverage, and storage metrics when files change. Manual rescans still run.",
  },
];

export type BackgroundWorkerId =
  | "bg:ci-watch"
  | "bg:devmap-live-refresh"
  | "bg:docs-live-refresh"
  | "bg:metrics-refresh";

export type OptionalModuleId = "code:map" | "insights" | "mavi" | "fleet" | "tasks";

export interface ModuleCapability {
  readonly id: OptionalModuleId;
  readonly label: string;
  readonly summary: string;
  /** UI feature IDs (`view:*`, `section:*`, `surface:*`) that gate this module. */
  readonly featureIds: readonly string[];
  /** Background worker IDs (`bg:*`) bound to this module's lifecycle. */
  readonly workerIds: readonly BackgroundWorkerId[];
}

/**
 * Single declarative capability registry coupling every optional module to its
 * UI doors and background workers. Core Git (`view:work`) and agent safety
 * controls are pinned and never registered here.
 *
 * Mirrored in Rust by `WORKER_MODULE_DEPENDENCIES` in `src-tauri/src/tool_config.rs`
 * and enforced by `src/lib/features/featureParity.test.ts`.
 */
export const MODULE_CAPABILITY_REGISTRY: Readonly<Record<OptionalModuleId, ModuleCapability>> = {
  "code:map": {
    id: "code:map",
    label: "Code Map & Docs",
    summary: "Code → Map, docs search, doc graph",
    featureIds: ["view:code", "section:code:map"],
    workerIds: ["bg:devmap-live-refresh", "bg:docs-live-refresh"],
  },
  insights: {
    id: "insights",
    label: "Insights",
    summary: "Repository health & metrics",
    featureIds: ["view:insights"],
    workerIds: ["bg:metrics-refresh"],
  },
  mavi: {
    id: "mavi",
    label: "Mavi",
    summary: "Agent conversations",
    featureIds: ["view:mavi"],
    workerIds: [],
  },
  fleet: {
    id: "fleet",
    label: "Fleet",
    summary: "Cross-repository overview grid",
    featureIds: ["surface:fleet"],
    workerIds: ["bg:ci-watch"],
  },
  tasks: {
    id: "tasks",
    label: "Tasks",
    summary: "Global and workspace task boards",
    featureIds: ["surface:tasks"],
    workerIds: ["bg:ci-watch"],
  },
};

export const REGISTERED_MODULES: readonly ModuleCapability[] = Object.values(
  MODULE_CAPABILITY_REGISTRY,
);

/**
 * Derived worker-to-module dependency table: every feature ID whose disablement
 * automatically suppresses `workerId`.
 */
export const WORKER_MODULE_DEPENDENCIES: Readonly<Record<BackgroundWorkerId, readonly string[]>> = (
  () => {
    const map: Record<string, string[]> = {};
    for (const mod of REGISTERED_MODULES) {
      for (const workerId of mod.workerIds) {
        const deps = (map[workerId] ??= []);
        for (const featureId of mod.featureIds) {
          if (!deps.includes(featureId)) deps.push(featureId);
        }
      }
    }
    return map as Record<BackgroundWorkerId, readonly string[]>;
  }
)();

/** Feature IDs whose disablement suppresses `workerId`. */
export function workerDependencies(workerId: string): readonly string[] {
  return Object.hasOwn(WORKER_MODULE_DEPENDENCIES, workerId)
    ? WORKER_MODULE_DEPENDENCIES[workerId as BackgroundWorkerId]
    : [];
}

/**
 * True when `workerId` may run in the background: neither the worker itself nor
 * any of its owning module features is disabled.
 */
export function isWorkerActive(workerId: string, disabled: readonly string[]): boolean {
  if (disabled.includes(workerId)) return false;
  for (const dep of workerDependencies(workerId)) {
    if (!isPinned(dep) && disabled.includes(dep)) return false;
  }
  return true;
}

/** True when all UI feature IDs of `moduleId` are enabled. */
export function isModuleEnabled(moduleId: OptionalModuleId, disabled: readonly string[]): boolean {
  return MODULE_CAPABILITY_REGISTRY[moduleId].featureIds.every(
    (id) => isPinned(id) || !disabled.includes(id),
  );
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
