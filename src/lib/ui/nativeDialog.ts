import { enumerateFocusables } from "./focusTrap";

export interface NativeDialogOptions {
  /**
   * When false, Escape (`cancel` event) and backdrop clicks are prevented.
   * Defaults to true.
   */
  dismissable?: boolean;
  /** Called when the user dismisses the dialog via Escape (`cancel`) or backdrop click. */
  onDismiss?: () => void;
  /** Whether clicking the `::backdrop` dismisses the dialog. Defaults to true. */
  dismissOnBackdrop?: boolean;
  /** Whether to move initial focus after `showModal()`. Defaults to true. */
  autofocus?: boolean;
  /** Preferred element to focus on open (after `showModal()`). */
  initialFocus?: () => HTMLElement | null;
  /**
   * When true (default), opens as a modal via `showModal()` (top-layer + native inertness).
   * When false, opens non-modally via `show()` (e.g., live interactive tour coach).
   */
  modal?: boolean;
  /** Whether to restore focus to the previously focused element on destroy. Defaults to true. */
  restoreFocus?: boolean;
}

function isHtmlElement(value: unknown): value is HTMLElement {
  return typeof HTMLElement !== "undefined" && value instanceof HTMLElement;
}

/**
 * Determine whether a pointer/mouse event on a `<dialog>` landed on its
 * `::backdrop` rather than inside the dialog box. When a layout rect is
 * available (browser), coordinates outside the dialog's border box confirm a
 * backdrop hit even if the dialog has inner padding; in renderer-less Node
 * doubles (zero-sized rect), `event.target === node` suffices.
 */
export function isBackdropHit(
  node: Pick<HTMLElement, "getBoundingClientRect">,
  event: { target: EventTarget | null; clientX?: number; clientY?: number },
): boolean {
  if (event.target !== (node as unknown)) return false;
  if (typeof node.getBoundingClientRect !== "function") return true;
  const rect = node.getBoundingClientRect();
  if (!rect || (rect.width === 0 && rect.height === 0)) return true;
  const x = event.clientX ?? 0;
  const y = event.clientY ?? 0;
  if (x === 0 && y === 0) return true;
  return x < rect.left || x > rect.right || y < rect.top || y > rect.bottom;
}

/**
 * Svelte action: promote a native `<dialog>` element into the browser's top
 * layer via `showModal()` (or `show()` when `modal: false`).
 *
 * Delegates focus containment, background inertness, and Escape (`cancel`)
 * dismissal to the browser while preserving preferred initial focus, backdrop
 * click-to-dismiss (guarded against drag-out selections), and focus
 * restoration to the opener on teardown.
 */
export function nativeDialog(node: HTMLDialogElement, options: NativeDialogOptions = {}) {
  if (typeof document === "undefined") {
    return { update(_next: NativeDialogOptions) {}, destroy() {} };
  }

  const previous = isHtmlElement(document.activeElement) ? document.activeElement : null;
  let config = options;
  let currentModal = config.modal !== false;

  const openDialog = (modal: boolean) => {
    if (node.open) return;
    if (modal) {
      if (typeof node.showModal === "function") node.showModal();
    } else if (typeof node.show === "function") {
      node.show();
    }
  };

  const closeDialog = () => {
    if (node.open && typeof node.close === "function") {
      node.close();
    }
  };

  const placeInitialFocus = () => {
    if (config.autofocus === false) return;
    const preferred = config.initialFocus?.() ?? null;
    if (isHtmlElement(preferred)) {
      preferred.focus();
      return;
    }
    if (typeof node.contains === "function" && node.contains(document.activeElement)) {
      return;
    }
    const first = enumerateFocusables(node).find((el): el is HTMLElement => isHtmlElement(el));
    if (first) first.focus();
    else if (typeof node.hasAttribute === "function" && node.hasAttribute("tabindex")) {
      node.focus();
    }
  };

  const onCancel = (event: Event) => {
    // Always prevent native uncoordinated close so Svelte owns the open state.
    event.preventDefault();
    if (config.dismissable === false) return;
    config.onDismiss?.();
  };

  let pressedOnBackdrop = false;
  const onPointerDown = (event: PointerEvent) => {
    pressedOnBackdrop = isBackdropHit(node, event);
  };
  const onClick = (event: MouseEvent) => {
    const hit = pressedOnBackdrop && isBackdropHit(node, event);
    pressedOnBackdrop = false;
    if (!hit) return;
    if (config.dismissable === false || config.dismissOnBackdrop === false) return;
    config.onDismiss?.();
  };

  node.addEventListener("cancel", onCancel);
  node.addEventListener("pointerdown", onPointerDown);
  node.addEventListener("click", onClick);

  openDialog(currentModal);
  placeInitialFocus();

  return {
    update(next: NativeDialogOptions) {
      config = next;
      const nextModal = config.modal !== false;
      if (nextModal !== currentModal) {
        currentModal = nextModal;
        closeDialog();
        openDialog(currentModal);
      }
    },
    destroy() {
      node.removeEventListener("cancel", onCancel);
      node.removeEventListener("pointerdown", onPointerDown);
      node.removeEventListener("click", onClick);
      closeDialog();
      if (config.restoreFocus !== false && previous?.isConnected) {
        previous.focus();
      }
    },
  };
}
