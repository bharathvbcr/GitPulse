/**
 * Whether background work should stop.
 *
 * `document.hidden` is the wrong signal on WKWebView: switching to another
 * app leaves `visibilityState` "visible" and only takes focus. A control in
 * this document, including the terminal, keeps `hasFocus()` true, so this
 * pause does not stop a poll while the user is typing in the shell.
 *
 * No document means the caller is not in a browser, so work still runs.
 * A missing `hasFocus` is not a blurred window. A throw, or any return other
 * than `true`, is a failed check and counts as background. A focus or blur
 * event records an override first, because `hasFocus()` can still report the
 * previous answer inside that event.
 */

export interface ForegroundDocument {
  hidden?: boolean;
  visibilityState?: string;
  hasFocus?: () => boolean;
}

/**
 * Grace window before an unfocused-but-visible window counts as background.
 * Transient OS popups, notification dismissals, and Space flickers steal focus
 * for under a second; waiting briefly avoids tearing down and re-arming every
 * active timer on a flicker. Hidden-document transitions stay immediate.
 */
export const BLUR_GRACE_MS = 1_000;

/** `null` until a focus or blur event is observed. */
let focusOverride: boolean | null = null;
let blurGraceTimer: ReturnType<typeof setTimeout> | null = null;
const pendingBlurListeners = new Set<() => void>();

function cancelBlurGrace(): void {
  if (blurGraceTimer !== null) {
    clearTimeout(blurGraceTimer);
    blurGraceTimer = null;
  }
  pendingBlurListeners.clear();
}

/** Record a focus or blur event before listeners read the document. */
export function noteForegroundFocus(focused: boolean): void {
  cancelBlurGrace();
  focusOverride = focused;
}

/** Test isolation. Production has one window, so the override lives for the page. */
export function resetForegroundFocus(): void {
  cancelBlurGrace();
  focusOverride = null;
}

/**
 * True when `doc` is hidden or the webview does not have focus.
 * A null document is not background.
 */
export function isBackgroundDocument(doc: ForegroundDocument | null | undefined): boolean {
  if (doc == null) return false;
  if (doc.hidden === true || doc.visibilityState === "hidden") return true;
  if (focusOverride !== null) return !focusOverride;
  const hasFocus = doc.hasFocus;
  if (typeof hasFocus !== "function") return false;
  try {
    return hasFocus.call(doc) !== true;
  } catch {
    return true;
  }
}

/** The live document, or false when this process has no DOM. */
export function readBackgroundDocument(): boolean {
  if (typeof document === "undefined") return false;
  return isBackgroundDocument(document);
}

/**
 * True only when `doc` is hidden — minimised or on another Space — not when
 * it merely lacks focus. The narrower question for work whose result someone
 * may still be looking at: GitPulse on a second display while the user types
 * elsewhere is unfocused but in plain view. A null document is not hidden.
 */
export function isHiddenDocument(doc: ForegroundDocument | null | undefined): boolean {
  if (doc == null) return false;
  return doc.hidden === true || doc.visibilityState === "hidden";
}

/** {@link isHiddenDocument} for the live document. */
export function readHiddenDocument(): boolean {
  if (typeof document === "undefined") return false;
  return isHiddenDocument(document);
}

/**
 * Resolves once the live document is not hidden: at once when it already is
 * shown, or when this process has no DOM; otherwise on the first
 * `visibilitychange` that shows it. Work that only matters to someone looking
 * waits here instead of spending the spawn budget on a minimised window.
 *
 * Aborting `signal` removes the listener and resolves too, so a caller that
 * gave up does not leave one registered for the life of the page; it checks
 * its own cancellation after the await.
 */
export function whenDocumentShown(signal?: AbortSignal): Promise<void> {
  if (typeof document === "undefined" || !readHiddenDocument() || signal?.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const done = () => {
      document.removeEventListener("visibilitychange", onChange);
      signal?.removeEventListener("abort", done);
      resolve();
    };
    const onChange = () => {
      if (readHiddenDocument()) return;
      done();
    };
    document.addEventListener("visibilitychange", onChange);
    signal?.addEventListener("abort", done);
  });
}

