import { get, writable, type Readable } from "svelte/store";
import {
  interfaceStore,
  type InterfacePrefs,
  type SavedInterfaceProfile,
  type SidebarSide,
  type TerminalDockPosition,
} from "../stores/interfaceStore";
import { repoStore, type RepoState } from "../stores/repoStore";
import { featureStore, type FeatureState } from "../features/featureStore";
import { browserStorage, type StorageLike } from "../repos/persist";
import { DEFAULT_PANEL_MODES, isPanelMode, type PanelModes } from "../ui/panelMode";
import { isStatusBarMode, type StatusBarMode } from "../ui/statusBarMode";
import type { Density } from "../ui/appearance/density";
import {
  PROFILE_SCHEMA_ID,
  presetByProfileId,
  validateProfileImport,
} from "./profiles";

export const GLOBAL_LAYOUT_DEFAULT_KEY = "waylode_global_layout_default_v1";

export const LAYOUT_GEOMETRY_KEYS = [
  "sidebarSide",
  "terminalDockPosition",
  "density",
  "diffLayout",
  "panelModes",
  "statusBarMode",
] as const;

export interface LayoutGeometry {
  sidebarSide: SidebarSide;
  terminalDockPosition: TerminalDockPosition;
  density: Density;
  diffLayout: InterfacePrefs["diffLayout"];
  panelModes: PanelModes;
  statusBarMode: StatusBarMode;
}

export interface ResolvedProfileLayout {
  readonly id: string;
  readonly name: string;
  readonly kind: "preset" | "saved";
  readonly geometry: Partial<LayoutGeometry>;
  readonly fullPatch: Partial<InterfacePrefs>;
  readonly disabledFeatures: readonly string[] | null;
}

export interface FeatureMismatchNotice {
  readonly profileId: string;
  readonly profileName: string;
  readonly expectedDisabled: readonly string[];
  readonly currentDisabled: readonly string[];
  readonly extraEnabled: readonly string[];
  readonly extraDisabled: readonly string[];
}

export interface LayoutCoordinatorState {
  readonly activeTabId: string | null;
  readonly pinnedProfileId: string | null;
  readonly pinnedProfileName: string | null;
  readonly featureMismatch: FeatureMismatchNotice | null;
}

export interface ProfileApplyResult {
  readonly ok: boolean;
  readonly error?: string;
}

export interface LayoutCoordinatorDeps {
  interfaceStore?: typeof interfaceStore;
  repoStore?: Pick<
    typeof repoStore,
    "subscribe" | "setTabProfile" | "clearProfileFromTabs"
  >;
  featureStore?: Pick<typeof featureStore, "subscribe" | "save">;
  storage?: StorageLike | null;
}

export function extractLayoutGeometry(
  prefs: Pick<
    InterfacePrefs,
    | "sidebarSide"
    | "terminalDockPosition"
    | "density"
    | "diffLayout"
    | "panelModes"
    | "statusBarMode"
  >,
): LayoutGeometry {
  return {
    sidebarSide: prefs.sidebarSide,
    terminalDockPosition: prefs.terminalDockPosition,
    density: prefs.density,
    diffLayout: prefs.diffLayout,
    panelModes: {
      sidebar: prefs.panelModes.sidebar,
      dock: prefs.panelModes.dock,
    },
    statusBarMode: prefs.statusBarMode,
  };
}

export function extractPartialGeometry(
  patch: Partial<InterfacePrefs>,
): Partial<LayoutGeometry> {
  const out: Partial<LayoutGeometry> = {};
  if (patch.sidebarSide !== undefined) out.sidebarSide = patch.sidebarSide;
  if (patch.terminalDockPosition !== undefined) {
    out.terminalDockPosition = patch.terminalDockPosition;
  }
  if (patch.density !== undefined) out.density = patch.density;
  if (patch.diffLayout !== undefined) out.diffLayout = patch.diffLayout;
  if (patch.panelModes !== undefined) {
    out.panelModes = {
      sidebar: patch.panelModes.sidebar,
      dock: patch.panelModes.dock,
    };
  }
  if (patch.statusBarMode !== undefined) out.statusBarMode = patch.statusBarMode;
  return out;
}

function isDensity(value: unknown): value is Density {
  return value === "compact" || value === "comfortable" || value === "spacious";
}

function parseStoredGeometry(raw: string | null): LayoutGeometry | null {
  if (!raw) return null;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const rec = parsed as Record<string, unknown>;
    const rawModes =
      rec.panelModes && typeof rec.panelModes === "object" && !Array.isArray(rec.panelModes)
        ? (rec.panelModes as Record<string, unknown>)
        : null;
    return {
      sidebarSide: rec.sidebarSide === "right" ? "right" : "left",
      terminalDockPosition: rec.terminalDockPosition === "right" ? "right" : "bottom",
      density: isDensity(rec.density) ? rec.density : "comfortable",
      diffLayout: rec.diffLayout === "split" ? "split" : "unified",
      panelModes: {
        sidebar: isPanelMode(rawModes?.sidebar) ? rawModes.sidebar : DEFAULT_PANEL_MODES.sidebar,
        dock: isPanelMode(rawModes?.dock) ? rawModes.dock : DEFAULT_PANEL_MODES.dock,
      },
      statusBarMode: isStatusBarMode(rec.statusBarMode) ? rec.statusBarMode : "full",
    };
  } catch {
    return null;
  }
}

