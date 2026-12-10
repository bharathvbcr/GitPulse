import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { featureStore } from "../features/featureStore";
import { slotRegistry, isSlotId, type SlotContribution, type SlotContributionNode } from "../ui/slotRegistry";
import { formatError } from "../ui/formatError";
import type { InstalledModView, ModSlotNodeManifest, ModsDeltaEvent, ModsSnapshot, ModsState } from "./types";
import type { ModPaletteCommandInput } from "../palette/actionRegistry";

const LEGACY_MOD_STYLE_ELEMENT_ID = "waylode-mod-styles";
const FALLBACK_MOD_STYLE_ATTR = "data-waylode-mod-id";
const MOD_STYLE_LAYER = "waylode-mod";

/**
 * Wraps sanitized mod CSS in a dedicated cascade layer so unlayered app styles
 * (such as `[data-waylode-protected="true"]` resets and scoped component rules)
 * always take precedence over mod rules while keeping non-supervision Tailwind
 * utilities themeable.
 */
export function wrapModCssInLayer(css: string): string {
  return `@layer ${MOD_STYLE_LAYER} {\n${css}\n}`;
}

const EMPTY_SNAPSHOT: ModsState = {
  sequence: 0,
  safeMode: false,
  safeModeReason: null,
  modsDir: "",
  mods: [],
  loading: false,
  initialized: false,
};

/**
 * The snapshot to adopt when the mods cannot be read: no mod is active, so no
 * mod CSS, palette command or slot survives, and the reason is kept for the
 * Mods pane. A check that could not run must never look like one that passed.
 */
export function failClosedSnapshot(error: unknown): ModsState {
  const message = formatError(error, "mods");
  return {
    ...EMPTY_SNAPSHOT,
    error: message || "Mods couldn't be read.",
    loading: false,
    initialized: true,
  };
}

/**
 * Remembers the disabled list it last saw and says whether a new one differs.
 * The first list it sees is the baseline, not a change: the boot refresh
 * already read the mods against it.
 */
export function featureChangeDetector(): (disabled: readonly string[]) => boolean {
  let last: string | null = null;
  return (disabled) => {
    const key = [...disabled].sort().join("\n");
    const changed = last !== null && key !== last;
    last = key;
    return changed;
  };
}

/** Runtime type guard for typed `waylode:mods-changed` delta payloads. */
export function isModsDeltaEvent(payload: unknown): payload is ModsDeltaEvent {
  if (!payload || typeof payload !== "object") return false;
  const candidate = payload as Record<string, unknown>;
  return (
    typeof candidate.sequence === "number" &&
    Array.isArray(candidate.added) &&
    Array.isArray(candidate.updated) &&
    Array.isArray(candidate.removed)
  );
}

interface AdoptedModSheetEntry {
  sha256: string;
  sheet: CSSStyleSheet;
}

interface FallbackModStyleEntry {
  sha256: string;
  el: HTMLStyleElement;
}

const adoptedModSheets = new Map<string, AdoptedModSheetEntry>();
const managedAdoptedSheets = new Set<CSSStyleSheet>();
const fallbackModStyles = new Map<string, FallbackModStyleEntry>();

function supportsAdoptedStyleSheets(): boolean {
  if (typeof document === "undefined" || typeof CSSStyleSheet === "undefined") {
    return false;
  }
  if (!Array.isArray(document.adoptedStyleSheets)) {
    return false;
  }
  try {
    const probe = new CSSStyleSheet();
    return typeof probe.replaceSync === "function";
  } catch {
    return false;
  }
}

function clearFallbackStyles() {
  if (typeof document !== "undefined") {
    document.getElementById(LEGACY_MOD_STYLE_ELEMENT_ID)?.remove();
  }
  for (const entry of fallbackModStyles.values()) {
    entry.el.remove();
  }
  fallbackModStyles.clear();
}

function clearAdoptedSheets() {
  if (typeof document !== "undefined" && Array.isArray(document.adoptedStyleSheets)) {
    if (managedAdoptedSheets.size > 0) {
      document.adoptedStyleSheets = document.adoptedStyleSheets.filter(
        (sheet) => !managedAdoptedSheets.has(sheet),
      );
    }
  }
  adoptedModSheets.clear();
  managedAdoptedSheets.clear();
}

