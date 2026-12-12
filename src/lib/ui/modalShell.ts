import { on } from "svelte/events";
import { isDialogEscape } from "../keyboard/dialogEscape";
import { trapFocus, type TrapFocusOptions } from "./focusTrap";

export type ModalCloseReason = "escape" | "scrim";

export interface ModalShellOptions extends TrapFocusOptions {
  /** Invoked when Escape or a valid scrim click requests dismissal. */
  onClose?: () => void;
  /**
   * Whether Escape and scrim clicks may dismiss the modal. Defaults to true.
   * Set to false while guarding in-flight or uncancelable work.
   */
  dismissable?: boolean;
  /**
   * Optional synchronous or async guard evaluated before `onClose`.
   * Return `false` (or resolve to `false`) to keep the modal open.
   */
  beforeClose?: (reason: ModalCloseReason) => boolean | Promise<boolean>;
  /**
   * Whether clicking the backdrop scrim dismisses the modal. Defaults to true.
   * Always protected by a pointerdown-on-scrim drag-out guard.
   */
  closeOnScrim?: boolean;
  /**
   * Stop keydown events from bubbling past the dialog card to global window
   * shortcuts (e.g. `Cmd/Ctrl+F` moving focus behind the modal). Defaults to false.
   */
  containKeys?: boolean;
  /**
   * Explicit scrim element (or getter). Pass `null` to disable scrim binding.
   * When omitted, defaults to `node.parentElement` when it carries `.gp-scrim`
   * or `[data-dialog-scrim]`.
   */
  scrim?: HTMLElement | null | (() => HTMLElement | null);
}

function resolveScrim(
  node: HTMLElement,
  scrimOption: ModalShellOptions["scrim"],
): HTMLElement | null {
  if (scrimOption === null) return null;
  if (typeof scrimOption === "function") return scrimOption();
  if (scrimOption !== undefined) return scrimOption;
  const parent = node.parentElement;
  if (!parent) return null;
  if (
    parent.hasAttribute?.("data-dialog-scrim") ||
    parent.classList?.contains("gp-scrim")
  ) {
    return parent;
  }
  return null;
}

/**
 * Svelte action: headless modal shell behavior for custom dialog layouts and
 * `Dialog.svelte`.
 *
 * Combines focus trapping (`trapFocus`), IME-safe Escape dismissal
 * (`isDialogEscape`), pointerdown-on-scrim drag-out protection so text
 * selections dragged onto the backdrop never dismiss the dialog, and an
 * optional synchronous or async `beforeClose` guard.
 */
export function modalShell(node: HTMLElement, options: ModalShellOptions = {}) {
  if (typeof document === "undefined") {
    return { update(_next: ModalShellOptions) {}, destroy() {} };
  }

  let config = options;
  let destroyed = false;
  let closing = false;
  let pressedOnScrim = false;
  let boundScrim: HTMLElement | null = null;

  const trap = trapFocus(node, {
    autofocus: config.autofocus,
    initial: config.initial,
  });

  function isDismissable(): boolean {
    return config.dismissable ?? true;
  }

  function attemptClose(reason: ModalCloseReason): void {
    if (destroyed || closing || !isDismissable()) return;
    const guard = config.beforeClose;
    if (!guard) {
      config.onClose?.();
      return;
    }

    const decision = guard(reason);
    if (typeof decision === "boolean") {
      if (decision && !destroyed && isDismissable()) {
        config.onClose?.();
      }
      return;
    }

    closing = true;
    void decision.then(
      (allowed) => {
        closing = false;
        if (allowed && !destroyed && isDismissable()) {
          config.onClose?.();
        }
      },
      () => {
        closing = false;
      },
    );
  }

  function onKeyDown(event: KeyboardEvent) {
    if (config.containKeys) {
      event.stopPropagation();
    }
    if (event.defaultPrevented) return;
    if (!isDismissable() || !isDialogEscape(event)) return;
    event.preventDefault();
    event.stopPropagation();
    attemptClose("escape");
  }

  // A press that starts inside the card and ends on the scrim (a text
  // selection dragged past the edge) is not a click on the scrim.
  function onScrimPointerDown(event: PointerEvent) {
    pressedOnScrim = event.target === event.currentTarget;
  }

  function onScrimClick(event: MouseEvent) {
    const hit = pressedOnScrim && event.target === event.currentTarget;
    pressedOnScrim = false;
    if (hit) attemptClose("scrim");
  }

  function unbindScrim() {
    if (!boundScrim) return;
    boundScrim.removeEventListener("pointerdown", onScrimPointerDown);
    boundScrim.removeEventListener("click", onScrimClick);
    boundScrim = null;
    pressedOnScrim = false;
  }

  function syncScrim() {
    const target =
      config.closeOnScrim === false ? null : resolveScrim(node, config.scrim);
    if (target === boundScrim) return;
    unbindScrim();
    if (!target) return;
    boundScrim = target;
    boundScrim.addEventListener("pointerdown", onScrimPointerDown);
    boundScrim.addEventListener("click", onScrimClick);
  }

  // Use Svelte's ordering-preserving `on()` helper so delegated `onkeydown`
  // handlers on child elements (e.g. search-clear Escape, shortcut chord
  // capture) run before the modal shell's card-level Escape dismissal.
  const offKeyDown = on(node, "keydown", onKeyDown);
  syncScrim();

  return {
    update(next: ModalShellOptions = {}) {
      config = next;
      trap.update({ autofocus: config.autofocus, initial: config.initial });
      syncScrim();
    },
    destroy() {
      destroyed = true;
      offKeyDown();
      unbindScrim();
      trap.destroy();
    },
  };
}