export function resolveProfileLayout(
  profileId: string | null | undefined,
  savedProfiles: readonly SavedInterfaceProfile[],
): ResolvedProfileLayout | null {
  if (!profileId) return null;
  const preset = presetByProfileId(profileId);
  if (preset) {
    return {
      id: preset.id,
      name: preset.name,
      kind: "preset",
      geometry: extractPartialGeometry(preset.prefsPatch),
      fullPatch: { ...preset.prefsPatch, activeProfileId: preset.id },
      disabledFeatures: [...preset.disabledFeatures],
    };
  }
  const saved = savedProfiles.find((entry) => entry.id === profileId);
  if (!saved) return null;
  const validated = validateProfileImport({
    schema: PROFILE_SCHEMA_ID,
    name: saved.name,
    settings: saved.payload,
  });
  if (!validated.ok) return null;
  return {
    id: saved.id,
    name: saved.name,
    kind: "saved",
    geometry: extractPartialGeometry(validated.patch),
    fullPatch: { ...validated.patch, activeProfileId: saved.id },
    disabledFeatures: validated.disabledFeatures,
  };
}

export function computeFeatureMismatch(
  resolved: ResolvedProfileLayout | null,
  currentDisabled: readonly string[],
): FeatureMismatchNotice | null {
  if (!resolved || resolved.disabledFeatures === null) return null;
  const expectedSet = new Set(resolved.disabledFeatures);
  const currentSet = new Set(currentDisabled);
  const extraEnabled = resolved.disabledFeatures.filter((id) => !currentSet.has(id));
  const extraDisabled = currentDisabled.filter((id) => !expectedSet.has(id));
  if (extraEnabled.length === 0 && extraDisabled.length === 0) return null;
  return {
    profileId: resolved.id,
    profileName: resolved.name,
    expectedDisabled: [...resolved.disabledFeatures],
    currentDisabled: [...currentDisabled],
    extraEnabled,
    extraDisabled,
  };
}

function geometryDiffPatch(
  current: InterfacePrefs,
  target: LayoutGeometry,
): Partial<InterfacePrefs> | null {
  const patch: { -readonly [K in keyof InterfacePrefs]?: InterfacePrefs[K] } = {};
  let changed = false;
  if (current.sidebarSide !== target.sidebarSide) {
    patch.sidebarSide = target.sidebarSide;
    changed = true;
  }
  if (current.terminalDockPosition !== target.terminalDockPosition) {
    patch.terminalDockPosition = target.terminalDockPosition;
    changed = true;
  }
  if (current.density !== target.density) {
    patch.density = target.density;
    changed = true;
  }
  if (current.diffLayout !== target.diffLayout) {
    patch.diffLayout = target.diffLayout;
    changed = true;
  }
  if (
    current.panelModes.sidebar !== target.panelModes.sidebar ||
    current.panelModes.dock !== target.panelModes.dock
  ) {
    patch.panelModes = {
      sidebar: target.panelModes.sidebar,
      dock: target.panelModes.dock,
    };
    changed = true;
  }
  if (current.statusBarMode !== target.statusBarMode) {
    patch.statusBarMode = target.statusBarMode;
    changed = true;
  }
  return changed ? patch : null;
}

export interface LayoutCoordinator extends Readable<LayoutCoordinatorState> {
  start(): () => void;
  reconcile(): void;
  getState(): LayoutCoordinatorState;
  applyProfileGlobally(profileId: string): Promise<ProfileApplyResult>;
  applyPinnedFeaturesGlobally(): Promise<ProfileApplyResult>;
  pinProfileToActiveRepo(profileId: string | null): boolean;
  deleteSavedProfile(profileId: string): void;
}