function applyInjectedCssAdopted(snapshot: ModsSnapshot) {
  if (fallbackModStyles.size > 0) {
    clearFallbackStyles();
  }
  document.getElementById(LEGACY_MOD_STYLE_ELEMENT_ID)?.remove();

  if (snapshot.safeMode) {
    clearAdoptedSheets();
    return;
  }

  const activeIds = new Set<string>();
  const orderedSheets: CSSStyleSheet[] = [];
  let membershipChanged = false;

  for (const mod of snapshot.mods) {
    if (!mod.active || !mod.sanitizedCss) continue;
    const id = mod.manifest.id;
    activeIds.add(id);

    const existing = adoptedModSheets.get(id);
    if (existing) {
      if (existing.sha256 !== mod.contentSha256) {
        existing.sheet.replaceSync(wrapModCssInLayer(mod.sanitizedCss));
        existing.sha256 = mod.contentSha256;
      }
      orderedSheets.push(existing.sheet);
    } else {
      const sheet = new CSSStyleSheet();
      sheet.replaceSync(wrapModCssInLayer(mod.sanitizedCss));
      adoptedModSheets.set(id, { sha256: mod.contentSha256, sheet });
      orderedSheets.push(sheet);
      membershipChanged = true;
    }
  }

  for (const [id] of adoptedModSheets) {
    if (!activeIds.has(id)) {
      adoptedModSheets.delete(id);
      membershipChanged = true;
    }
  }

  const currentAdopted = document.adoptedStyleSheets;
  const currentManaged = currentAdopted.filter((sheet) => managedAdoptedSheets.has(sheet));
  if (
    !membershipChanged &&
    currentManaged.length === orderedSheets.length &&
    currentManaged.every((sheet, idx) => sheet === orderedSheets[idx])
  ) {
    return;
  }

  const nonModSheets = currentAdopted.filter((sheet) => !managedAdoptedSheets.has(sheet));
  managedAdoptedSheets.clear();
  for (const sheet of orderedSheets) {
    managedAdoptedSheets.add(sheet);
  }
  document.adoptedStyleSheets = [...nonModSheets, ...orderedSheets];
}

function applyInjectedCssFallback(snapshot: ModsSnapshot) {
  if (adoptedModSheets.size > 0 || managedAdoptedSheets.size > 0) {
    clearAdoptedSheets();
  }
  document.getElementById(LEGACY_MOD_STYLE_ELEMENT_ID)?.remove();

  if (snapshot.safeMode) {
    clearFallbackStyles();
    return;
  }

  const activeIds = new Set<string>();
  for (const mod of snapshot.mods) {
    if (!mod.active || !mod.sanitizedCss) continue;
    const id = mod.manifest.id;
    activeIds.add(id);

    const existing = fallbackModStyles.get(id);
    if (existing) {
      if (existing.sha256 !== mod.contentSha256) {
        existing.el.textContent = wrapModCssInLayer(mod.sanitizedCss);
        existing.sha256 = mod.contentSha256;
      }
      if (!existing.el.isConnected && document.head) {
        document.head.appendChild(existing.el);
      }
    } else if (document.head) {
      const el = document.createElement("style");
      el.setAttribute(FALLBACK_MOD_STYLE_ATTR, id);
      el.textContent = wrapModCssInLayer(mod.sanitizedCss);
      document.head.appendChild(el);
      fallbackModStyles.set(id, { sha256: mod.contentSha256, el });
    }
  }

  for (const [id, entry] of fallbackModStyles) {
    if (!activeIds.has(id)) {
      entry.el.remove();
      fallbackModStyles.delete(id);
    }
  }
}

export function applyInjectedCss(snapshot: ModsSnapshot) {
  if (typeof document === "undefined") return;
  if (supportsAdoptedStyleSheets()) {
    applyInjectedCssAdopted(snapshot);
  } else {
    applyInjectedCssFallback(snapshot);
  }
}

/** Clears cached per-mod stylesheets (intended for test isolation). */
export function resetModStyleSheetsForTest() {
  clearAdoptedSheets();
  clearFallbackStyles();
}

