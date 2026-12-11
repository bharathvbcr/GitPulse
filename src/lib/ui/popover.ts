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
 * * **Keyboard ownership.** A menu with roving focus (arrows, Home/End,
 *   type-ahead) already owns its keydown handler, and Escape is one branch of
 *   it. Those sites pass `escape: "none"` rather than have two owners fight
 *   over one key.
 */

import type { TransitionConfig } from "svelte/transition";
import { clampMenuPosition } from "../branches/menuPosition";
import { shouldDismissOverlay } from "./dismiss";
import { enumerateFocusables } from "./focusTrap";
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
export const popoverExit = (_node?: Element, _params?: unknown, _options?: unknown): TransitionConfig =>
  headerTransition("popup", false);

/** Why the popover was asked to close. Call sites that treat every reason
 *  alike can ignore it; those that restore focus only for Escape cannot. */
export type DismissReason = "pointer" | "contextmenu" | "escape" | "scroll" | "resize";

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
   * An outside scroll dismisses: the anchor has moved out from under the
   * panel. Registered on the capture phase because scroll does not bubble —
   * a bubble listener on `window` never sees an inner scroller move at all.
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

export interface NativePopoverOptions {
  /**
   * Native HTML `popover` attribute mode. Defaults to `"auto"` for top-layer
   * stacking with browser light-dismiss and Escape handling. Use `"manual"`
   * for guarded dialogs that may refuse dismissal (e.g. while busy).
   */
  mode?: "auto" | "manual";
  /**
   * Move initial focus inside the dialog when it opens (`toggle` with
   * `newState === "open"`). Defaults to `true`.
   */
  autofocus?: boolean;
  /**
   * Element to restore focus to when closed via Escape or an internal control.
   * Defaults to `anchor.element` when `anchor?.kind === "element"`.
   */
  returnFocusTo?: HTMLElement | null;
}

