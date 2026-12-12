import type { ActionReturn } from "svelte/action";
import { createResizeObservation, type ObserveResizeOptions } from "../dom/observeResize";

export interface AutosizeParams {
  /** Current textarea value; changing it triggers a height recalculation. */
  value: string;
  /** Optional minimum height in pixels (defaults to 0). */
  minHeight?: number;
  /** Maximum height in pixels before the textarea scrolls (defaults to 240). */
  maxHeight?: number;
  /**
   * Any reactive typography or layout key (such as `maviPrefs.textSize`) whose
   * change alters line wrapping or line height without changing `value`.
   */
  trigger?: string | number;
  /** Optional observer/frame overrides for deterministic unit tests. */
  observeOptions?: ObserveResizeOptions;
}

const DEFAULT_MAX_HEIGHT = 240;
const WIDTH_EPSILON_PX = 0.5;

/**
 * Svelte action that keeps a `<textarea>` sized to its content within
 * `[minHeight, maxHeight]`.
 *
 * Recalculates on mount, on `value` or `trigger` (e.g. `textSize`) changes, on
 * native `input` events, and on `ResizeObserver` width changes coalesced to a
 * single animation frame. Height-only observer notifications are ignored so
 * updating `style.height` never feeds back into a resize loop.
 */
export function autosize(
  node: HTMLTextAreaElement,
  params: AutosizeParams,
): ActionReturn<AutosizeParams> {
  let current: AutosizeParams = params;
  let destroyed = false;
  let lastWidth: number | null = node.clientWidth > 0 ? node.clientWidth : null;

  function resize(): void {
    if (destroyed) return;
    const min = current.minHeight ?? 0;
    const max = current.maxHeight ?? DEFAULT_MAX_HEIGHT;
    node.style.height = "auto";
    const clamped = Math.max(min, Math.min(node.scrollHeight, max));
    if (clamped > 0) {
      node.style.height = `${clamped}px`;
    } else {
      node.style.height = "";
    }
  }

  function scheduleResizeIfValuePending(): void {
    if (node.value !== current.value) {
      queueMicrotask(resize);
    }
  }

  const observation = createResizeObservation((entries) => {
    if (destroyed) return;
    const entry = entries.find((e) => e.target === node) ?? entries[0];
    const width = entry?.contentRect?.width ?? node.clientWidth;
    if (lastWidth !== null && Math.abs(width - lastWidth) < WIDTH_EPSILON_PX) {
      return;
    }
    lastWidth = width;
    resize();
  }, params.observeOptions);
  observation.observe(node);

  node.addEventListener("input", resize);
  resize();
  scheduleResizeIfValuePending();

  return {
    update(next: AutosizeParams) {
      const changed =
        next.value !== current.value ||
        next.trigger !== current.trigger ||
        next.minHeight !== current.minHeight ||
        next.maxHeight !== current.maxHeight;
      current = next;
      if (!changed) return;
      resize();
      scheduleResizeIfValuePending();
    },
    destroy() {
      destroyed = true;
      node.removeEventListener("input", resize);
      observation.disconnect();
    },
  };
}
