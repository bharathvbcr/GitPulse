import { writable } from "svelte/store";

export type UIExtensionSlotId =
  | "statusbar:left"
  | "statusbar:center"
  | "statusbar:right"
  | "titlebar:right"
  | "sidebar:footer";

export type SlotTone = "neutral" | "accent" | "ok" | "warn" | "danger";

export const MAX_SLOT_TEXT_LEN = 64;
export const MAX_SLOT_BADGE_LEN = 32;
export const MAX_SLOT_LABEL_LEN = 48;
export const MAX_SLOT_TITLE_LEN = 160;
export const MAX_SLOT_ACTION_ID_LEN = 128;

const VALID_TONES: ReadonlySet<string> = new Set<SlotTone>([
  "neutral",
  "accent",
  "ok",
  "warn",
  "danger",
]);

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

export function isSlotId(value: unknown): value is UIExtensionSlotId {
  return typeof value === "string" && VALID_SLOTS.has(value);
}

function normalizeRequiredText(value: unknown, maxLen: number): string | null {
  if (typeof value !== "string") return null;
  const trimmed = value.trim();
  if (trimmed.length === 0) return null;
  return trimmed.slice(0, maxLen);
}

function normalizeOptionalTitle(value: unknown): string | undefined {
  if (typeof value !== "string") return undefined;
  const trimmed = value.trim();
  if (trimmed.length === 0) return undefined;
  return trimmed.slice(0, MAX_SLOT_TITLE_LEN);
}

function normalizeTone(value: unknown): SlotTone | undefined {
  if (typeof value !== "string" || !VALID_TONES.has(value)) return undefined;
  return value as SlotTone;
}

/**
 * Validates and normalizes an untyped manifest slot node into one of the six
 * allowed declarative `SlotContributionNode` shapes, capping display strings,
 * checking tone values, and normalizing both `actionId` and `action_id`.
 * Returns `null` when the payload is malformed so callers can skip it cleanly.
 */
export function normalizeSlotNode(raw: unknown): SlotContributionNode | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  switch (obj.kind) {
    case "text": {
      const text = normalizeRequiredText(obj.text, MAX_SLOT_TEXT_LEN);
      if (!text) return null;
      const title = normalizeOptionalTitle(obj.title);
      const tone = normalizeTone(obj.tone);
      return {
        kind: "text",
        text,
        ...(title !== undefined ? { title } : {}),
        ...(tone !== undefined ? { tone } : {}),
      };
    }
    case "badge": {
      const text = normalizeRequiredText(obj.text, MAX_SLOT_BADGE_LEN);
      if (!text) return null;
      const title = normalizeOptionalTitle(obj.title);
      const tone = normalizeTone(obj.tone);
      return {
        kind: "badge",
        text,
        ...(title !== undefined ? { title } : {}),
        ...(tone !== undefined ? { tone } : {}),
      };
    }
    case "button": {
      const label = normalizeRequiredText(obj.label, MAX_SLOT_LABEL_LEN);
      if (!label) return null;
      const rawAction =
        typeof obj.actionId === "string" && obj.actionId.trim().length > 0
          ? obj.actionId
          : typeof obj.action_id === "string" && obj.action_id.trim().length > 0
            ? obj.action_id
            : null;
      if (!rawAction) return null;
      const actionId = rawAction.trim();
      if (actionId.length > MAX_SLOT_ACTION_ID_LEN) return null;
      const title = normalizeOptionalTitle(obj.title);
      const tone = normalizeTone(obj.tone);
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
    case "progress": {
      const label = normalizeRequiredText(obj.label, MAX_SLOT_LABEL_LEN);
      if (!label) return null;
      if (typeof obj.value !== "number" || !Number.isFinite(obj.value)) return null;
      if (obj.max !== undefined) {
        if (typeof obj.max !== "number" || !Number.isFinite(obj.max) || obj.max <= 0) return null;
        return { kind: "progress", label, value: obj.value, max: obj.max };
      }
      return { kind: "progress", label, value: obj.value };
    }
    case "spacer":
      return { kind: "spacer" };
    default:
      return null;
  }
}

function createSlotRegistry() {
  const { subscribe, set } = writable<readonly SlotContribution[]>([]);
  return {
    subscribe,
    replaceAll(contributions: readonly SlotContribution[]) {
      const seen = new Set<string>();
      const valid: SlotContribution[] = [];
      for (const c of contributions) {
        if (!isSlotId(c.slot) || !c.id || !c.modId) continue;
        const node = normalizeSlotNode(c.node);
        if (!node) continue;
        if (seen.has(c.id)) continue;
        seen.add(c.id);
        valid.push({ ...c, node });
      }
      valid.sort((a, b) => (a.priority ?? 100) - (b.priority ?? 100));
      set(valid);
    },
    clear() {
      set([]);
    },
  };
}

export const slotRegistry = createSlotRegistry();
