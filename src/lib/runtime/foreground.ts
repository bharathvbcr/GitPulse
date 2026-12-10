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

/** `null` until a focus or blur event is observed. */
let focusOverride: boolean | null = null;

/** Record a focus or blur event before listeners read the document. */
export function noteForegroundFocus(focused: boolean): void {
  focusOverride = focused;
}

/** Test isolation. Production has one window, so the override lives for the page. */
export function resetForegroundFocus(): void {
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

interface ForegroundDispatcher {
  listeners: Set<() => void>;
  dispatch: () => void;
}

const dispatchers = new WeakMap<EventTarget, Map<string, ForegroundDispatcher>>();
const targets = new WeakMap<() => void, Map<string, EventTarget>>();

/**
 * Subscribe to one foreground event.
 * Focus and blur land on `frame` (the window). Everything else lands on `doc`.
 * A missing frame skips focus and blur rather than throwing.
 *
 * Subscribers sharing a `(target, type)` pair share one DOM listener so dozens
 * of timers do not each register their own browser event binding.
 */
export function addForegroundListener(
  doc: EventTarget,
  frame: EventTarget | null,
  type: string,
  listener: () => void,
): void {
  const target = type === "focus" || type === "blur" ? frame : doc;
  if (target == null) return;
  let byListenerType = targets.get(listener);
  if (!byListenerType) {
    byListenerType = new Map();
    targets.set(listener, byListenerType);
  }
  if (byListenerType.has(type)) return;
  byListenerType.set(type, target);

  let byTargetType = dispatchers.get(target);
  if (!byTargetType) {
    byTargetType = new Map();
    dispatchers.set(target, byTargetType);
  }
  let entry = byTargetType.get(type);
  if (!entry) {
    const listeners = new Set<() => void>();
    const dispatch = () => {
      if (type === "blur") noteForegroundFocus(false);
      else if (type === "focus") noteForegroundFocus(true);
      for (const fn of [...listeners]) {
        if (!listeners.has(fn)) continue;
        try {
          fn();
        } catch {
          // Isolate per-subscriber failures so sibling listeners still run.
        }
      }
    };
    entry = { listeners, dispatch };
    byTargetType.set(type, entry);
    target.addEventListener(type, dispatch);
  }
  entry.listeners.add(listener);
}

/** Remove the subscription added for this listener and event type. */
export function removeForegroundListener(type: string, listener: () => void): void {
  const byListenerType = targets.get(listener);
  if (!byListenerType) return;
  const target = byListenerType.get(type);
  if (!target) return;
  byListenerType.delete(type);

  const byTargetType = dispatchers.get(target);
  const entry = byTargetType?.get(type);
  if (!entry) return;
  entry.listeners.delete(listener);
  if (entry.listeners.size === 0) {
    target.removeEventListener(type, entry.dispatch);
    byTargetType!.delete(type);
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