const wrappers = new WeakMap<() => void, Map<string, { target: EventTarget; wrapped: () => void }>>();

export interface ForegroundListenerOptions {
  /**
   * Override the blur grace window in milliseconds. Defaults to `BLUR_GRACE_MS`.
   * Pass `0` only for callers that run their own multi-minute debounce (such as
   * `idleShedder`) and must not mutate the global focus override prematurely.
   */
  blurGraceMs?: number;
}

/**
 * Subscribe to one foreground event.
 * Focus and blur land on `frame` (the window). Everything else lands on `doc`.
 * A missing frame skips focus and blur rather than throwing.
 */
export function addForegroundListener(
  doc: EventTarget,
  frame: EventTarget | null,
  type: string,
  listener: () => void,
  options: ForegroundListenerOptions = {},
): void {
  const target = type === "focus" || type === "blur" ? frame : doc;
  if (target == null) return;
  let byType = wrappers.get(listener);
  if (!byType) {
    byType = new Map();
    wrappers.set(listener, byType);
  }
  if (byType.has(type)) return;
  const blurGraceMs = options.blurGraceMs ?? BLUR_GRACE_MS;
  const wrapped = () => {
    if (type === "blur") {
      if (blurGraceMs <= 0) {
        listener();
        return;
      }
      if (isHiddenDocument(doc as ForegroundDocument)) {
        noteForegroundFocus(false);
        listener();
        return;
      }
      // Keep the document foreground during the short grace window even if
      // `doc.hasFocus()` has already flipped false, so transient focus flickers
      // do not clear and re-arm active timers.
      focusOverride = true;
      pendingBlurListeners.add(listener);
      if (blurGraceTimer === null) {
        blurGraceTimer = setTimeout(() => {
          blurGraceTimer = null;
          focusOverride = false;
          const toNotify = [...pendingBlurListeners];
          pendingBlurListeners.clear();
          for (const fn of toNotify) fn();
        }, blurGraceMs);
      }
      return;
    }
    if (type === "focus") {
      noteForegroundFocus(true);
      listener();
      return;
    }
    if (type === "visibilitychange" && isHiddenDocument(doc as ForegroundDocument)) {
      cancelBlurGrace();
    }
    listener();
  };
  byType.set(type, { target, wrapped });
  target.addEventListener(type, wrapped);
}

/** Remove the subscription added for this listener and event type. */
export function removeForegroundListener(type: string, listener: () => void): void {
  const byType = wrappers.get(listener);
  if (!byType) return;
  const entry = byType.get(type);
  if (!entry) return;
  entry.target.removeEventListener(type, entry.wrapped);
  byType.delete(type);
  if (type === "blur") {
    pendingBlurListeners.delete(listener);
    if (pendingBlurListeners.size === 0 && blurGraceTimer !== null) {
      clearTimeout(blurGraceTimer);
      blurGraceTimer = null;
    }
  }
}

/**
 * Listen for hide, show, focus, and blur. The disposer removes all three.
 * Focus and blur update the override before `onChange` reads it.
 */
export function bindForegroundChanges(
  doc: EventTarget,
  frame: EventTarget | null,
  onChange: () => void,
): () => void {
  addForegroundListener(doc, frame, "visibilitychange", onChange);
  addForegroundListener(doc, frame, "focus", onChange);
  addForegroundListener(doc, frame, "blur", onChange);
  return () => {
    removeForegroundListener("visibilitychange", onChange);
    removeForegroundListener("focus", onChange);
    removeForegroundListener("blur", onChange);
  };
}

export interface ForegroundBinding {
  bind(): void;
  unbind(): void;
}

/**
 * Idempotent document/window foreground subscription owner so modules do not
 * duplicate `let unbind = null; bind(); unbind();` listener pairs.
 */
export function createForegroundBinding(onChange: () => void): ForegroundBinding {
  let release: (() => void) | null = null;
  return {
    bind() {
      if (release !== null || typeof document === "undefined") return;
      release = bindForegroundChanges(document, typeof window === "undefined" ? null : window, onChange);
    },
    unbind() {
      if (release === null) return;
      const fn = release;
      release = null;
      fn();
    },
  };
}
