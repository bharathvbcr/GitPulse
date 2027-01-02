// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * One owner for anchored popovers: where a panel opens, and every reason it
 * closes.
 *
 * Ten surfaces used to hand-roll this — a `clampMenuPosition` call, a
 * `shouldDismissOverlay` call, and an `onMount` block pairing
 * `addEventListener` with `removeEventListener` for some subset of
 * pointerdown / click / contextmenu / scroll / resize / keydown. They had
 * drifted into ten different answers to the same questions, and the
 * differences were invisible at the call site: whether the pointer listener
 * ran on the capture phase, whether an outside *scroll* dismissed, whether a
 * resize closed or repositioned, whether the menu re-measured after its
 * content changed size. Three of those differences were defects rather than
 * decisions (see below).
 *
 * The action attaches to the popover node itself, which is the single most
 * useful thing about it: **listener lifetime becomes popover lifetime**. The
 * old blocks lived for the whole component and opened with `if (!open)
 * return` guards, so a component could — and did — hold four window listeners
 * while showing nothing. A node inside `{#if open}` cannot.
 *
 * What stays with the call site, because it genuinely differs there:
 *
 * * **The dismiss selector.** What counts as "inside" is a per-surface fact;
 *   most sites must count their own trigger as inside, or the pointerdown
 *   that opens the panel closes it a beat before the click reopens it.
 * * **Focus restoration.** Which element regains focus — and whether any
 *   does — belongs to the surface. `restoreFocusTo` is offered for the
 *   deferred spelling most sites want; nothing forces it.
 * * **Keyboard ownership.** Menus with custom keyboard behaviour (type-ahead,
 *   Tab-out focus handoff, or multi-column roving focus) keep their own
 *   `onkeydown` handler and pass `escape: "none"`. Standard vertical
 *   `role="menu"` popovers opt into `menuKeyboard` so `use:popover` owns
 *   initial focus, `ArrowDown` / `ArrowUp` / `Home` / `End` roving focus
 *   across enabled items, and `Escape` dismissal with focus restoration.
 *   A `role="dialog"` panel opts into `dialogKeyboard` instead, which moves
 *   focus in when it opens and keeps `Tab` inside. It never moves focus back:
 *   the site's own `restoreFocusTo` stays the only thing that does.
 */

import type { TransitionConfig } from "svelte/transition";
import { clampMenuPosition } from "../branches/menuPosition";
import { renderedIn } from "../dom/portal";
import { shouldDismissOverlay } from "./dismiss";
import { cycleFocus, enumerateFocusables } from "./focusTrap";
import { headerTransition } from "./headerMotion";

/**
 * The one exit every popover this module places leaves with, as a Svelte
 * `out:` transition: `out:popoverExit` on the element that carries
 * `use:popover`.
 *
 * It has to be a transition and not part of the action. An action's `destroy`
 * runs as the node goes, so it has nothing left to animate; only an `out:`
 * directive makes Svelte keep the node until the animation ends.
 * `popover.exit.contract.test.ts` fails a `use:popover` element that lacks it
 * (the three that own a different exit are listed there).
 *
 * It is `EXIT_MS.fast` (70 ms, the cap every exit shares) on transform and
 * opacity only, over the exit curve, so a close never re-lays-out the page
 * behind it. Reduced motion (the system preference or the in-app setting)
 * makes the duration 0 and Svelte skips the outro, so the popover just goes.
 * The frames are the header's own popup frames, so the repository strip's
 * overflow menu and hover card and every other popover leave the same way.
 *
 * Svelte calls a transition as `(node, params, { direction })` and the exit
 * takes none of them, so the signature is the optional-argument form the
 * header's transitions use.
 */
/**
 * Active popovers keyed by their DOM node so `popoverExit(node)` can mark them
 * exiting the instant Svelte starts the outro, before `destroy()` runs 70 ms
 * later. Without this, a closing menu's window-level capture `keydown` listener
 * stays alive during the exit animation and steals `ArrowDown`/`Escape` from
 * whatever surface opened next.
 */
const outroHooks = new WeakMap<Element, () => void>();

