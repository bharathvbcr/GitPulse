import { writable } from "svelte/store";

export type UIExtensionSlotId =
  | "statusbar:left"
  | "statusbar:center"
  | "statusbar:right"
  | "titlebar:right"
  | "sidebar:footer";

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

const VALID_SLOTS: ReadonlySet<string> = new Set([
  "statusbar:left",
  "statusbar:center",
  "statusbar:right",
  "titlebar:right",
  "sidebar:footer",
]);

const VALID_TONES: ReadonlySet<string> = new Set([
  "neutral",
  "accent",
  "ok",
  "warn",
  "danger",
]);

function nonEmptyString(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value : null;
}

function parseOptionalString(value: unknown): string | undefined | null {
  if (value === undefined || value === null) return undefined;
  return typeof value === "string" ? value : null;
}

function parseTone(value: unknown): SlotTone | undefined | null {
  if (value === undefined || value === null) return undefined;
  return typeof value === "string" && VALID_TONES.has(value) ? (value as SlotTone) : null;
}

/**
 * Validates and normalizes a raw slot node from a mod manifest.
 * Returns `null` for malformed payloads so callers can drop invalid nodes
 * without throwing, and maps snake_case `action_id` (falling back to legacy
 * camelCase `actionId`) onto `button.actionId`.
 */
export function parseSlotContributionNode(raw: unknown): SlotContributionNode | null {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  switch (obj.kind) {
    case "text":
    case "badge": {
      const text = nonEmptyString(obj.text);
      const title = parseOptionalString(obj.title);
      const tone = parseTone(obj.tone);
      if (!text || title === null || tone === null) return null;
      return {
        kind: obj.kind,
        text,
        ...(title !== undefined ? { title } : {}),
        ...(tone !== undefined ? { tone } : {}),
      };
    }
    case "button": {
      const label = nonEmptyString(obj.label);
      const actionId = nonEmptyString(obj.action_id) ?? nonEmptyString(obj.actionId);
      const title = parseOptionalString(obj.title);
      const tone = parseTone(obj.tone);
      if (!label || !actionId || title === null || tone === null) return null;
      return {
        kind: "button",
        label,
        actionId,
        ...(title !== undefined ? { title } : {}),
        ...(tone !== undefined ? { tone } : {}),
      };
    }
    case "divider":
      return { kind: "divider" };
    case "spacer":
      return { kind: "spacer" };
    case "progress": {
      const label = nonEmptyString(obj.label);
      const value = obj.value;
      const max = obj.max;
      if (!label || typeof value !== "number" || !Number.isFinite(value) || value < 0) {
        return null;
      }
      if (max !== undefined && max !== null) {
        if (typeof max !== "number" || !Number.isFinite(max) || max <= 0) {
          return null;
        }
        return { kind: "progress", label, value, max };
      }
      return { kind: "progress", label, value };
    }
    default:
      return null;
  }
}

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
