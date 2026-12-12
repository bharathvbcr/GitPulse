import { writable } from "svelte/store";

export type UIExtensionSlotId =
  | "statusbar:left"
  | "statusbar:center"
  | "statusbar:right"
  | "titlebar:right";

export type SlotTone = "neutral" | "accent" | "ok" | "warn" | "danger";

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

/**
 * Mounted extension slots that mods may target. Every entry here must have a
 * corresponding `loadSlotHost` mount point in the UI and appear in Rust's
 * `ALLOWED_SLOTS` allowlist so manifests cannot ask for consent to unmounted
 * surfaces.
 */
export const VALID_SLOTS: ReadonlySet<string> = new Set<UIExtensionSlotId>([
  "statusbar:left",
  "statusbar:center",
  "statusbar:right",
  "titlebar:right",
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
        .filter((c) => isSlotId(c.slot) && c.id && c.modId)
        .sort((a, b) => (a.priority ?? 100) - (b.priority ?? 100));
      set(sorted);
    },
    clear() {
      set([]);
    },
  };
}

export const slotRegistry = createSlotRegistry();