export interface PopoverOptions {
  /**
   * Where to put the panel. Omitted, the action positions nothing and does
   * dismissal only — which is the whole contract for a panel CSS already
   * places (an `absolute` dropdown under its trigger, a fixed corner panel).
   */
  anchor?: PopoverAnchor;
  /**
   * Promote this element into the browser top layer via the native HTML
   * Popover API (`popover="auto"` or `popover="manual"`) instead of portaling
   * it to `document.body`, preserving DOM adjacency to its trigger.
   */
  native?: boolean | "auto" | "manual" | NativePopoverOptions;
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
  onDismiss?: (reason: DismissReason) => void;
  /**
   * Re-measure and re-place when this value changes. Position already
   * follows the anchor; this is for content that changes the panel's *size*
   * without moving it — a submenu page, a filtered list, a menu whose
   * conditional items changed under a background refresh.
   */
  revision?: unknown;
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
function resolveNative(
  native: PopoverOptions["native"],
): { mode: "auto" | "manual"; autofocus: boolean; returnFocusTo?: HTMLElement | null } | null {
  if (!native) return null;
  if (native === true) return { mode: "auto", autofocus: true };
  if (native === "auto" || native === "manual") return { mode: native, autofocus: true };
  return {
    mode: native.mode ?? "auto",
    autofocus: native.autofocus ?? true,
    returnFocusTo: native.returnFocusTo,
  };
}

function isFocusableElement(value: unknown): value is HTMLElement {
  return typeof value === "object" && value !== null && typeof (value as HTMLElement).focus === "function";
}

function isPopoverOpen(node: HTMLElement): boolean {
  if (typeof node.matches !== "function") return false;
  try {
    return node.matches(":popover-open");
  } catch {
    return false;
  }
}

export function popover(node: HTMLElement, options: PopoverOptions = {}) {
  if (typeof window === "undefined") {
    // SSR / bare Node: nothing to measure and no window to listen on.
    return { update(_next: PopoverOptions) {}, destroy() {} };
  }

  let config = options;
  const active = new Map<ListenerKind, () => void>();
  let destroyed = false;
  let dismissedByOutside = false;
  let triggerPointerDown = false;
  let suppressCloseToggleUntil = 0;

  const fire = (reason: DismissReason) => {
    if (reason !== "escape") dismissedByOutside = true;
    config.onDismiss?.(reason);
  };

  const returnTarget = (): HTMLElement | null | undefined => {
    const native = resolveNative(config.native);
    if (native?.returnFocusTo !== undefined) return native.returnFocusTo;
    return config.anchor?.kind === "element" ? config.anchor.element : null;
  };

  const placeInitialFocus = () => {
    const native = resolveNative(config.native);
    if (!native?.autofocus) return;
    const activeEl = typeof document === "undefined" ? null : (document.activeElement as unknown);
    if (isNodeLike(activeEl) && node.contains(activeEl)) return;

    const autoTarget =
      typeof node.querySelector === "function" ? node.querySelector("[autofocus]") : null;
    if (isFocusableElement(autoTarget)) {
      autoTarget.focus();
      return;
    }

    if (typeof node.querySelectorAll === "function") {
      const first = enumerateFocusables(node).find(isFocusableElement);
      if (first) {
        first.focus();
        return;
      }
    }

    if (isFocusableElement(node)) {
      if (typeof node.hasAttribute === "function" && !node.hasAttribute("tabindex")) {
        node.setAttribute?.("tabindex", "-1");
      }
      node.focus();
    }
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
    if (isInside(event.target)) {
      // A pointerdown on the trigger (inside the selector, outside the popover
      // node) will cause native `popover="auto"` light-dismiss on pointerup
      // right before the trigger's `click` handler toggles `open`. Mark it so
      // the resulting `toggle` close does not close `open` early and cause the
      // trigger's `click` to immediately reopen it.
      if (resolveNative(config.native)?.mode === "auto" && !(isNodeLike(event.target) && node.contains(event.target))) {
        triggerPointerDown = true;
      }
      return;
    }
    triggerPointerDown = false;
    fire("pointer");
  };

  const onTriggerPointerUp = (event: Event) => {
    if (!triggerPointerDown) return;
    triggerPointerDown = false;
    if (isInside(event.target) && !(isNodeLike(event.target) && node.contains(event.target))) {
      suppressCloseToggleUntil = Date.now() + 60;
    }
  };

  const onToggle = (event: Event) => {
    const newState = (event as { newState?: string }).newState;
    if (newState === "open") {
      place();
      placeInitialFocus();
      return;
    }
    if (newState === "closed" && !destroyed) {
      if (suppressCloseToggleUntil > 0 && Date.now() <= suppressCloseToggleUntil) {
        suppressCloseToggleUntil = 0;
        return;
      }
      fire("pointer");
    }
  };

  const onContext = (event: Event) => {
    if (!isInside(event.target)) fire("contextmenu");
  };

  /**
   * Judged by containment alone, never by the `inside` selector: a scroll
   * inside the panel is the reader reading the list, not leaving it. Sites
   * whose selector also covers the trigger would otherwise treat scrolling
   * the page-behind as inside and never dismiss.
   */
  const onScroll = (event: Event) => {
    if (isNodeLike(event.target) && node.contains(event.target)) return;
    if (isTyping()) return;
    fire("scroll");
  };

  const onResize = () => {
    if (isTyping()) return;
    fire("resize");
  };

  const onKey = (event: KeyboardEvent) => {
    if (event.key !== "Escape") return;
    event.preventDefault();
    if (config.dismiss?.escape === "capture") event.stopPropagation();
    fire("escape");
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
    const escape = dismiss.escape ?? "none";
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

  const nativeCfg = resolveNative(config.native);
  let hasToggleListener = false;
  let hasPointerUpListener = false;

  if (nativeCfg) {
    if (typeof node.getAttribute === "function" && typeof node.setAttribute === "function") {
      if (node.getAttribute("popover") !== nativeCfg.mode) {
        node.setAttribute("popover", nativeCfg.mode);
      }
    } else if (typeof node.setAttribute === "function") {
      node.setAttribute("popover", nativeCfg.mode);
    }
    if (typeof node.addEventListener === "function") {
      node.addEventListener("toggle", onToggle);
      hasToggleListener = true;
    }
    if (nativeCfg.mode === "auto") {
      window.addEventListener("pointerup", onTriggerPointerUp, true);
      hasPointerUpListener = true;
    }
    if (typeof node.showPopover === "function") {
      try {
        if (!isPopoverOpen(node)) node.showPopover();
      } catch {
        // Ignore InvalidStateError if already open or disconnected in tests.
      }
    } else {
      // Fallback for engines without the Popover API: still move initial focus.
      placeInitialFocus();
    }
  }

  syncListeners();
  place();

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

  return {
    update(next: PopoverOptions) {
      config = next;
      syncListeners();
      place();
      schedulePlace();
    },
    destroy() {
      destroyed = true;
      suppressCloseToggleUntil = 0;
      if (rafId && typeof window.cancelAnimationFrame === "function") {
        window.cancelAnimationFrame(rafId);
        rafId = 0;
      }
      resizeObserver?.disconnect();
      resizeObserver = null;
      if (hasToggleListener && typeof node.removeEventListener === "function") {
        node.removeEventListener("toggle", onToggle);
      }
      if (hasPointerUpListener) {
        window.removeEventListener("pointerup", onTriggerPointerUp, true);
      }
      for (const remove of active.values()) remove();
      active.clear();

      const nativeOnDestroy = resolveNative(config.native);
      if (nativeOnDestroy) {
        const activeEl = typeof document === "undefined" ? null : (document.activeElement as unknown);
        const focusWasInside = isNodeLike(activeEl) && node.contains(activeEl);
        if (typeof node.hidePopover === "function") {
          try {
            if (typeof node.matches !== "function" || isPopoverOpen(node)) {
              node.hidePopover();
            }
          } catch {
            // Ignore InvalidStateError if already hidden or disconnected.
          }
        }
        if (focusWasInside && !dismissedByOutside) {
          restoreFocusTo(returnTarget());
        }
      }
    },
  };
}