function mergeDeltaIntoState(current: ModsState, delta: ModsDeltaEvent): ModsState {
  const byId = new Map<string, InstalledModView>();
  for (const mod of current.mods) {
    byId.set(mod.manifest.id, mod);
  }
  for (const removedId of delta.removed) {
    byId.delete(removedId);
  }
  for (const addedMod of delta.added) {
    byId.set(addedMod.manifest.id, addedMod);
  }
  for (const updatedMod of delta.updated) {
    byId.set(updatedMod.manifest.id, updatedMod);
  }

  const mods = [...byId.values()].sort((a, b) => a.manifest.id.localeCompare(b.manifest.id));
  const safeMode = delta.safeModeChanged ? delta.safeModeChanged.safeMode : current.safeMode;
  const safeModeReason = delta.safeModeChanged
    ? delta.safeModeChanged.safeModeReason
    : current.safeModeReason;

  return {
    ...current,
    sequence: delta.sequence,
    safeMode,
    safeModeReason,
    stateError: delta.stateError ?? null,
    error: null,
    mods,
  };
}

/** Converts a validated Rust manifest slot node into the UI registry shape without unsafe casts. */
function toSlotContributionNode(node: ModSlotNodeManifest | null | undefined): SlotContributionNode | null {
  if (!node || typeof node !== "object") return null;
  switch (node.kind) {
    case "text":
      return {
        kind: "text",
        text: node.text,
        title: node.title ?? undefined,
        tone: node.tone ?? undefined,
      };
    case "badge":
      return {
        kind: "badge",
        text: node.text,
        title: node.title ?? undefined,
        tone: node.tone ?? undefined,
      };
    case "button": {
      const legacyActionId = "actionId" in node && typeof (node as { actionId?: unknown }).actionId === "string"
        ? (node as { actionId: string }).actionId
        : "";
      const actionId =
        typeof node.action_id === "string" && node.action_id.trim() !== ""
          ? node.action_id
          : legacyActionId;
      if (actionId.trim() === "") return null;
      return {
        kind: "button",
        label: node.label,
        title: node.title ?? undefined,
        actionId,
        tone: node.tone ?? undefined,
      };
    }
    case "divider":
      return { kind: "divider" };
    case "progress":
      return {
        kind: "progress",
        label: node.label,
        value: node.value,
        max: node.max ?? undefined,
      };
    case "spacer":
      return { kind: "spacer" };
    default:
      return null;
  }
}

export function projectSlots(snapshot: ModsSnapshot): SlotContribution[] {
  if (snapshot.safeMode) return [];
  const out: SlotContribution[] = [];
  for (const mod of snapshot.mods) {
    if (!mod.active) continue;
    for (const entry of mod.manifest.slots) {
      if (!isSlotId(entry.slot)) continue;
      const node = toSlotContributionNode(entry.node);
      if (!node) continue;
      out.push({
        id: `${mod.manifest.id}:${entry.id}`,
        modId: mod.manifest.id,
        slot: entry.slot,
        priority: entry.priority ?? undefined,
        requiresFeature: entry.requires_feature ?? undefined,
        node,
      });
    }
  }
  return out;
}

/** Which refresh an answer belongs to: only the newest one may be adopted. */
export function createGeneration(): { next(): number; isCurrent(token: number): boolean } {
  let latest = 0;
  return {
    next: () => ++latest,
    isCurrent: (token) => token === latest,
  };
}