export function createLayoutCoordinator(deps: LayoutCoordinatorDeps = {}): LayoutCoordinator {
  const iface = deps.interfaceStore ?? interfaceStore;
  const repo = deps.repoStore ?? repoStore;
  const features = deps.featureStore ?? featureStore;
  const storage = deps.storage === undefined ? browserStorage() : deps.storage;

  let globalDefault: LayoutGeometry =
    parseStoredGeometry(storage?.getItem(GLOBAL_LAYOUT_DEFAULT_KEY) ?? null) ??
    extractLayoutGeometry(get(iface));
  let applyingOverride = false;
  let internalPatch = false;
  let started = false;
  let unsubs: Array<() => void> = [];

  const state = writable<LayoutCoordinatorState>({
    activeTabId: null,
    pinnedProfileId: null,
    pinnedProfileName: null,
    featureMismatch: null,
  });

  function persistGlobalDefault(next: LayoutGeometry) {
    globalDefault = {
      ...next,
      panelModes: { ...next.panelModes },
    };
    try {
      storage?.setItem(GLOBAL_LAYOUT_DEFAULT_KEY, JSON.stringify(globalDefault));
    } catch {
      /* ignore quota / private mode failures */
    }
  }

  function applyGeometryAtomically(target: LayoutGeometry) {
    const patch = geometryDiffPatch(get(iface), target);
    if (!patch) return;
    internalPatch = true;
    try {
      iface.applySettingsPatch(patch);
    } finally {
      internalPatch = false;
    }
  }

  function reconcile(
    repoState: RepoState = get(repo),
    ifaceState: InterfacePrefs = get(iface),
    featureState: FeatureState = get(features),
  ) {
    const activeTab = repoState.activeTabId
      ? repoState.openTabs.find((tab) => tab.id === repoState.activeTabId)
      : undefined;
    const pinnedId = activeTab?.profileId ?? null;
    const resolved = resolveProfileLayout(pinnedId, ifaceState.savedProfiles);

    if (resolved) {
      if (!applyingOverride) {
        persistGlobalDefault(extractLayoutGeometry(ifaceState));
      }
      applyingOverride = true;
      const target: LayoutGeometry = {
        ...globalDefault,
        ...resolved.geometry,
        panelModes: resolved.geometry.panelModes
          ? { ...resolved.geometry.panelModes }
          : { ...globalDefault.panelModes },
      };
      applyGeometryAtomically(target);
      state.set({
        activeTabId: activeTab?.id ?? null,
        pinnedProfileId: resolved.id,
        pinnedProfileName: resolved.name,
        featureMismatch: computeFeatureMismatch(resolved, featureState.disabled),
      });
    } else {
      if (applyingOverride) {
        applyingOverride = false;
        applyGeometryAtomically(globalDefault);
      }
      state.set({
        activeTabId: activeTab?.id ?? null,
        pinnedProfileId: null,
        pinnedProfileName: null,
        featureMismatch: null,
      });
    }
  }

  function start(): () => void {
    if (started) {
      return () => stop();
    }
    started = true;
    reconcile();
    unsubs = [
      repo.subscribe((repoState) => {
        reconcile(repoState, get(iface), get(features));
      }),
      iface.subscribe((ifaceState) => {
        if (internalPatch) return;
        if (!applyingOverride) {
          persistGlobalDefault(extractLayoutGeometry(ifaceState));
        }
        const current = get(state);
        if (current.pinnedProfileId) {
          const resolved = resolveProfileLayout(
            current.pinnedProfileId,
            ifaceState.savedProfiles,
          );
          if (!resolved) {
            reconcile(get(repo), ifaceState, get(features));
          }
        }
      }),
      features.subscribe((featureState) => {
        const current = get(state);
        if (!current.pinnedProfileId) return;
        const resolved = resolveProfileLayout(
          current.pinnedProfileId,
          get(iface).savedProfiles,
        );
        state.set({
          ...current,
          featureMismatch: computeFeatureMismatch(resolved, featureState.disabled),
        });
      }),
    ];
    return () => stop();
  }

  function stop() {
    for (const unsub of unsubs) unsub();
    unsubs = [];
    started = false;
  }

  async function applyProfileGlobally(profileId: string): Promise<ProfileApplyResult> {
    const resolved = resolveProfileLayout(profileId, get(iface).savedProfiles);
    if (!resolved) {
      return { ok: false, error: "Profile not found." };
    }
    if (resolved.disabledFeatures !== null) {
      const saved = await features.save(resolved.disabledFeatures);
      if (!saved) {
        return {
          ok: false,
          error: get(features).error ?? "Couldn't save feature settings.",
        };
      }
    }
    internalPatch = true;
    try {
      iface.applySettingsPatch(resolved.fullPatch);
    } finally {
      internalPatch = false;
    }
    persistGlobalDefault(extractLayoutGeometry(get(iface)));
    reconcile();
    return { ok: true };
  }

  async function applyPinnedFeaturesGlobally(): Promise<ProfileApplyResult> {
    const mismatch = get(state).featureMismatch;
    if (!mismatch) return { ok: true };
    const saved = await features.save(mismatch.expectedDisabled);
    if (!saved) {
      return {
        ok: false,
        error: get(features).error ?? "Couldn't save feature settings.",
      };
    }
    reconcile();
    return { ok: true };
  }

  function pinProfileToActiveRepo(profileId: string | null): boolean {
    const activeTabId = get(repo).activeTabId;
    if (!activeTabId) return false;
    repo.setTabProfile(activeTabId, profileId);
    reconcile();
    return true;
  }

  function deleteSavedProfile(profileId: string): void {
    iface.deleteProfile(profileId);
    repo.clearProfileFromTabs(profileId);
    reconcile();
  }

  return {
    subscribe: state.subscribe,
    start,
    reconcile: () => reconcile(),
    getState: () => get(state),
    applyProfileGlobally,
    applyPinnedFeaturesGlobally,
    pinProfileToActiveRepo,
    deleteSavedProfile,
  };
}

export const layoutCoordinator: LayoutCoordinator = createLayoutCoordinator();