export const popoverExit = (node?: Element, _params?: unknown, _options?: unknown): TransitionConfig => {
  if (node) outroHooks.get(node)?.();
  return headerTransition("popup", false);
};

/** Why the popover was asked to close. Call sites that treat every reason
 *  alike can ignore it; those that restore focus only for Escape cannot. */
export type DismissReason = "pointer" | "contextmenu" | "escape" | "scroll" | "resize" | "hidden";

/**
 * Marks the root of a page that is hidden, not unmounted, while another one shows (`App.svelte`).
 * A popover moved to `<body>` is not hidden with it: it would stand over the other page and act on the
 * hidden one, so it closes with reason `"hidden"`. Whoever switches the page need not know of it.
 */
export const POPOVER_PAGE = "data-popover-page";

export type PopoverAnchor =
  /** A point in viewport coordinates — a right-click, or a keyboard menu key. */
  | { kind: "point"; x: number; y: number }
  /**
   * A trigger element. The panel opens `gap` pixels below it — or above it,
   * for a trigger in the status bar, where "below" is off the bottom of the
   * window. `place` is a preference, not a promise: when that side cannot
   * hold the panel and the other side can, the panel flips rather than being
   * clamped back over the trigger that opened it.
   *
   * `align` picks which trigger edge the panel lines up with: `"start"`
   * (default) is flush with its left edge, `"end"` with its right edge — the
   * spelling for a trigger at the right of a narrow pane, whose panel would
   * otherwise open across the neighbouring pane.
   */
  | {
      kind: "element";
      element: HTMLElement | null | undefined;
      gap?: number;
      place?: "below" | "above";
      align?: "start" | "end";
    };

export interface PopoverDismissOptions {
  /**
   * Selector for everything that counts as INSIDE, trigger included. Omitted,
   * the node's own subtree is inside and nothing else is.
   */
  inside?: string;
  /**
   * Which outside pointer event dismisses, and — not incidentally — on which
   * phase. `"pointerdown"` listens on capture, so dismissal cannot be
   * suppressed by a `stopPropagation` further down. `"click"` listens on
   * bubble, which is what the two context menus that stop propagation on
   * their own container rely on to keep themselves open while a row runs.
   * The phase is not separately configurable because no site wants the other
   * combination, and the ones that rely on bubbling would silently lose a
   * behaviour if it flipped.
   */
  pointer?: "pointerdown" | "click" | "none";
  /** A right-click outside dismisses, rather than stacking a second menu. */
  contextmenu?: boolean;
  /**
   * A scroll that can move the anchor dismisses: the anchor has moved out
   * from under the panel. For an element anchor that is a scroll of the
   * document or of a scroller holding the anchor; a scroller elsewhere (the
   * dock's tab strip bringing a tab into view while the header pill's menu is
   * open) cannot move it and leaves the panel alone. A point anchor, a
   * missing or detached anchor element, or a target that is not a node
   * cannot be judged, so any outside scroll dismisses them. Registered on the
   * capture phase because scroll does not bubble — a bubble listener on
   * `window` never sees an inner scroller move at all.
   */
  scroll?: boolean;
  /** A resize dismisses: the clamped position now points at nothing useful. */
  resize?: boolean;
  /**
   * Escape. `"capture"` also stops propagation, so one Escape dismisses one
   * thing when the panel sits inside another surface that closes on Escape.
   * `"none"` leaves the key to a handler the popover already has.
   */
  escape?: "capture" | "bubble" | "none";
}

export interface PopoverMenuKeyboardOptions {
  /**
   * Move initial focus into the menu on open (first enabled item, or the menu
   * container as fallback when all items are disabled). Defaults to `true`.
   */
  focusOnOpen?: boolean;
  /**
   * Opener element (or getter returning it) to restore focus to via
   * `restoreFocusTo` when `Escape` dismisses the menu. Optional: call sites
   * that already restore focus in `onDismiss` can omit this.
   */
  restoreFocusTo?: HTMLElement | null | (() => HTMLElement | null | undefined);
  /**
   * Optional callback invoked on `Escape` after `onDismiss("escape")` — for
   * surfaces whose focus target is not a plain DOM element (e.g. an xterm
   * instance).
   */
  onEscape?: () => void;
}

