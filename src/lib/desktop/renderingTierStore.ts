import { writable, type Readable } from "svelte/store";

/**
 * Active host-load rendering tier enforced by the Rust rendering governor.
 *
 * Kept in its own leaf module so `interfaceStore.ts`, `wallpaperMotion.ts`,
 * and `nativeRendering.ts` can all subscribe to it without circular imports.
 */
export type RenderingTier = "full" | "balanced" | "conserve";

export interface RenderingTierEvent {
  readonly tier: RenderingTier;
  readonly reason: string | null;
}

/** Tauri event emitted by the Rust rendering governor on tier transitions. */
export const RENDERING_TIER_CHANGED_EVENT = "rendering-tier-changed";

/** Root `<html>` attribute coordinating float blur and glass tier rules in `app.css`. */
export const RENDERING_TIER_ATTRIBUTE = "data-rendering-tier";

export function isRenderingTier(value: unknown): value is RenderingTier {
  return value === "full" || value === "balanced" || value === "conserve";
}

/** Parses a `rendering-tier-changed` payload; returns `null` for unrecognised shapes. */
export function parseRenderingTierEvent(value: unknown): RenderingTierEvent | null {
  if (typeof value !== "object" || value === null) return null;
  const raw = value as Record<string, unknown>;
  if (!isRenderingTier(raw.tier)) return null;
  if (raw.reason !== null && raw.reason !== undefined && typeof raw.reason !== "string") return null;
  const reason = typeof raw.reason === "string" && raw.reason.length > 0 ? raw.reason : null;
  return { tier: raw.tier, reason };
}

/** Writes `data-rendering-tier` on the document root so `app.css` can cap/disable float blur. */
export function applyRenderingTierAttribute(
  tier: RenderingTier,
  target: Pick<HTMLElement, "setAttribute"> | null = typeof document === "undefined" ? null : document.documentElement,
): void {
  if (!target || typeof target.setAttribute !== "function") return;
  target.setAttribute(RENDERING_TIER_ATTRIBUTE, tier);
}

const tierStore = writable<RenderingTierEvent>({ tier: "full", reason: null });

/** Active rendering tier from the Rust governor (`full`, `balanced`, `conserve`). */
export const renderingTierState: Readable<RenderingTierEvent> = { subscribe: tierStore.subscribe };

/** Updates the rendering tier store and `data-rendering-tier` attribute on the root element. */
export function setRenderingTierState(
  event: RenderingTierEvent,
  target: Pick<HTMLElement, "setAttribute"> | null = typeof document === "undefined" ? null : document.documentElement,
): void {
  tierStore.set(event);
  applyRenderingTierAttribute(event.tier, target);
}
