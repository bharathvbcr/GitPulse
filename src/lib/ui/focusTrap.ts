export interface FocusableProbe {
  hasAttribute(qualifiedName: string): boolean;
  getAttribute(qualifiedName: string): string | null;
}

/**
 * Elements that can receive keyboard focus, in the order Tab would visit
 * them. Disabled controls are excluded here; enumeration filters negative
 * tab indices even when a native control matches another selector below.
 */
export const FOCUSABLE_SELECTOR = [
  "a[href]",
  "area[href]",
  "button:not([disabled])",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "iframe",
  "[tabindex]:not([tabindex='-1'])",
  "[contenteditable='true']",
  "[contenteditable='']",
].join(", ");

function isHiddenFromTabOrder(el: FocusableProbe): boolean {
  if (el.hasAttribute("hidden")) return true;
  if (el.getAttribute("aria-hidden") === "true") return true;
  return false;
}

/**
 * Enumerate the focusable descendants of `container` in DOM order, skipping
 * elements hidden from the accessibility tree. Layout-based hiding
 * (`display: none`) cannot be detected without a live renderer; cycling
 * compensates by re-verifying that each `.focus()` actually moved focus.
 *
 * Pure apart from reading the container: safe to exercise with fixture
 * objects in unit tests.
 */
export function enumerateFocusables<T extends FocusableProbe>(
  container: { querySelectorAll(selectors: string): ArrayLike<T> },
): T[] {
  const found: T[] = [];
  const candidates = container.querySelectorAll(FOCUSABLE_SELECTOR);
  for (let i = 0; i < candidates.length; i += 1) {
    const candidate = candidates[i];
    if (Number.parseInt(candidate.getAttribute("tabindex") ?? "", 10) < 0) continue;
    if (!isHiddenFromTabOrder(candidate)) found.push(candidate);
  }
  return found;
}

interface Documentish {
  activeElement: Element | null;
  addEventListener?: (
    type: string,
    listener: EventListener,
    options?: boolean | AddEventListenerOptions,
  ) => void;
  removeEventListener?: (
    type: string,
    listener: EventListener,
    options?: boolean | EventListenerOptions,
  ) => void;
}

interface ActiveTrap {
  node: HTMLElement;
}

/**
 * LIFO stack of mounted focus traps. Only the topmost connected trap handles
 * document-level Tab events so nested modals (or a portaled dialog popover
 * opened above a modal) never fight over Tab containment.
 */
const activeTraps: ActiveTrap[] = [];

function isTopmostTrap(entry: ActiveTrap): boolean {
  while (
    activeTraps.length > 0 &&
    activeTraps[activeTraps.length - 1].node.isConnected === false
  ) {
    activeTraps.pop();
  }
  return activeTraps[activeTraps.length - 1] === entry;
}

function ownerDocumentOf(node: Node): Documentish {
  return (
    (node.ownerDocument as unknown as Documentish | null) ??
    (typeof document === "undefined" ? { activeElement: null } : document)
  );
}

const wrap = (index: number, length: number): number =>
  ((index % length) + length) % length;

// instanceof against DOM globals must be guarded: this module is imported
// (and unit-tested) in plain Node where `HTMLElement`/`Element` are absent.
function isHtmlElement(value: unknown): value is HTMLElement {
  return typeof HTMLElement !== "undefined" && value instanceof HTMLElement;
}

/**
 * Move focus one step through `container`'s focusables, wrapping at both
 * ends. When focus currently sits outside the container it enters from the
 * front (forward) or back (backward). A candidate that silently fails to
 * take focus (e.g. visually hidden without [hidden]) is skipped, so the
 * cycle can never get stuck on an unfocusable match.
 */
export function cycleFocus(container: HTMLElement, forward: boolean): void {
  const items = enumerateFocusables(container);
  if (items.length === 0) {
    container.focus();
    return;
  }
  const doc = ownerDocumentOf(container);
  const current = doc.activeElement;
  // Membership by identity alone — no `instanceof Element`, which would
  // misfire in non-browser runtimes where the DOM globals are undefined.
  const currentIndex = items.findIndex((item) => item === current);
  // Stepping from -1 forward lands on 0; from length backward lands on the
  // last item — i.e. outside-focus enters the ring at its near edge.
  const start = currentIndex >= 0 ? currentIndex : forward ? -1 : items.length;

  for (let step = 1; step <= items.length; step += 1) {
    const index = wrap(forward ? start + step : start - step, items.length);
    const candidate = items[index];
    if (!isHtmlElement(candidate)) continue;
    candidate.focus();
    if (ownerDocumentOf(candidate).activeElement === candidate) return;
  }
  // Nothing accepted focus (fully hidden dialog?): park on the shell so
  // keyboard events keep flowing into the dialog subtree.
  container.focus();
}

