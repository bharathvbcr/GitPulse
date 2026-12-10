import { createFrameScheduler, type Caf, type Raf } from "../motion/frameScheduler";
import { observeResize, type ResizeObserverCtor } from "./observeResize";

export type MutationObserverCtor = new (callback: MutationCallback) => MutationObserver;

export interface KeyboardScrollableOptions {
  /**
   * When false, disables dynamic focusability and removes any attributes
   * applied by this action. Defaults to true.
   */
  enabled?: boolean;
  /**
   * Accessible label applied alongside `role="region"` only while the host
   * container is made focusable, avoiding landmark clutter on non-overflowing
   * panes.
   */
  ariaLabel?: string;
  /** Injectable animation-frame scheduler hooks for deterministic tests. */
  raf?: Raf;
  caf?: Caf;
  /** Injectable observer constructors for deterministic tests. */
  ResizeObserver?: ResizeObserverCtor;
  MutationObserver?: MutationObserverCtor;
}

/**
 * Selector for descendants that can be reached via Tab navigation.
 *
 * Containers that already hold keyboard-focusable controls do not need
 * `tabindex="0"` on the scroller itself because focusing a descendant allows
 * keyboard scrolling and avoids adding a redundant Tab stop.
 */
export const FOCUSABLE_DESCENDANT_SELECTOR = [
  "a[href]",
  "area[href]",
  "button:not([disabled])",
  'input:not([disabled]):not([type="hidden"])',
  "select:not([disabled])",
  "textarea:not([disabled])",
  "iframe",
  "audio[controls]",
  "video[controls]",
  "[contenteditable]:not([contenteditable='false'])",
  "details > summary:first-of-type",
  '[tabindex]:not([tabindex="-1"])',
].join(", ");

const OBSERVED_ATTRIBUTES = ["style", "class", "tabindex", "disabled", "hidden", "inert"];

export interface ScrollableBox {
  scrollHeight: number;
  clientHeight: number;
  scrollWidth: number;
  clientWidth: number;
}

/**
 * Returns true when the element's scrollable content exceeds its visible box
 * along either axis.
 */
export function isScrollableOverflow(el: ScrollableBox): boolean {
  return el.scrollHeight > el.clientHeight || el.scrollWidth > el.clientWidth;
}

function isHiddenByStyle(el: Element): boolean {
  if (typeof getComputedStyle !== "function") return false;
  try {
    const style = getComputedStyle(el);
    return style.display === "none" || style.visibility === "hidden";
  } catch {
    return false;
  }
}

/**
 * Returns true when `root` contains at least one visible, enabled,
 * Tab-reachable descendant.
 */
export function hasFocusableDescendant(root: Element): boolean {
  const candidates = root.querySelectorAll(FOCUSABLE_DESCENDANT_SELECTOR);
  for (let i = 0; i < candidates.length; i += 1) {
    const el = candidates[i];
    if (el.hasAttribute("disabled")) continue;
    if (el.hasAttribute("tabindex")) {
      const parsed = Number.parseInt(el.getAttribute("tabindex") ?? "", 10);
      if (Number.isNaN(parsed) || parsed < 0) continue;
    }
    if (typeof el.closest === "function" && el.closest("[hidden], [inert]")) continue;
    if (isHiddenByStyle(el)) continue;
    return true;
  }
  return false;
}

/**
 * Svelte action that makes an overflowing non-interactive scroll container
 * keyboard-focusable (`tabindex="0"`) per WCAG 2.2 SC 2.1.1 (Techniques G202
 * and SCR29), without adding Tab stops to short panes or interactive lists.
 *
 * Resize and DOM mutations are coalesced onto animation frames via
 * `observeResize` and `createFrameScheduler` so rapid Markdown edits and
 * virtualized scrolling do not thrash layout. Focus is preserved whenever the
 * host itself is `document.activeElement`, deferring attribute removal until
 * blur.
 */
