import { observeResize, type ObserveResizeOptions } from "./observeResize";

/**
 * Guardrail bounds (in CSS pixels) for measured row-height custom properties.
 *
 * A custom theme or `waylode-mod/1` stylesheet may override any `--gp-row-h-*`
 * token, including with hostile values (`0px`, `-10px`, `9999px`). Clamping
 * every measurement to `[min, max]` guarantees virtualized window math never
 * divides by zero, freezes, or blanks a list.
 */
export interface TokenHeightBounds {
  readonly min: number;
  readonly max: number;
}

export const DEFAULT_ROW_HEIGHT_BOUNDS: TokenHeightBounds = {
  min: 14,
  max: 96,
};

export interface RowHeightTokenSpec {
  readonly token: string;
  readonly fallback: number;
  readonly bounds: TokenHeightBounds;
}

/**
 * Single registry pairing each virtualized surface with its CSS custom
 * property in `src/app.css`, its deterministic headless fallback in px, and
 * its safety clamp bounds.
 */
export const ROW_HEIGHT_TOKENS = {
  diff: { token: "--gp-row-h-diff", fallback: 20, bounds: { min: 14, max: 96 } },
  code: { token: "--gp-row-h-code", fallback: 20, bounds: { min: 14, max: 96 } },
  fileTree: { token: "--gp-row-h-tree", fallback: 26, bounds: { min: 16, max: 96 } },
  blame: { token: "--gp-row-h-blame", fallback: 24, bounds: { min: 14, max: 96 } },
  coverageFile: { token: "--gp-row-h-coverage-file", fallback: 26, bounds: { min: 16, max: 96 } },
  coverageSource: { token: "--gp-row-h-coverage-source", fallback: 24, bounds: { min: 14, max: 96 } },
  branchHeader: { token: "--gp-row-h-branch-header", fallback: 30, bounds: { min: 16, max: 96 } },
  branchTwoLine: { token: "--gp-row-h-branch-2", fallback: 40, bounds: { min: 24, max: 120 } },
  branchThreeLine: { token: "--gp-row-h-branch-3", fallback: 62, bounds: { min: 36, max: 140 } },
  commit: { token: "--gp-row-h-commit", fallback: 36, bounds: { min: 18, max: 96 } },
  sidebar: { token: "--gp-row-h-sidebar", fallback: 30, bounds: { min: 18, max: 96 } },
  rail: { token: "--gp-row-h-rail", fallback: 22, bounds: { min: 14, max: 96 } },
  history: { token: "--gp-row-h-history", fallback: 26, bounds: { min: 16, max: 96 } },
  fleet: { token: "--gp-row-h-fleet", fallback: 44, bounds: { min: 22, max: 96 } },
} as const satisfies Record<string, RowHeightTokenSpec>;

export type RowHeightTokenSurface = keyof typeof ROW_HEIGHT_TOKENS;

/**
 * Normalizes `[min, max]` bounds so even inverted or non-finite inputs remain
 * safe positive pixel guardrails.
 */
export function normalizeBounds(bounds?: TokenHeightBounds): TokenHeightBounds {
  const rawMin = bounds?.min;
  const rawMax = bounds?.max;
  const min =
    typeof rawMin === "number" && Number.isFinite(rawMin) && rawMin >= 1
      ? Math.round(rawMin)
      : DEFAULT_ROW_HEIGHT_BOUNDS.min;
  const max =
    typeof rawMax === "number" && Number.isFinite(rawMax) && rawMax >= min
      ? Math.round(rawMax)
      : Math.max(min, DEFAULT_ROW_HEIGHT_BOUNDS.max);
  return { min, max };
}

/**
 * Clamps a fallback pixel height into valid bounds.
 */
export function clampFallbackHeight(
  fallbackPx: number,
  bounds?: TokenHeightBounds,
): number {
  const { min, max } = normalizeBounds(bounds);
  if (!Number.isFinite(fallbackPx) || fallbackPx <= 0) return min;
  return Math.min(max, Math.max(min, Math.round(fallbackPx)));
}

/**
 * Clamps a measured pixel value to `[min, max]`, snapping to whole CSS pixels
 * so DOM rows and canvas pitches stay pixel-aligned.
 *
 * Non-finite inputs fall back to the clamped `fallbackPx`. Explicit `0` or
 * negative values (such as a mod writing `0px` or `-10px`) clamp to `min`.
 */
export function clampTokenHeight(
  measured: number,
  fallbackPx: number,
  bounds?: TokenHeightBounds,
): number {
  const { min, max } = normalizeBounds(bounds);
  if (!Number.isFinite(measured)) {
    return clampFallbackHeight(fallbackPx, { min, max });
  }
  return Math.min(max, Math.max(min, Math.round(measured)));
}

