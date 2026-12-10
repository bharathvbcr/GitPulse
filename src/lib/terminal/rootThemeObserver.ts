/**
 * Shared root theme observer for `document.documentElement`.
 *
 * Mounting one `MutationObserver` per terminal tab multiplies style/class
 * mutation callbacks across every open tab. This module holds a single
 * ref-counted observer and disconnects it when the last subscriber leaves.
 */

interface ThemeSubscriber {
  fn: () => void;
}

const subscribers = new Set<ThemeSubscriber>();
let observer: MutationObserver | null = null;

/**
 * Subscribes to `class` and `style` attribute mutations on
 * `document.documentElement`. Returns an idempotent disposer.
 */
export function subscribeRootThemeMutation(listener: () => void): () => void {
  if (
    typeof document === "undefined" ||
    typeof MutationObserver === "undefined" ||
    !document.documentElement
  ) {
    return () => {};
  }

  const entry: ThemeSubscriber = { fn: listener };
  subscribers.add(entry);

  if (!observer) {
    observer = new MutationObserver(() => {
      for (const sub of [...subscribers]) {
        if (!subscribers.has(sub)) continue;
        try {
          sub.fn();
        } catch {
          // Isolate per-subscriber errors so sibling tabs still update.
        }
      }
    });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["class", "style"],
    });
  }

  let active = true;
  return () => {
    if (!active) return;
    active = false;
    subscribers.delete(entry);
    if (subscribers.size === 0 && observer) {
      observer.disconnect();
      observer = null;
    }
  };
}
