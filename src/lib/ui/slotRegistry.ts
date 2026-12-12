import { writable } from "svelte/store";

export type UIExtensionSlotId =
  | "statusbar:left"
  | "statusbar:center"
  | "statusbar:right"
  | "titlebar:right"
  | "sidebar:footer";

/** Mirrors `ModSlotTone` in src-tauri/src/mods/schema.rs. */
export type ModSlotTone = "neutral" | "accent" | "ok" | "warn" | "danger";
export type SlotTone = ModSlotTone;

export type SlotContributionNode =
  | { readonly kind: "text"; readonly text: string; readonly title?: string; readonly tone?: SlotTone }
  | { readonly kind: "badge"; readonly text: string; readonly title?: string; readonly tone?: SlotTone }
  | {
      readonly kind: "button";
      readonly label: string;
      readonly title?: string;
      readonly actionId: string;
      readonly tone?: SlotTone;
    }
  | { readonly kind: "divider" }
  | { readonly kind: "progress"; readonly label: string; readonly value: number; readonly max?: number }
  | { readonly kind: "spacer" };

export interface SlotContribution {
  readonly id: string;
  readonly modId: string;
  readonly slot: UIExtensionSlotId;
  readonly priority?: number;
  /** A feature id (spec 005) that must not be off for this contribution to show. */
  readonly requiresFeature?: string;
  readonly node: SlotContributionNode;
}

export const VALID_SLOTS: ReadonlySet<string> = new Set([
  "statusbar:left",
  "statusbar:center",
  "statusbar:right",
  "titlebar:right",
  "sidebar:footer",
]);

export function isSlotId(value: unknown): value is UIExtensionSlotId {
  return typeof value === "string" && VALID_SLOTS.has(value);
}

function createSlotRegistry() {
  const { subscribe, set } = writable<readonly SlotContribution[]>([]);
  return {
    subscribe,
    replaceAll(contributions: readonly SlotContribution[]) {
      const sorted = [...contributions]
        .filter((c) => c && isSlotId(c.slot) && Boolean(c.id) && Boolean(c.modId) && Boolean(c.node))
        .sort((a, b) => (a.priority ?? 100) - (b.priority ?? 100));
      const seen = new Set<string>();
      const deduped: SlotContribution[] = [];
      for (const entry of sorted) {
        if (seen.has(entry.id)) continue;
        seen.add(entry.id);
        deduped.push(entry);
      }
      set(deduped);
    },
    clear() {
      set([]);
    },
  };
}

export const slotRegistry = createSlotRegistry();