export interface PopoverDialogKeyboardOptions {
  /**
   * What focus lands on when the panel opens. Omitted, or answering nothing,
   * it is the first thing in the panel that takes focus.
   */
  initialFocus?: (panel: HTMLElement) => HTMLElement | null | undefined;
}

export interface PopoverOptions {
  /**
   * Where to put the panel. Omitted, the action positions nothing and does
   * dismissal only — which is the whole contract for a panel CSS already
   * places (an `absolute` dropdown under its trigger, a fixed corner panel).
   */
  anchor?: PopoverAnchor;
  /**
   * Fallback size, used only while the node reports no layout box. The node
   * is in the document by the time the action runs, so a measured size is
   * almost always available and always wins; this is what keeps a panel from
   * clamping against a zero-sized rect in a renderer-less environment.
   */
  estimate?: { width: number; height: number };
  /** Keep-out margin from every viewport edge. */
  inset?: number;
  dismiss?: PopoverDismissOptions;
  /**
   * Opt-in WAI-ARIA menu keyboard mode for `role="menu"` popovers. When
   * enabled, the popover owns `ArrowDown`, `ArrowUp`, `Home`, `End`, and
   * `Escape` navigation across live enabled `menuitem` and `menuitemradio`
   * descendants, skips interactive form controls (`SELECT`, `INPUT`,
   * `TEXTAREA`, content-editable), moves initial focus on open, and restores
   * focus on `Escape`.
   */
  menuKeyboard?: boolean | PopoverMenuKeyboardOptions;
  /**
   * Opt-in keyboard mode for `role="dialog"` popovers. A panel moved to
   * `<body>` sits at the end of the tab order, so without this focus stays on
   * its trigger and Tab goes through the rest of the page before reaching it.
   * Focus moves in on open, and `Tab` / `Shift+Tab` go round inside the panel.
   * Focus is not put back here; see `restoreFocusTo`.
   */
  dialogKeyboard?: boolean | PopoverDialogKeyboardOptions;
  onDismiss?: (reason: DismissReason) => void;
  /**
   * Re-measure and re-place when this value changes. Position already
   * follows the anchor; this is for content that changes the panel's *size*
   * without moving it — a submenu page, a filtered list, a menu whose
   * conditional items changed under a background refresh.
   */
  revision?: unknown;
}

const MENU_ITEM_SELECTOR =
  '[role="menuitem"]:not(:disabled):not([aria-disabled="true"]), [role="menuitemradio"]:not(:disabled):not([aria-disabled="true"])';

/**
 * Interactive form controls own their own arrow / Home / End keys (for example,
 * a native `<select>` embedded inside a menu). Duck-typed so it runs in plain
 * Node unit tests without a browser DOM.
 */
function isInteractiveFormControl(target: unknown): boolean {
  if (!isNodeLike(target)) return false;
  const el = target as { tagName?: string; isContentEditable?: boolean };
  if (el.isContentEditable === true) return true;
  const tag = el.tagName?.toUpperCase();
  return tag === "SELECT" || tag === "INPUT" || tag === "TEXTAREA";
}

/** One question per mounted popover: would it close on Escape now? */
const escapeTakers = new Set<() => boolean>();

/**
 * Whether an open popover closes on the Escape being pressed. A surface that
 * listens on `window` too must ask, and leave the key alone: it was mounted
 * first, so it hears the key before a popover on the bubble phase does.
 */
export function popoverTakesEscape(): boolean {
  for (const takes of escapeTakers) if (takes()) return true;
  return false;
}

type ListenerKind = "pointer" | "contextmenu" | "scroll" | "resize" | "escape";

/**
 * Duck-typed, like `dismiss.ts`'s `closest` probe and for the same reason:
 * this module is imported and unit-tested in plain Node, where `Node` is not
 * a global and a bare `target instanceof Node` is a ReferenceError rather
 * than a false.
 */
function isNodeLike(value: unknown): value is Node {
  return typeof value === "object" && value !== null && "nodeType" in value;
}