/**
 * Parses a plain numeric pixel string (e.g. `"24px"`, `"0px"`, `"-10px"`,
 * `"26.5px"`). Returns `null` for non-pixel or unparseable strings.
 */
export function parseCssPixelValue(raw: string | null | undefined): number | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (trimmed === "0") return 0;
  const match = /^(-?(?:\d+\.?\d*|\.\d+))px$/i.exec(trimmed);
  if (!match) return null;
  const value = Number(match[1]);
  return Number.isFinite(value) ? value : null;
}

/**
 * Checks whether an explicit custom-property value represents a zero or
 * negative length (e.g. `"0px"`, `"-10px"`, `"0"`, `"-2rem"`).
 */
function isNonPositiveCssLength(raw: string): boolean {
  const trimmed = raw.trim();
  if (!trimmed) return false;
  if (trimmed === "0") return true;
  const match = /^(-?(?:\d+\.?\d*|\.\d+))(?:px|rem|em|vh|vw|pt|ch|ex|cm|mm|in)?$/i.exec(trimmed);
  if (!match) return false;
  const value = Number(match[1]);
  return Number.isFinite(value) && value <= 0;
}

export interface TokenHeightHandle {
  /** Current clamped row height in CSS pixels. */
  get(): number;
  /** Disconnects all observers and removes the probe element. */
  disconnect(): void;
}

export interface ObserveTokenHeightOptions extends ObserveResizeOptions {
  /**
   * Element to attach the hidden probe inside so scoped CSS custom properties
   * (such as `CodeViewer` zoom or `FleetView` compact scale) are inherited.
   * Defaults to `document.body ?? document.documentElement`.
   */
  target?: Element | null;
  /** Injectable MutationObserver constructor for deterministic unit tests. */
  MutationObserver?: typeof MutationObserver;
  /** Injectable `getComputedStyle` for deterministic unit tests. */
  getComputedStyle?: typeof window.getComputedStyle;
}

interface AppearanceWatchRecord {
  listeners: Set<() => void>;
  disconnect: () => void;
}

const documentWatchers = new WeakMap<Document, AppearanceWatchRecord>();

/**
 * Shares a single MutationObserver per Document across all active token probes
 * so appearance updates (`html[data-density]`, `--ui-font-scale`, theme class,
 * and `<style id="waylode-mod-styles">` changes) notify every probe without
 * duplicating observers or touching scroll events.
 */
function subscribeAppearanceMutations(
  doc: Document,
  listener: () => void,
  MutationObserverCtor?: typeof MutationObserver,
): () => void {
  const MO = MutationObserverCtor ?? (typeof globalThis.MutationObserver === "function" ? globalThis.MutationObserver : undefined);
  if (typeof MO !== "function") return () => {};

  // Use a dedicated observer when a custom ctor is injected in tests so tests
  // remain isolated from each other.
  if (MutationObserverCtor) {
    const notify = () => listener();
    const obs = new MO(notify);
    if (doc.documentElement) {
      obs.observe(doc.documentElement, {
        attributes: true,
        attributeFilter: ["data-density", "style", "class"],
      });
    }
    if (doc.head) {
      obs.observe(doc.head, { childList: true, subtree: true, characterData: true });
    }
    return () => obs.disconnect();
  }

  let record = documentWatchers.get(doc);
  if (!record) {
    const listeners = new Set<() => void>();
    const notifyAll = () => {
      for (const fn of listeners) fn();
    };
    const obs = new MO(notifyAll);
    if (doc.documentElement) {
      obs.observe(doc.documentElement, {
        attributes: true,
        attributeFilter: ["data-density", "style", "class"],
      });
    }
    if (doc.head) {
      obs.observe(doc.head, { childList: true, subtree: true, characterData: true });
    }
    record = {
      listeners,
      disconnect: () => {
        obs.disconnect();
        documentWatchers.delete(doc);
      },
    };
    documentWatchers.set(doc, record);
  }

  record.listeners.add(listener);
  return () => {
    const current = documentWatchers.get(doc);
    if (!current) return;
    current.listeners.delete(listener);
    if (current.listeners.size === 0) {
      current.disconnect();
    }
  };
}

/**
 * Reads a probe element's computed pixel height, falling back cleanly when
 * running headless (no layout engine) or when the probe is inside a
 * `display: none` subtree.
 */
