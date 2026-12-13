import { get } from "svelte/store";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_ACCESSIBILITY_DISPLAY,
  FORCED_COLORS_QUERY,
  MORE_CONTRAST_QUERY,
  REDUCED_TRANSPARENCY_QUERY,
  accessibilityDisplay,
  createAccessibilityDisplayStore,
  type AccessibilityDisplayState,
} from "./accessibilityDisplay";
import { applyTransparency, setUserTransparencyReduced } from "./transparencyPreference";

class FakeMedia {
  matches = false;
  listeners = new Set<() => void>();
  addEventListener(_type: string, fn: () => void) {
    this.listeners.add(fn);
  }
  removeEventListener(_type: string, fn: () => void) {
    this.listeners.delete(fn);
  }
  fire() {
    for (const fn of this.listeners) fn();
  }
}

class FakeDoc {
  attrs = new Map<string, string>();
  documentElement = {
    getAttribute: (name: string) => this.attrs.get(name) ?? null,
    setAttribute: (name: string, value: string) => void this.attrs.set(name, value),
    removeAttribute: (name: string) => void this.attrs.delete(name),
  };
  media = {
    transparency: new FakeMedia(),
    contrast: new FakeMedia(),
    forcedColors: new FakeMedia(),
  };
  defaultView = {
    matchMedia: (query: string) => {
      if (query === REDUCED_TRANSPARENCY_QUERY) return this.media.transparency;
      if (query === MORE_CONTRAST_QUERY) return this.media.contrast;
      if (query === FORCED_COLORS_QUERY) return this.media.forcedColors;
      return new FakeMedia();
    },
  };
}

afterEach(() => {
  setUserTransparencyReduced(false);
  applyTransparency("standard");
  vi.unstubAllGlobals();
});

describe("createAccessibilityDisplayStore", () => {
  it("tracks media queries and data-transparency attribute reactively and detaches on last unsubscribe", () => {
    const doc = new FakeDoc();
    const store = createAccessibilityDisplayStore({ doc: doc as unknown as Document });
    const seen: AccessibilityDisplayState[] = [];
    const off = store.subscribe((state) => seen.push(state));

    expect(seen.at(-1)).toEqual(DEFAULT_ACCESSIBILITY_DISPLAY);
    expect(doc.media.transparency.listeners.size).toBe(1);
    expect(doc.media.contrast.listeners.size).toBe(1);
    expect(doc.media.forcedColors.listeners.size).toBe(1);

    doc.media.transparency.matches = true;
    doc.media.transparency.fire();
    expect(get(store)).toMatchObject({
      reduceTransparency: true,
      mediaReducedTransparency: true,
      attributeReducedTransparency: false,
      moreContrast: false,
      forcedColors: false,
    });

    doc.media.contrast.matches = true;
    doc.media.contrast.fire();
    expect(get(store).moreContrast).toBe(true);

    doc.media.forcedColors.matches = true;
    doc.media.forcedColors.fire();
    expect(get(store).forcedColors).toBe(true);

    // Identical state re-fire does not notify subscribers redundantly.
    const beforeCount = seen.length;
    doc.media.forcedColors.fire();
    expect(seen.length).toBe(beforeCount);

    off();
    expect(doc.media.transparency.listeners.size).toBe(0);
    expect(doc.media.contrast.listeners.size).toBe(0);
    expect(doc.media.forcedColors.listeners.size).toBe(0);
  });

  it("observes data-transparency attribute mutations and ignores unknown values", () => {
    let observed: (() => void) | null = null;
    const disconnect = vi.fn();
    vi.stubGlobal(
      "MutationObserver",
      class {
        constructor(fn: () => void) {
          observed = fn;
        }
        observe() {}
        disconnect = disconnect;
      },
    );

    const doc = new FakeDoc();
    const store = createAccessibilityDisplayStore({ doc: doc as unknown as Document });
    const off = store.subscribe(() => {});

    doc.documentElement.setAttribute("data-transparency", "unknown");
    (observed as (() => void) | null)?.();
    expect(get(store).reduceTransparency).toBe(false);
    expect(get(store).attributeReducedTransparency).toBe(false);

    doc.documentElement.setAttribute("data-transparency", "reduced");
    (observed as (() => void) | null)?.();
    expect(get(store).reduceTransparency).toBe(true);
    expect(get(store).attributeReducedTransparency).toBe(true);

    doc.documentElement.removeAttribute("data-transparency");
    (observed as (() => void) | null)?.();
    expect(get(store).reduceTransparency).toBe(false);

    off();
    expect(disconnect).toHaveBeenCalledOnce();
  });

  it("receives synchronous updates from transparencyPreference without claiming unknown as reduced", () => {
    const seen: boolean[] = [];
    const off = accessibilityDisplay.subscribe((state) => seen.push(state.reduceTransparency));
    expect(seen).toEqual([false]);

    applyTransparency("unknown");
    expect(get(accessibilityDisplay).reduceTransparency).toBe(false);
    expect(seen).toEqual([false]);

    applyTransparency("reduced");
    expect(get(accessibilityDisplay).reduceTransparency).toBe(true);
    expect(seen).toEqual([false, true]);

    applyTransparency("standard");
    expect(get(accessibilityDisplay).reduceTransparency).toBe(false);
    expect(seen).toEqual([false, true, false]);

    setUserTransparencyReduced(true);
    expect(get(accessibilityDisplay).reduceTransparency).toBe(true);
    // Re-reading system standard keeps the user's one-way choice active.
    applyTransparency("standard");
    expect(get(accessibilityDisplay).reduceTransparency).toBe(true);

    setUserTransparencyReduced(false);
    expect(get(accessibilityDisplay).reduceTransparency).toBe(false);
    off();
  });
});