export function keyboardScrollable(
  node: HTMLElement,
  initialOptions?: KeyboardScrollableOptions,
) {
  let options: KeyboardScrollableOptions = initialOptions ?? {};
  let disposed = false;
  let appliedTabindex = false;
  let appliedRole = false;
  let appliedAriaLabel = false;

  const scheduler = createFrameScheduler(options.raf, options.caf);

  function isNodeFocused(): boolean {
    const doc = node.ownerDocument ?? (typeof document !== "undefined" ? document : null);
    return doc?.activeElement === node;
  }

  function applyLabel(label: string | undefined): void {
    const trimmed = label?.trim() ?? "";
    if (trimmed) {
      if (!node.hasAttribute("role") || appliedRole) {
        if (node.getAttribute("role") !== "region") {
          node.setAttribute("role", "region");
        }
        appliedRole = true;
      }
      if (!node.hasAttribute("aria-label") || appliedAriaLabel) {
        if (node.getAttribute("aria-label") !== trimmed) {
          node.setAttribute("aria-label", trimmed);
        }
        appliedAriaLabel = true;
      }
      return;
    }
    if (appliedRole) {
      node.removeAttribute("role");
      appliedRole = false;
    }
    if (appliedAriaLabel) {
      node.removeAttribute("aria-label");
      appliedAriaLabel = false;
    }
  }

  function clearApplied(preserveFocus: boolean): void {
    if (preserveFocus && isNodeFocused()) return;
    if (appliedTabindex) {
      node.removeAttribute("tabindex");
      appliedTabindex = false;
    }
    if (appliedRole) {
      node.removeAttribute("role");
      appliedRole = false;
    }
    if (appliedAriaLabel) {
      node.removeAttribute("aria-label");
      appliedAriaLabel = false;
    }
  }

  function evaluate(): void {
    if (disposed) return;
    const enabled = options.enabled ?? true;
    const shouldBeFocusable =
      enabled && isScrollableOverflow(node) && !hasFocusableDescendant(node);

    if (shouldBeFocusable) {
      if (appliedTabindex || !node.hasAttribute("tabindex")) {
        if (node.getAttribute("tabindex") !== "0") {
          node.setAttribute("tabindex", "0");
        }
        appliedTabindex = true;
      }
      if (appliedTabindex) {
        applyLabel(options.ariaLabel);
      }
      return;
    }

    clearApplied(true);
  }

  function scheduleEvaluate(): void {
    if (disposed) return;
    scheduler.schedule(() => evaluate());
  }

  const stopResize = observeResize(
    node,
    () => {
      scheduler.cancel();
      evaluate();
    },
    {
      raf: options.raf,
      caf: options.caf,
      ResizeObserver: options.ResizeObserver,
    },
  );

  const MO = options.MutationObserver ?? globalThis.MutationObserver;
  let mutationObserver: MutationObserver | null = null;
  if (typeof MO === "function") {
    mutationObserver = new MO((records) => {
      if (disposed) return;
      // Ignore our own tabindex/role/aria-label writes on the host element.
      const onlyHostAttrs =
        records.length > 0 &&
        records.every((record) => record.type === "attributes" && record.target === node);
      if (onlyHostAttrs) return;
      scheduleEvaluate();
    });
    mutationObserver.observe(node, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: OBSERVED_ATTRIBUTES,
    });
  }

  const onBlur = () => scheduleEvaluate();
  const onLoad = () => scheduleEvaluate();
  node.addEventListener?.("blur", onBlur, { passive: true });
  node.addEventListener?.("load", onLoad, { capture: true, passive: true });

  evaluate();

  return {
    update(nextOptions?: KeyboardScrollableOptions) {
      options = nextOptions ?? {};
      evaluate();
    },
    destroy() {
      disposed = true;
      scheduler.cancel();
      stopResize();
      mutationObserver?.disconnect();
      node.removeEventListener?.("blur", onBlur);
      node.removeEventListener?.("load", onLoad, true);
      clearApplied(false);
    },
  };
}
