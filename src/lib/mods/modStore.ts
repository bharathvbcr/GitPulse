import { get, writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { featureStore } from "../features/featureStore";
import { slotRegistry, isSlotId, type SlotContribution, type SlotContributionNode } from "../ui/slotRegistry";
import type { ModsSnapshot, ModsState } from "./types";
import type { ModPaletteCommandInput } from "../palette/actionRegistry";

const MOD_STYLE_ELEMENT_ID = "waylode-mod-styles";

/** Combined sanitized CSS byte cap across all active mods (matches Rust `MAX_COMBINED_MOD_CSS_BYTES`). */
export const MAX_COMBINED_MOD_CSS_BYTES = 128 * 1024;

const EMPTY_SNAPSHOT: ModsState = {
  safeMode: false,
  safeModeReason: null,
  modsDir: "",
  mods: [],
};

/**
 * The snapshot to adopt when the mods cannot be read: no mod is active, so no
 * mod CSS, palette command or slot survives, and the reason is kept for the
 * Mods pane. A check that could not run must never look like one that passed.
 */
export function failClosedSnapshot(error: unknown): ModsState {
  const message = error instanceof Error ? error.message : String(error);
  return { ...EMPTY_SNAPSHOT, error: message || "Mods couldn't be read." };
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

export interface InjectedCssResult {
  readonly css: string;
  readonly totalBytes: number;
  readonly skippedModIds: readonly string[];
}

function utf8ByteLength(text: string): number {
  return new TextEncoder().encode(text).byteLength;
}

/**
 * Joins active mod stylesheets up to `MAX_COMBINED_MOD_CSS_BYTES` without ever
 * truncating an individual mod's CSS, keeping injected CSS byte-for-byte
 * identical to each mod's consent preview.
 */
export function buildInjectedCss(
  snapshot: ModsSnapshot,
  maxBytes: number = MAX_COMBINED_MOD_CSS_BYTES,
): InjectedCssResult {
  if (snapshot.safeMode) {
    return { css: "", totalBytes: 0, skippedModIds: [] };
  }
  const chunks: string[] = [];
  const skippedModIds: string[] = [];
  let totalBytes = 0;
  let budgetReached = false;

  for (const mod of snapshot.mods) {
    if (!mod.active || !mod.sanitizedCss) continue;
    const modBytes = utf8ByteLength(mod.sanitizedCss);
    if (budgetReached || totalBytes + modBytes > maxBytes) {
      budgetReached = true;
      skippedModIds.push(mod.manifest.id);
      continue;
    }
    totalBytes += modBytes;
    chunks.push(`/* mod:${mod.manifest.id} */\n${mod.sanitizedCss}`);
  }
  return {
    css: chunks.join("\n"),
    totalBytes,
    skippedModIds,
  };
}

function applyInjectedCss(snapshot: ModsSnapshot) {
  if (typeof document === "undefined") return;
  let styleEl = document.getElementById(MOD_STYLE_ELEMENT_ID) as HTMLStyleElement | null;
  if (snapshot.safeMode) {
    styleEl?.remove();
    return;
  }
  const { css, skippedModIds } = buildInjectedCss(snapshot);
  if (skippedModIds.length > 0) {
    console.warn(
      `[mods] Combined mod CSS byte budget (${MAX_COMBINED_MOD_CSS_BYTES} bytes) reached; skipped CSS for: ${skippedModIds.join(", ")}`,
    );
  }
  if (!css) {
    styleEl?.remove();
    return;
  }
  if (!styleEl) {
    styleEl = document.createElement("style");
    styleEl.id = MOD_STYLE_ELEMENT_ID;
    document.head.appendChild(styleEl);
  }
  styleEl.textContent = css;
}

function projectSlots(snapshot: ModsSnapshot): SlotContribution[] {
  if (snapshot.safeMode) return [];
  const out: SlotContribution[] = [];
  for (const mod of snapshot.mods) {
    if (!mod.active) continue;
    for (const entry of mod.manifest.slots) {
      if (!isSlotId(entry.slot)) continue;
      out.push({
        id: `${mod.manifest.id}:${entry.id}`,
        modId: mod.manifest.id,
        slot: entry.slot,
        priority: entry.priority ?? undefined,
        requiresFeature: entry.requires_feature ?? undefined,
        node: entry.node as unknown as SlotContributionNode,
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
    current = snapshot;
    set(snapshot);
    applyInjectedCss(snapshot);
    slotRegistry.replaceAll(projectSlots(snapshot));
    return snapshot;
  }

  function disabled(): string[] {
    return [...get(featureStore).disabled];
  }

  /** Runs `call` and adopts its answer unless a newer call has started since. */
  async function latest(call: () => Promise<ModsSnapshot>): Promise<ModsState> {
    const token = generation.next();
    const snapshot = await call();
    return generation.isCurrent(token) ? adopt(snapshot) : current;
  }

  return {
    subscribe,
    async refresh(): Promise<ModsState> {
      const token = generation.next();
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
