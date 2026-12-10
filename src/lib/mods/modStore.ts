import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { featureStore } from "../features/featureStore";
import { slotRegistry, isSlotId, type SlotContribution, type SlotContributionNode } from "../ui/slotRegistry";
import { formatError } from "../ui/formatError";
import type { ModSlotNodeManifest, ModsSnapshot, ModsState } from "./types";
import type { ModPaletteCommandInput } from "../palette/actionRegistry";

const MOD_STYLE_ELEMENT_ID = "waylode-mod-styles";

const EMPTY_SNAPSHOT: ModsState = {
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

function applyInjectedCss(snapshot: ModsSnapshot) {
  if (typeof document === "undefined") return;
  let styleEl = document.getElementById(MOD_STYLE_ELEMENT_ID) as HTMLStyleElement | null;
  if (snapshot.safeMode) {
    styleEl?.remove();
    return;
  }
  const chunks: string[] = [];
  for (const mod of snapshot.mods) {
    if (mod.active && mod.sanitizedCss) {
      chunks.push(`/* mod:${mod.manifest.id} */\n${mod.sanitizedCss}`);
    }
  }
  if (chunks.length === 0) {
    styleEl?.remove();
    return;
  }
  if (!styleEl) {
    styleEl = document.createElement("style");
    styleEl.id = MOD_STYLE_ELEMENT_ID;
    document.head.appendChild(styleEl);
  }
  styleEl.textContent = chunks.join("\n");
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

  /** Runs `call` and adopts its answer unless a newer call has started since. */
  async function latest(call: () => Promise<ModsSnapshot>): Promise<ModsState> {
    const token = generation.next();
    try {
      const snapshot = await call();
      return generation.isCurrent(token) ? adopt(snapshot) : current;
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
    async refresh(): Promise<ModsState> {
      const token = generation.next();
      current = { ...current, loading: true };
      set(current);
      try {
        const snap = await invoke<ModsSnapshot>("cmd_mods_list", {
          disabledFeatures: disabled(),
        });
        return generation.isCurrent(token) ? adopt(snap) : current;
      } catch (error) {
        return generation.isCurrent(token) ? adopt(failClosedSnapshot(error)) : current;
      }
    },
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
        if (changed(now)) void this.refresh();
      });
    },
    install: (source: string) =>
      latest(() =>
        invoke<ModsSnapshot>("cmd_mods_install", { source, disabledFeatures: disabled() }),
      ),
    /**
     * Turning a mod on carries the content hash the person was shown; the app
     * refuses it when the files have changed since.
     */
    setEnabled: (modId: string, enabled: boolean, expectedSha256?: string) =>
      latest(() =>
        invoke<ModsSnapshot>("cmd_mods_set_enabled", {
          modId,
          enabled,
          expectedSha256: expectedSha256 ?? null,
          disabledFeatures: disabled(),
        }),
      ),
    uninstall: (modId: string) =>
      latest(() =>
        invoke<ModsSnapshot>("cmd_mods_uninstall", { modId, disabledFeatures: disabled() }),
      ),
    approveConsent: (modId: string, sha256: string) =>
      latest(() =>
        invoke<ModsSnapshot>("cmd_mods_approve_consent", {
          modId,
          sha256,
          disabledFeatures: disabled(),
        }),
      ),
    setSafeMode: (enabled: boolean, reason?: string) =>
      latest(() =>
        invoke<ModsSnapshot>("cmd_mods_safe_mode", {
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
  const items: ModPaletteCommandInput[] = [];
  for (const mod of snapshot.mods) {
    if (!mod.active) continue;
    for (const cmd of mod.manifest.palette_commands) {
      items.push({
        id: `${mod.manifest.id}:${cmd.id}`,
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
