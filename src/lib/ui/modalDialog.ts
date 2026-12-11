/**
 * Svelte action for native `<dialog>` modals opened in the browser top layer
 * via `showModal()` and closed via `close()`.
 *
 * Why an action rather than raw `open` attributes:
 * - Only `showModal()` promotes `<dialog>` to the browser top layer and marks
 *   background content inert (WCAG 2.1.1 / 2.1.2 / 2.4.3).
 * - Always calling `event.preventDefault()` on the native `cancel` event lets
 *   the host enforce `dismissable={false}` and IME composition guards, AND
 *   keeps the `<dialog>` in the top layer while Svelte plays its `out:`
 *   transitions. `close()` then runs in `destroy()` once the outro finishes.
 */

export interface NativeModalDialogOptions {
  /** When false, native `cancel` (Escape) is blocked so in-flight work is guarded. */
  dismissable?: boolean;
  /** Called when the user triggers native `cancel` and dismissal is permitted. */
  onCancel?: () => void;
  /** Preferred element to focus immediately after `showModal()` makes the dialog visible. */
  initialFocus?: () => HTMLElement | null;
  /** Explicit element to restore focus to after `close()` lifts top-layer inertness. */
  returnFocus?: HTMLElement | null;
}

export function nativeModalDialog(
  node: HTMLDialogElement,
  options: NativeModalDialogOptions = {},
) {
  let config = options;
  let composing = false;
  const previous =
    typeof document !== "undefined" &&
    typeof HTMLElement !== "undefined" &&
    document.activeElement instanceof HTMLElement
      ? document.activeElement
      : null;

  const onCompositionStart = () => {
    composing = true;
  };
  const onCompositionEnd = () => {
    composing = false;
  };

  const onCancel = (event: Event) => {
    // Always prevent the browser from immediately closing the dialog:
    // 1) non-dismissable dialogs and active IME compositions must stay open;
    // 2) dismissable dialogs close through Svelte state so outro transitions
    //    finish before `destroy()` calls `node.close()`.
    event.preventDefault();
    if (composing) return;
    if (config.dismissable === false) return;
    config.onCancel?.();
  };

  node.addEventListener("compositionstart", onCompositionStart);
  node.addEventListener("compositionend", onCompositionEnd);
  node.addEventListener("cancel", onCancel);

  if (typeof node.showModal === "function" && !node.open) {
    try {
      node.showModal();
    } catch {
      // Node may be disconnected in synthetic test environments.
    }
  }

  const preferred = config.initialFocus?.() ?? null;
  if (preferred && typeof preferred.focus === "function") {
    preferred.focus();
  }

  return {
    update(next: NativeModalDialogOptions) {
      config = next;
    },
    destroy() {
      node.removeEventListener("compositionstart", onCompositionStart);
      node.removeEventListener("compositionend", onCompositionEnd);
      node.removeEventListener("cancel", onCancel);
      if (node.open && typeof node.close === "function") {
        try {
          node.close();
        } catch {
          // Ignore if already closed or disconnected.
        }
      }
      const target = config.returnFocus ?? previous;
      if (
        target?.isConnected &&
        typeof document !== "undefined" &&
        (!document.activeElement ||
          document.activeElement === document.body ||
          node.contains?.(document.activeElement))
      ) {
        target.focus();
      }
    },
  };
}