function createModStore() {
  const { subscribe, set } = writable<ModsState>(EMPTY_SNAPSHOT);
  // Answers can arrive out of order (a slow refresh started before a quick
  // toggle). Each call takes a token when it starts; an answer whose token is no
  // longer the newest is dropped, so an older read never overwrites a newer one.
  const generation = createGeneration();
  let current: ModsState = EMPTY_SNAPSHOT;
  let lastSequence: number | null = null;

  function adopt(snapshot: ModsState) {
    const next: ModsState = {
      ...snapshot,
      loading: false,
      initialized: true,
    };
    current = next;
    set(next);
    applyInjectedCss(next);
    slotRegistry.replaceAll(projectSlots(next));
    return next;
  }

  function disabled(): string[] {
    return [...get(featureStore).disabled];
  }

  async function refresh(): Promise<ModsState> {
    const token = generation.next();
    current = { ...current, loading: true };
    set(current);
    try {
      const snap = await invoke<ModsSnapshot>("cmd_mods_list", {
        disabledFeatures: disabled(),
      });
      if (!generation.isCurrent(token)) return current;
      lastSequence = typeof snap.sequence === "number" ? snap.sequence : 0;
      return adopt({ ...snap, sequence: lastSequence });
    } catch (error) {
      if (!generation.isCurrent(token)) return current;
      lastSequence = null;
      return adopt(failClosedSnapshot(error));
    }
  }

  async function applyDelta(delta: ModsDeltaEvent): Promise<ModsState> {
    if (lastSequence === null || delta.sequence > lastSequence + 1) {
      // Unhydrated or sequence gap detected: recover via full snapshot.
      return refresh();
    }
    if (delta.sequence <= lastSequence) {
      // Already applied (e.g. duplicate delivery from command return + event emit).
      return current;
    }
    lastSequence = delta.sequence;
    return adopt(mergeDeltaIntoState(current, delta));
  }

  /**
   * Runs a delta-returning command and applies it unless superseded by a newer
   * call. A rejected command still clears `loading` when it is the newest call,
   * so a superseded refresh cannot leave the pane spinning.
   */
  async function mutate(call: () => Promise<ModsDeltaEvent>): Promise<ModsState> {
    const token = generation.next();
    try {
      const delta = await call();
      if (!generation.isCurrent(token)) return current;
      return applyDelta(delta);
    } catch (error) {
      if (generation.isCurrent(token) && current.loading) {
        current = { ...current, loading: false };
        set(current);
      }
      throw error;
    }
  }

  return {
    subscribe,
    refresh,
    applyDelta,
    /**
     * Re-reads the mods whenever Settings → Features changes, because whether a
     * mod is blocked by a feature it requires is decided against that list.
     * Returns the unsubscribe function.
     */
    followFeatures(
      source: { subscribe(run: (value: { disabled: readonly string[] }) => void): () => void } = featureStore,
    ): () => void {
      const changed = featureChangeDetector();
      return source.subscribe(({ disabled: now }) => {
        if (changed(now)) void refresh();
      });
    },
    install: (source: string) =>
      mutate(() =>
        invoke<ModsDeltaEvent>("cmd_mods_install", { source, disabledFeatures: disabled() }),
      ),
    /**
     * Turning a mod on carries the content hash the person was shown; the app
     * refuses it when the files have changed since.
     */
    setEnabled: (modId: string, enabled: boolean, expectedSha256?: string) =>
      mutate(() =>
        invoke<ModsDeltaEvent>("cmd_mods_set_enabled", {
          modId,
          enabled,
          expectedSha256: expectedSha256 ?? null,
          disabledFeatures: disabled(),
        }),
      ),
    uninstall: (modId: string) =>
      mutate(() =>
        invoke<ModsDeltaEvent>("cmd_mods_uninstall", { modId, disabledFeatures: disabled() }),
      ),
    approveConsent: (modId: string, sha256: string) =>
      mutate(() =>
        invoke<ModsDeltaEvent>("cmd_mods_approve_consent", {
          modId,
          sha256,
          disabledFeatures: disabled(),
        }),
      ),
    setSafeMode: (enabled: boolean, reason?: string) =>
      mutate(() =>
        invoke<ModsDeltaEvent>("cmd_mods_safe_mode", {
          enabled,
          reason: reason ?? null,
          disabledFeatures: disabled(),
        }),
      ),
  };
}

export const modStore = createModStore();

export function activeModPaletteCommands(snapshot: ModsSnapshot): ModPaletteCommandInput[] {
  if (snapshot.safeMode) return [];
  const seen = new Set<string>();
  const items: ModPaletteCommandInput[] = [];
  for (const mod of snapshot.mods) {
    if (!mod.active) continue;
    for (const cmd of mod.manifest.palette_commands) {
      const id = `${mod.manifest.id}:${cmd.id}`;
      if (seen.has(id)) continue;
      seen.add(id);
      items.push({
        id,
        label: cmd.label,
        description: cmd.description ?? undefined,
        actionId: cmd.action_id,
        modName: mod.manifest.name,
        shortcut: cmd.shortcut ?? undefined,
      });
    }
  }
  return items;
}

export async function exportToolsConfig(): Promise<Record<string, unknown>> {
  return invoke<Record<string, unknown>>("cmd_config_export");
}

export async function importToolsConfig(payload: Record<string, unknown>): Promise<unknown> {
  return invoke("cmd_config_import", { payload });
}
