import { guardedDismiss } from "../components/modalGuard";
import { isDialogEscape } from "../keyboard/dialogEscape";

export interface ModalDialogOptions {
  /** Called when the modal is dismissed by Escape or a scrim click. */
  onClose?: () => void;
  /**
   * When true, Escape and scrim clicks are ignored (routed through
   * `guardedDismiss` so in-flight operations cannot be torn down).
   */
  busy?: boolean;
  /**
   * Optional synchronous or asynchronous guard evaluated before `onClose`.
   * Return `false` (or resolve to `false`) to keep the modal open.
   */
  canClose?: () => boolean | Promise<boolean>;
  /**
   * Whether clicking the scrim (`node` itself) dismisses the modal.
   * Defaults to `true`. Set to `false` on floating dialogs without a scrim.
   */
  dismissOnScrim?: boolean;
  /**
   * Optional hook invoked on `keydown` before Escape handling. Return `true`
   * to indicate the event was handled and skip default Escape dismissal.
   */
  beforeKeydown?: (event: KeyboardEvent) => boolean | void;
  /**
   * When true, calls `event.stopPropagation()` on every `keydown` reaching
   * `node` so background shortcuts do not fire behind the modal.
   */
  stopPropagation?: boolean;
}

/**
 * Shared Svelte action for modal dialogs and sheets.
 *
 * Centralizes three behaviors that hand-rolled modals routinely drift on:
 *   1. IME-safe Escape dismissal via `isDialogEscape`, so pressing Escape to
 *      cancel a CJK composition never tears down the dialog.
 *   2. Pointer-safe scrim dismissal: a press that starts inside the card and
 *      ends on the scrim (dragging a text selection past the edge) is ignored.
 *   3. Busy / confirmation gating via `guardedDismiss` and optional `canClose`,
 *      plus a `beforeKeydown` hook for dialog-local shortcuts (e.g. Cmd+F).
 */
export function modalDialog(node: HTMLElement, initialOptions: ModalDialogOptions = {}) {
  let options = initialOptions;
  let pressedOnScrim = false;
  let pendingClose = false;

  function dismiss() {
    if (options.busy) {
      guardedDismiss(true, options.onClose);
      return;
    }
    if (!options.canClose) {
      guardedDismiss(false, options.onClose);
      return;
    }
    if (pendingClose) return;
    const verdict = options.canClose();
    if (typeof verdict === "boolean") {
      if (verdict) guardedDismiss(Boolean(options.busy), options.onClose);
      return;
    }
    pendingClose = true;
    void verdict.then(
      (allowed) => {
        pendingClose = false;
        if (allowed) guardedDismiss(Boolean(options.busy), options.onClose);
      },
      () => {
        pendingClose = false;
      },
    );
  }

  function onKeydown(event: KeyboardEvent) {
    if (options.stopPropagation) {
      event.stopPropagation();
    }
    if (options.beforeKeydown?.(event) === true) {
      return;
    }
    if (!isDialogEscape(event)) return;
    event.preventDefault();
    event.stopPropagation();
    dismiss();
  }

  function onPointerDown(event: PointerEvent) {
    if (options.dismissOnScrim === false) {
      pressedOnScrim = false;
      return;
    }
    pressedOnScrim = event.target === node;
  }

  function onClick(event: MouseEvent) {
    if (options.dismissOnScrim === false) {
      pressedOnScrim = false;
      return;
    }
    const hit = pressedOnScrim && event.target === node;
    pressedOnScrim = false;
    if (hit) dismiss();
  }

  node.addEventListener("keydown", onKeydown);
  node.addEventListener("pointerdown", onPointerDown);
  node.addEventListener("click", onClick);

  return {
    update(next: ModalDialogOptions = {}) {
      options = next;
    },
    destroy() {
      node.removeEventListener("keydown", onKeydown);
      node.removeEventListener("pointerdown", onPointerDown);
      node.removeEventListener("click", onClick);
    },
  };
}