export interface TrapFocusOptions {
  /**
   * Whether the action moves focus on mount. True (default) focuses
   * `initial()` when it returns an element, else the first focusable.
   * False hands initial-focus duty to the host component entirely.
   */
  autofocus?: boolean;
  /** Preferred initial-focus target; consulted only when autofocus is set. */
  initial?: () => HTMLElement | null;
  /**
   * Whether destroying the trap restores focus to the element that held it on
   * mount. True by default; callers that manage conditional restoration (such
   * as `popover`, which avoids stealing focus on outside pointer clicks) pass
   * `false`.
   */
  restoreFocus?: boolean;
}

/**
 * Svelte action: modal dialog focus management.
 *
 * On mount it records the previously focused element, moves focus inside
 * `node`, and intercepts Tab/Shift+Tab on `ownerDocument` (falling back to
 * `node` in bare-Node test doubles without `document.addEventListener`) so
 * keyboard focus cycles within the topmost active dialog and cannot escape
 * behind the modal backdrop. On destroy the previously focused element regains
 * focus — unless it left the document meanwhile or `restoreFocus` is `false`.
 */
export function trapFocus(node: HTMLElement, options: TrapFocusOptions = {}) {
  if (typeof document === "undefined") {
    // No DOM (SSR import-time evaluation): nothing to attach or restore.
    return { update(_next: TrapFocusOptions) {}, destroy() {} };
  }

  const doc = ownerDocumentOf(node);
  const previous = isHtmlElement(doc.activeElement) ? doc.activeElement : null;
  let config = options;
  const entry: ActiveTrap = { node };

  const placeInitialFocus = () => {
    const shouldAutofocus = config.autofocus ?? true;
    if (!shouldAutofocus) return;
    const preferred = config.initial?.() ?? null;
    if (isHtmlElement(preferred)) {
      preferred.focus();
      return;
    }
    const first = enumerateFocusables(node).find(
      (el): el is HTMLElement => isHtmlElement(el),
    );
    if (first) first.focus();
    else if (node.hasAttribute("tabindex")) node.focus();
  };

  function onKeyDown(event: KeyboardEvent) {
    if (!isTopmostTrap(entry)) return;
    if (event.key !== "Tab" || event.altKey || event.ctrlKey || event.metaKey) {
      return;
    }
    event.preventDefault();
    cycleFocus(node, !event.shiftKey);
  }

  activeTraps.push(entry);
  const useDocListener =
    typeof doc.addEventListener === "function" &&
    typeof doc.removeEventListener === "function";
  if (useDocListener) {
    doc.addEventListener!("keydown", onKeyDown as EventListener);
  } else {
    node.addEventListener("keydown", onKeyDown);
  }
  placeInitialFocus();

  return {
    update(next: TrapFocusOptions) {
      config = next;
    },
    destroy() {
      const idx = activeTraps.lastIndexOf(entry);
      if (idx >= 0) activeTraps.splice(idx, 1);
      if (useDocListener) {
        doc.removeEventListener!("keydown", onKeyDown as EventListener);
      } else {
        node.removeEventListener("keydown", onKeyDown);
      }
      if ((config.restoreFocus ?? true) && previous?.isConnected) {
        previous.focus();
      }
    },
  };
}

// Node.DOCUMENT_POSITION_PRECEDING / _FOLLOWING, spelled out so the helper
// runs in plain Node where the `Node` global is absent.
const POSITION_PRECEDING = 2;
const POSITION_FOLLOWING = 4;

/**
 * Where a popup menu hands focus when Tab closes it: the tab stop next to the
 * control that opened it, outside the popup, in document order. Falls back to
 * the first/last stop when the opener is gone or not itself a tab stop.
 * Focus moves on a zero-delay timeout so it lands after the popup unmounts.
 */
export function focusAdjacentToMenuOpener(
  popup: HTMLElement,
  opener: HTMLElement | null,
  backwards: boolean,
  root: { querySelectorAll(selectors: string): ArrayLike<HTMLElement> } = document,
): void {
  const candidates = enumerateFocusables<HTMLElement>(root).filter(
    (candidate) =>
      candidate.tabIndex >= 0 &&
      !popup.contains(candidate) &&
      candidate.getClientRects().length > 0,
  );
  if (candidates.length === 0) return;

  const openerIndex = opener ? candidates.indexOf(opener) : -1;
  let target = openerIndex >= 0
    ? candidates[openerIndex + (backwards ? -1 : 1)]
    : undefined;
  if (!target && opener?.isConnected) {
    const direction = backwards ? POSITION_PRECEDING : POSITION_FOLLOWING;
    const ordered = backwards ? [...candidates].reverse() : candidates;
    target = ordered.find((candidate) => opener.compareDocumentPosition(candidate) & direction);
  }
  target ??= candidates[backwards ? candidates.length - 1 : 0];
  globalThis.setTimeout(() => target?.focus(), 0);
}