export function readProbeHeight(
  probe: Element,
  host: Element,
  tokenName: string,
  fallbackPx: number,
  bounds?: TokenHeightBounds,
  getStyle?: typeof window.getComputedStyle,
): number | null {
  const normalized = normalizeBounds(bounds);
  const rect = typeof probe.getBoundingClientRect === "function" ? probe.getBoundingClientRect() : null;
  const rects = typeof probe.getClientRects === "function" ? probe.getClientRects() : null;

  // An element inside a `display: none` ancestor has zero client rects; keep
  // the last known (or fallback) height until it becomes visible again.
  if (rects && rects.length === 0) {
    return null;
  }

  if (rect && Number.isFinite(rect.height) && rect.height > 0) {
    return clampTokenHeight(rect.height, fallbackPx, normalized);
  }

  const computeStyle =
    getStyle ?? (typeof window !== "undefined" && typeof window.getComputedStyle === "function" ? window.getComputedStyle : null);

  if (computeStyle) {
    const hostStyle = computeStyle(host);
    const rawToken = hostStyle?.getPropertyValue(tokenName)?.trim() ?? "";
    if (rawToken) {
      const parsedToken = parseCssPixelValue(rawToken);
      if (parsedToken !== null) {
        return clampTokenHeight(parsedToken, fallbackPx, normalized);
      }
      if (isNonPositiveCssLength(rawToken)) {
        return normalized.min;
      }
    }

    const probeStyle = computeStyle(probe);
    const parsedProbe = parseCssPixelValue(probeStyle?.height);
    if (parsedProbe !== null) {
      if (parsedProbe > 0) {
        return clampTokenHeight(parsedProbe, fallbackPx, normalized);
      }
      // `height: 0px` with an explicit token value means the stylesheet set 0.
      if (rawToken) {
        return normalized.min;
      }
    }
  }

  return clampFallbackHeight(fallbackPx, normalized);
}

/**
 * Observes the computed pixel height of CSS custom property `tokenName`,
 * clamped to `bounds`, and invokes `onChange` whenever the resolved pixel
 * height changes.
 *
 * - Runs only on mount, probe resize (CSS token / density / font-scale /
 *   mod / local zoom changes), and document appearance mutations — never
 *   during scroll events.
 * - Falls back cleanly to clamped `fallbackPx` in SSR or headless unit tests
 *   without a CSS layout engine.
 */
export function observeTokenHeight(
  tokenName: string,
  fallbackPx: number,
  bounds: TokenHeightBounds = DEFAULT_ROW_HEIGHT_BOUNDS,
  onChange?: (px: number) => void,
  options: ObserveTokenHeightOptions = {},
): TokenHeightHandle {
  const normalized = normalizeBounds(bounds);
  let current = clampFallbackHeight(fallbackPx, normalized);

  if (typeof document === "undefined") {
    onChange?.(current);
    return {
      get: () => current,
      disconnect: () => {},
    };
  }

  const host = options.target ?? document.body ?? document.documentElement;
  if (!host || typeof document.createElement !== "function") {
    onChange?.(current);
    return {
      get: () => current,
      disconnect: () => {},
    };
  }

  const probe = document.createElement("div");
  probe.setAttribute("aria-hidden", "true");
  probe.setAttribute("data-token-probe", tokenName);
  probe.style.position = "fixed";
  probe.style.top = "0";
  probe.style.left = "0";
  probe.style.width = "0";
  probe.style.padding = "0";
  probe.style.margin = "0";
  probe.style.border = "0";
  probe.style.visibility = "hidden";
  probe.style.pointerEvents = "none";
  probe.style.overflow = "hidden";
  probe.style.contain = "strict";
  probe.style.height = `var(${tokenName}, ${current}px)`;
  host.appendChild(probe);

  let disposed = false;

  const commit = (next: number | null) => {
    if (disposed || next === null) return;
    if (next !== current) {
      current = next;
      onChange?.(current);
    }
  };

  const measure = () => {
    commit(readProbeHeight(probe, host, tokenName, fallbackPx, normalized, options.getComputedStyle));
  };

  // Initial synchronous read so the first frame uses the active CSS token.
  const initial = readProbeHeight(probe, host, tokenName, fallbackPx, normalized, options.getComputedStyle);
  if (initial !== null) {
    current = initial;
  }
  onChange?.(current);

  const stopResize = observeResize(
    probe,
    (entries) => {
      if (disposed) return;
      const entryHeight = entries[0]?.contentRect.height;
      if (typeof entryHeight === "number" && Number.isFinite(entryHeight) && entryHeight > 0) {
        commit(clampTokenHeight(entryHeight, fallbackPx, normalized));
        return;
      }
      measure();
    },
    options,
  );

  const doc = host.ownerDocument ?? document;
  const stopMutations = subscribeAppearanceMutations(doc, measure, options.MutationObserver);

  return {
    get: () => current,
    disconnect: () => {
      if (disposed) return;
      disposed = true;
      stopResize();
      stopMutations();
      probe.remove();
    },
  };
}