/** One window listener: event name, handler, capture phase. */
type Registration = [type: string, handler: EventListener, capture: boolean];

/**
 * Hand focus back to the element that opened a popover, on the next task.
 *
 * Deferred because the popover node is still in the document while the
 * handler runs; focusing synchronously can land on a node that is about to
 * be removed, which drops focus to `<body>`. Re-checked on the way in *and*
 * again when the timer fires: a background refresh can delete the row whose
 * kebab opened the menu in between.
 */
export function restoreFocusTo(element: HTMLElement | null | undefined): void {
  if (typeof window === "undefined" || !element?.isConnected) return;
  window.setTimeout(() => {
    if (element.isConnected) element.focus();
  }, 0);
}

/**
 * Svelte action for the popover node.
 *
 * Positions it against its anchor (when it has one), registers exactly the
 * dismissal listeners it asks for, and tears every one of them down when the
 * node leaves — which, for a node inside `{#if open}`, is the moment it
 * closes.
 */
export function popover(node: HTMLElement, options: PopoverOptions = {}) {
  if (typeof window === "undefined") {
    // SSR / bare Node: nothing to measure and no window to listen on.
    return { update(_next: PopoverOptions) {}, destroy() {} };
  }

  let config = options;
  let destroyed = false;
  let exiting = false;
  let focusTimer: number | null = null;
  let didFocusInitial = false;
  const active = new Map<ListenerKind, () => void>();

  const cancelFocusTimer = () => {
    if (focusTimer !== null) {
      if (typeof window.clearTimeout === "function") window.clearTimeout(focusTimer);
      focusTimer = null;
    }
  };

  const onOutroStart = () => {
    exiting = true;
    cancelFocusTimer();
  };

  const onIntroStart = () => {
    exiting = false;
  };

  /**
   * Still on its way out. A panel reopened during its exit keeps this node, and
   * for an `out:`-only transition Svelte says so with no event: it aborts the
   * outro and restores the `inert` it had set, and `introstart` never fires.
   * So `inert` is what tells a cancelled exit from one in progress. Trusting
   * the flag alone left the reopened panel deaf to Escape and outside clicks.
   */
  const isExiting = (): boolean => {
    if (exiting && node.inert === false) exiting = false;
    return exiting;
  };

  const isInactive = () => destroyed || isExiting() || node.isConnected === false;

  const fire = (reason: DismissReason) => config.onDismiss?.(reason);

  const menuKeyboardOptions = (): PopoverMenuKeyboardOptions | null => {
    if (!config.menuKeyboard) return null;
    return config.menuKeyboard === true ? {} : config.menuKeyboard;
  };

  /**
   * Query live enabled menu items on demand rather than caching on mount so
   * items added, removed, or toggled disabled by a background refresh stay
   * accurate.
   */
  const enabledMenuItems = (): HTMLElement[] => {
    if (typeof node.querySelectorAll !== "function") return [];
    return Array.from(node.querySelectorAll<HTMLElement>(MENU_ITEM_SELECTOR));
  };

  /** What a dialog panel gives focus to first; null leaves it to the panel itself. */
  const dialogFocusTarget = (): HTMLElement | null => {
    const preferred =
      typeof config.dialogKeyboard === "object" ? config.dialogKeyboard.initialFocus?.(node) : null;
    return preferred ?? enumerateFocusables<HTMLElement>(node)[0] ?? null;
  };

  const focusIsInside = (): boolean => {
    const activeEl = typeof document === "undefined" ? null : (document.activeElement as unknown);
    return isNodeLike(activeEl) && node.contains(activeEl);
  };

  const scheduleInitialFocus = () => {
    const mk = menuKeyboardOptions();
    const movesFocus = mk ? mk.focusOnOpen !== false : Boolean(config.dialogKeyboard);
    if (!movesFocus || didFocusInitial) return;
    didFocusInitial = true;
    focusTimer = window.setTimeout(() => {
      focusTimer = null;
      if (isInactive()) return;
      if (!mk && focusIsInside()) return;
      const first = mk ? enabledMenuItems()[0] : dialogFocusTarget();
      if (first) {
        first.focus();
        return;
      }
      if (typeof node.focus === "function") {
        if (typeof node.hasAttribute === "function" && !node.hasAttribute("tabindex")) {
          node.tabIndex = -1;
        }
        node.focus();
      }
    }, 0);
  };

  /**
   * A text field inside the panel has focus. Scroll and resize are passive:
   * nothing the reader did, and a menu they are typing into is not one they
   * are leaving. Closing it on one took the field and the typed text with it.
   * Pointer, context menu and Escape are the reader's own act and still close.
   * Duck-typed like the rest of this file, so it runs where `document` is a stub.
   */
  const isTyping = (): boolean => {
    const active = typeof document === "undefined" ? null : (document.activeElement as unknown);
    if (!isNodeLike(active) || !node.contains(active)) return false;
    const field = active as { tagName?: string; type?: string; isContentEditable?: boolean };
    if (field.isContentEditable === true || field.tagName === "TEXTAREA") return true;
    return field.tagName === "INPUT" && !/^(checkbox|radio|button|submit|reset|image|file|range|color)$/i.test(field.type ?? "text");
  };

  /**
   * Inside by the site's own selector when it named one — that is how a
   * trigger outside the panel's subtree still counts as inside — and by
   * plain containment otherwise.
   */
  const isInside = (target: unknown): boolean => {
    const inside = config.dismiss?.inside;
    if (inside) return !shouldDismissOverlay(target, inside);
    return isNodeLike(target) && node.contains(target);
  };

  const onPointer = (event: Event) => {
    if (isInactive()) return;
    if (!isInside(event.target)) fire("pointer");
  };

  const onContext = (event: Event) => {
    if (isInactive()) return;
    if (!isInside(event.target)) fire("contextmenu");
  };

  /**
   * Judged by containment alone, never by the `inside` selector: a scroll
   * inside the panel is the reader reading the list, not leaving it. Sites
   * whose selector also covers the trigger would otherwise treat scrolling
   * the page-behind as inside and never dismiss.
   */
  const onScroll = (event: Event) => {
    if (isInactive()) return;
    if (isNodeLike(event.target) && node.contains(event.target)) return;
    if (isTyping()) return;
    if (!scrollCanMoveAnchor(event.target)) return;
    fire("scroll");
  };

  /**
   * Whether a scroll of `target` can carry the anchor away. Read at event
   * time, since an update can swap the anchor. Only an element anchor that is
   * still in the document can be ruled out, and only by a scroller (a node)
   * that does not contain it; everything else answers yes, which keeps the
   * old close-on-any-outside-scroll rule wherever this cannot tell.
   */
  const scrollCanMoveAnchor = (target: EventTarget | null): boolean => {
    const anchor = config.anchor;
    if (anchor?.kind !== "element" || !anchor.element) return true;
    if (anchor.element.isConnected === false) return true;
    if (!isNodeLike(target) || typeof target.contains !== "function") return true;
    return target.contains(anchor.element);
  };

  const onResize = () => {
    if (isInactive()) return;
    if (isTyping()) return;
    fire("resize");
  };

  const keyPhase = (): "capture" | "bubble" | "none" => {
    const configured = config.dismiss?.escape;
    if (configured && configured !== "none") return configured;
    return config.menuKeyboard || config.dialogKeyboard ? "capture" : "none";
  };

  const onKey = (event: KeyboardEvent) => {
    if (isInactive()) return;
    const mk = menuKeyboardOptions();
    const capture = keyPhase() === "capture";

    if (event.key === "Escape") {
      event.preventDefault();
      if (capture) event.stopPropagation();
      fire("escape");
      if (mk) {
        if (mk.restoreFocusTo !== undefined) {
          const opener =
            typeof mk.restoreFocusTo === "function" ? mk.restoreFocusTo() : mk.restoreFocusTo;
          restoreFocusTo(opener);
        }
        mk.onEscape?.();
      }
      return;
    }

    if (event.altKey || event.ctrlKey || event.metaKey) return;
    if (!mk) {
      if (!config.dialogKeyboard || event.key !== "Tab") return;
      // From the page itself too: a button that went disabled under focus drops it there.
      const fromPage = typeof document !== "undefined" && event.target === document.body;
      if (!fromPage && !(isNodeLike(event.target) && node.contains(event.target))) return;
      event.preventDefault();
      if (capture) event.stopPropagation();
      cycleFocus(node, !event.shiftKey);
      return;
    }
    if (
      event.key !== "ArrowDown" &&
      event.key !== "ArrowUp" &&
      event.key !== "Home" &&
      event.key !== "End"
    ) {
      return;
    }
    if (isInteractiveFormControl(event.target)) return;

    const items = enabledMenuItems();
    if (items.length === 0) return;

    const activeEl = typeof document === "undefined" ? null : (document.activeElement as unknown);
    const currentIndex = items.findIndex(
      (item) =>
        item === activeEl ||
        (isNodeLike(activeEl) && typeof item.contains === "function" && item.contains(activeEl)),
    );

    let nextIndex: number;
    if (event.key === "ArrowDown") {
      nextIndex = currentIndex < 0 ? 0 : (currentIndex + 1) % items.length;
    } else if (event.key === "ArrowUp") {
      nextIndex = currentIndex < 0 ? items.length - 1 : (currentIndex - 1 + items.length) % items.length;
    } else if (event.key === "Home") {
      nextIndex = 0;
    } else {
      nextIndex = items.length - 1;
    }

    event.preventDefault();
    if (capture) event.stopPropagation();
    items[nextIndex]?.focus();
  };

  const place = () => {
    const anchor = config.anchor;
    if (!anchor) return;
    const inset = config.inset ?? 0;
    // Measured wins; the estimate only covers a node with no layout box.
    const width = node.offsetWidth || config.estimate?.width || 0;
    const height = node.offsetHeight || config.estimate?.height || 0;

    let x: number;
    let y: number;
    if (anchor.kind === "point") {
      x = anchor.x;
      y = anchor.y;
    } else {
      if (!anchor.element) return;
      const rect = anchor.element.getBoundingClientRect();
      const gap = anchor.gap ?? 0;
      // A rect missing its right edge (a renderer-less test double) keeps the
      // start alignment rather than handing the clamp a NaN.
      x =
        anchor.align === "end" && Number.isFinite(rect.right) ? rect.right - width : rect.left;
      // "above" is expressed as a top, not a bottom, so one clamp covers both
      // placements. With a measured height the panel still grows upward as
      // its content grows — and, unlike a raw `bottom:`, it cannot grow off
      // the top of the window.
      const below = rect.bottom + gap;
      const above = rect.top - gap - height;
      // NaN compares false, so a rect missing an edge never "fits" on that
      // side and never causes a flip toward it.
      const fitsBelow = below + height <= window.innerHeight - inset;
      const fitsAbove = above >= inset;
      // Flip only to a side that holds the panel whole. When neither does,
      // the asked-for side stands and the clamp below keeps it on screen.
      const useAbove = anchor.place === "above" ? fitsAbove || !fitsBelow : !fitsBelow && fitsAbove;
      y = useAbove ? above : below;
    }

    const clamped = clampMenuPosition(
      x,
      y,
      width,
      height,
      window.innerWidth - inset,
      window.innerHeight - inset,
    );
    node.style.left = `${Math.max(inset, clamped.left)}px`;
    node.style.top = `${Math.max(inset, clamped.top)}px`;
  };

  const wanted = (): Partial<Record<ListenerKind, Registration>> => {
    const dismiss = config.dismiss ?? {};
    const pointer = dismiss.pointer ?? "pointerdown";
    const escape = keyPhase();
    const registrations: Partial<Record<ListenerKind, Registration>> = {};
    if (pointer !== "none") {
      registrations.pointer = [pointer, onPointer, pointer === "pointerdown"];
    }
    if (dismiss.contextmenu) registrations.contextmenu = ["contextmenu", onContext, false];
    if (dismiss.scroll) registrations.scroll = ["scroll", onScroll, true];
    if (dismiss.resize) registrations.resize = ["resize", onResize, false];
    if (escape !== "none") {
      registrations.escape = ["keydown", onKey as EventListener, escape === "capture"];
    }
    return registrations;
  };

  /**
   * Bring the registered set in line with the options. Re-registering a kind
   * whose phase or event name changed is what keeps `update` honest — a
   * listener left on the wrong phase is the failure this module exists to
   * make impossible.
   */
  let signature = "";
  const syncListeners = () => {
    const registrations = wanted();
    const next = JSON.stringify(
      (Object.keys(registrations) as ListenerKind[]).map((kind) => {
        const [type, , capture] = registrations[kind]!;
        return [kind, type, capture];
      }),
    );
    if (next === signature) return;
    signature = next;
    for (const remove of active.values()) remove();
    active.clear();
    for (const [kind, registration] of Object.entries(registrations)) {
      const [type, handler, capture] = registration;
      window.addEventListener(type, handler, capture);
      active.set(kind as ListenerKind, () =>
        window.removeEventListener(type, handler, capture),
      );
    }
  };

  // One that is leaving no longer answers, so it must not hold the key either.
  const takesEscape = () => !isInactive() && keyPhase() !== "none";
  escapeTakers.add(takesEscape);
  outroHooks.set(node, onOutroStart);
  if (typeof node.addEventListener === "function") {
    node.addEventListener("outrostart", onOutroStart);
    node.addEventListener("introstart", onIntroStart);
  }
  syncListeners();
  place();
  scheduleInitialFocus();

  // Svelte 5 calls action `update()` before inner conditional blocks settle layout,
  // and live-updating popovers can also change box size between ticks. Observe
  // the panel's layout box so upward/clamped placement re-anchors after layout.
  let rafId = 0;
  const schedulePlace = () => {
    if (rafId || typeof window.requestAnimationFrame !== "function") return;
    rafId = window.requestAnimationFrame(() => {
      rafId = 0;
      place();
    });
  };
  let prevW = node.offsetWidth;
  let prevH = node.offsetHeight;
  let resizeObserver: ResizeObserver | null = null;
  if (typeof ResizeObserver !== "undefined") {
    resizeObserver = new ResizeObserver(() => {
      if (!config.anchor) return;
      const nextW = node.offsetWidth;
      const nextH = node.offsetHeight;
      if (nextW === prevW && nextH === prevH) return;
      prevW = nextW;
      prevH = nextH;
      place();
    });
    resizeObserver.observe(node);
  }

  // A page that is hidden loses its box, which an observer reports. One that had none at the start it does
  // not report in WebKit, so a popover that opened for a page already hidden is looked at once in the next frame.
  const page = renderedIn(node)?.closest(`[${POPOVER_PAGE}]`) ?? null;
  let pageObserver: ResizeObserver | null = null;
  let pageFrame = 0;
  if (page) {
    const look = () => {
      if (!isInactive() && page.getClientRects().length === 0) fire("hidden");
    };
    if (typeof ResizeObserver !== "undefined") {
      pageObserver = new ResizeObserver(look);
      pageObserver.observe(page);
    }
    if (typeof window.requestAnimationFrame === "function") pageFrame = window.requestAnimationFrame(look);
  }

  return {
    update(next: PopoverOptions) {
      config = next;
      syncListeners();
      place();
      schedulePlace();
      scheduleInitialFocus();
    },
    destroy() {
      destroyed = true;
      outroHooks.delete(node);
      escapeTakers.delete(takesEscape);
      if (typeof node.removeEventListener === "function") {
        node.removeEventListener("outrostart", onOutroStart);
        node.removeEventListener("introstart", onIntroStart);
      }
      cancelFocusTimer();
      if (rafId && typeof window.cancelAnimationFrame === "function") {
        window.cancelAnimationFrame(rafId);
        rafId = 0;
      }
      resizeObserver?.disconnect();
      resizeObserver = null;
      if (pageFrame && typeof window.cancelAnimationFrame === "function") window.cancelAnimationFrame(pageFrame);
      pageObserver?.disconnect();
      pageObserver = null;
      for (const remove of active.values()) remove();
      active.clear();
    },
  };
}
