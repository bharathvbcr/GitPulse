/**
 * Shared reactive store for display-level accessibility preferences that hide
 * translucent materials and wallpapers in `app.css`:
 * - `data-transparency="reduced"` on `<html>` (from `transparencyPreference.ts`
 *   native macOS bridge, the in-app toggle, or a test/harness stamp)
 * - `(prefers-reduced-transparency: reduce)`
 * - `(prefers-contrast: more)`
 * - `(forced-colors: active)`
 *
 * Centralizing these signals ensures `apply.ts` (suppression notices) and
 * `wallpaperMotion.ts` (halting hidden video/CSS animations) always agree with
 * the stylesheet's accessibility overrides.
 */
import type { Readable, Subscriber } from "svelte/store";

export const REDUCED_TRANSPARENCY_QUERY = "(prefers-reduced-transparency: reduce)";
export const MORE_CONTRAST_QUERY = "(prefers-contrast: more)";
export const FORCED_COLORS_QUERY = "(forced-colors: active)";

const TRANSPARENCY_ATTRIBUTE = "data-transparency";
const REDUCED = "reduced";

export interface AccessibilityDisplayState {
  /** True when `data-transparency="reduced"` is active or `(prefers-reduced-transparency: reduce)` matches. */
  readonly reduceTransparency: boolean;
  /** True when `data-transparency="reduced"` is active (native bridge, user toggle, or DOM attribute). */
  readonly attributeReducedTransparency: boolean;
  /** True when `(prefers-reduced-transparency: reduce)` matches. */
  readonly mediaReducedTransparency: boolean;
  /** True when `(prefers-contrast: more)` matches. */
  readonly moreContrast: boolean;
  /** True when `(forced-colors: active)` matches. */
  readonly forcedColors: boolean;
}

export const DEFAULT_ACCESSIBILITY_DISPLAY: AccessibilityDisplayState = {
  reduceTransparency: false,
  attributeReducedTransparency: false,
  mediaReducedTransparency: false,
  moreContrast: false,
  forcedColors: false,
};

export interface AccessibilityDisplayStore extends Readable<AccessibilityDisplayState> {
  /** Publishes the effective `data-transparency="reduced"` state from `transparencyPreference.ts`. */
  publishTransparencyReduced(reduced: boolean): void;
  /** Detaches any DOM or media listeners immediately. */
  stop(): void;
}

export interface AccessibilityDisplayOptions {
  readonly doc?: Document | null;
}

function sameState(a: AccessibilityDisplayState, b: AccessibilityDisplayState): boolean {
  return (
    a.reduceTransparency === b.reduceTransparency &&
    a.attributeReducedTransparency === b.attributeReducedTransparency &&
    a.mediaReducedTransparency === b.mediaReducedTransparency &&
    a.moreContrast === b.moreContrast &&
    a.forcedColors === b.forcedColors
  );
}

/**
 * Creates a reactive store tracking display accessibility signals for a
 * document (defaulting to the global `document` when available).
 *
 * Media query listeners and the root `MutationObserver` are attached while at
 * least one subscriber is active and cleaned up when the last unsubscribes or
 * `stop()` is called.
 */
export function createAccessibilityDisplayStore(
  options: AccessibilityDisplayOptions = {},
): AccessibilityDisplayStore {
  const subscribers = new Set<Subscriber<AccessibilityDisplayState>>();
  let publishedReduced = false;
  let detach: (() => void) | null = null;
  let mediaReducedTransparency: MediaQueryList | null = null;
  let mediaMoreContrast: MediaQueryList | null = null;
  let mediaForcedColors: MediaQueryList | null = null;

  const resolveDoc = (): Document | null => {
    if (options.doc !== undefined) return options.doc;
    return typeof document === "undefined" ? null : document;
  };

  const readAttrReduced = (doc: Document | null): boolean => {
    const root = doc?.documentElement;
    if (!root || typeof root.getAttribute !== "function") return false;
    return root.getAttribute(TRANSPARENCY_ATTRIBUTE) === REDUCED;
  };

  const queryMedia = (doc: Document | null, query: string): MediaQueryList | null => {
    const view = doc?.defaultView;
    if (!view || typeof view.matchMedia !== "function") return null;
    return view.matchMedia(query);
  };

  const snapshot = (): AccessibilityDisplayState => {
    const doc = resolveDoc();
    const attrReduced = publishedReduced || readAttrReduced(doc);
    const reducedMedia = (mediaReducedTransparency ?? queryMedia(doc, REDUCED_TRANSPARENCY_QUERY))?.matches === true;
    const moreContrast = (mediaMoreContrast ?? queryMedia(doc, MORE_CONTRAST_QUERY))?.matches === true;
    const forcedColors = (mediaForcedColors ?? queryMedia(doc, FORCED_COLORS_QUERY))?.matches === true;
    return {
      reduceTransparency: attrReduced || reducedMedia,
      attributeReducedTransparency: attrReduced,
      mediaReducedTransparency: reducedMedia,
      moreContrast,
      forcedColors,
    };
  };

  let current: AccessibilityDisplayState = snapshot();

  const notify = (): void => {
    const next = snapshot();
    if (sameState(current, next)) return;
    current = next;
    for (const run of subscribers) run(current);
  };

  const attach = (): void => {
    if (detach !== null) return;
    const doc = resolveDoc();
    if (!doc) return;
    const stops: (() => void)[] = [];
    mediaReducedTransparency = queryMedia(doc, REDUCED_TRANSPARENCY_QUERY);
    mediaMoreContrast = queryMedia(doc, MORE_CONTRAST_QUERY);
    mediaForcedColors = queryMedia(doc, FORCED_COLORS_QUERY);

    const onChange = () => notify();
    for (const mql of [mediaReducedTransparency, mediaMoreContrast, mediaForcedColors]) {
      if (!mql || typeof mql.addEventListener !== "function") continue;
      mql.addEventListener("change", onChange);
      stops.push(() => mql.removeEventListener("change", onChange));
    }

    const root = doc.documentElement;
    if (root && typeof MutationObserver !== "undefined" && typeof root.getAttribute === "function") {
      const observer = new MutationObserver(onChange);
      observer.observe(root, { attributes: true, attributeFilter: [TRANSPARENCY_ATTRIBUTE] });
      stops.push(() => observer.disconnect());
    }

    detach = () => {
      for (const stop of stops) stop();
      mediaReducedTransparency = null;
      mediaMoreContrast = null;
      mediaForcedColors = null;
      detach = null;
    };
  };

  const stop = (): void => {
    detach?.();
  };

  return {
    subscribe(run) {
      if (subscribers.size === 0) attach();
      current = snapshot();
      subscribers.add(run);
      run(current);
      return () => {
        subscribers.delete(run);
        if (subscribers.size === 0) stop();
      };
    },
    publishTransparencyReduced(reduced: boolean) {
      publishedReduced = reduced;
      notify();
    },
    stop,
  };
}

/** Shared singleton store for the current document's accessibility display state. */
export const accessibilityDisplay: AccessibilityDisplayStore = createAccessibilityDisplayStore();

/** Publishes `data-transparency="reduced"` state updates from `transparencyPreference.ts`. */
export function publishTransparencyReduced(reduced: boolean): void {
  accessibilityDisplay.publishTransparencyReduced(reduced);
}
