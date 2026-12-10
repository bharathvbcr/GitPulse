import { describe, expect, it, vi } from "vitest";
import {
  hasFocusableDescendant,
  isScrollableOverflow,
  keyboardScrollable,
} from "./keyboardScrollable";

type FakeMutationRecord = { type: "childList" | "attributes"; target: unknown };

interface FakeElementOptions {
  scrollHeight?: number;
  clientHeight?: number;
  scrollWidth?: number;
  clientWidth?: number;
  attrs?: Record<string, string>;
  candidates?: FakeCandidate[];
}

interface FakeCandidate {
  attrs: Record<string, string>;
  inHiddenOrInert?: boolean;
}

function makeCandidate(opts: FakeCandidate) {
  return {
    hasAttribute: (name: string) => name in opts.attrs,
    getAttribute: (name: string) => opts.attrs[name] ?? null,
    closest: () => (opts.inHiddenOrInert ? {} : null),
  } as unknown as Element;
}

function createFakeHost(opts: FakeElementOptions = {}) {
  const attrs = new Map<string, string>(Object.entries(opts.attrs ?? {}));
  const listeners = new Map<string, Set<EventListener>>();
  const doc: { activeElement: unknown } = { activeElement: null };
  let candidates = (opts.candidates ?? []).map(makeCandidate);

  const el = {
    scrollHeight: opts.scrollHeight ?? 100,
    clientHeight: opts.clientHeight ?? 100,
    scrollWidth: opts.scrollWidth ?? 100,
    clientWidth: opts.clientWidth ?? 100,
    ownerDocument: doc,
    hasAttribute: (name: string) => attrs.has(name),
    getAttribute: (name: string) => attrs.get(name) ?? null,
    setAttribute: (name: string, value: string) => {
      attrs.set(name, value);
    },
    removeAttribute: (name: string) => {
      attrs.delete(name);
    },
    querySelectorAll: () => candidates,
    addEventListener: (type: string, fn: EventListener) => {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type)!.add(fn);
    },
    removeEventListener: (type: string, fn: EventListener) => {
      listeners.get(type)?.delete(fn);
    },
    dispatch(type: string) {
      for (const fn of listeners.get(type) ?? []) {
        fn({ type } as Event);
      }
    },
    setCandidates(next: FakeCandidate[]) {
      candidates = next.map(makeCandidate);
    },
    listenerCount(type: string) {
      return listeners.get(type)?.size ?? 0;
    },
  };

  return {
    el: el as unknown as HTMLElement & typeof el,
    doc,
    attrs,
  };
}

function createHarness() {
  const queuedFrames: Array<FrameRequestCallback | null> = [];
  const raf = vi.fn((cb: FrameRequestCallback) => {
    queuedFrames.push(cb);
    return queuedFrames.length;
  });
  const caf = vi.fn((id: number) => {
    if (id >= 1 && id <= queuedFrames.length) {
      queuedFrames[id - 1] = null;
    }
  });
  const flushFrames = () => {
    const pending = queuedFrames.splice(0, queuedFrames.length);
    for (const cb of pending) {
      cb?.(16);
    }
  };

  const resizeDeliveries: Array<(entries: Array<{ target: Element }>) => void> = [];
  let resizeDisconnected = false;
  class FakeResizeObserver {
    callback: (entries: Array<{ target: Element }>) => void;
    constructor(callback: (entries: Array<{ target: Element }>) => void) {
      this.callback = callback;
      resizeDeliveries.push((entries) => this.callback(entries));
    }
    observe() {}
    unobserve() {}
    disconnect() {
      resizeDisconnected = true;
    }
  }

  const mutationDeliveries: Array<(records: FakeMutationRecord[]) => void> = [];
  let mutationDisconnected = false;
  class FakeMutationObserver {
    callback: (records: FakeMutationRecord[]) => void;
    constructor(callback: (records: FakeMutationRecord[]) => void) {
      this.callback = callback;
      mutationDeliveries.push((records) => this.callback(records));
    }
    observe() {}
    disconnect() {
      mutationDisconnected = true;
    }
  }

  return {
    raf,
    caf,
    flushFrames,
    resizeDeliveries,
    mutationDeliveries,
    isResizeDisconnected: () => resizeDisconnected,
    isMutationDisconnected: () => mutationDisconnected,
    ResizeObserver: FakeResizeObserver as unknown as typeof ResizeObserver,
    MutationObserver: FakeMutationObserver as unknown as typeof MutationObserver,
  };
}

describe("isScrollableOverflow", () => {
  it("detects vertical and horizontal overflow independently", () => {
    expect(isScrollableOverflow({ scrollHeight: 100, clientHeight: 100, scrollWidth: 100, clientWidth: 100 })).toBe(false);
    expect(isScrollableOverflow({ scrollHeight: 120, clientHeight: 100, scrollWidth: 100, clientWidth: 100 })).toBe(true);
    expect(isScrollableOverflow({ scrollHeight: 100, clientHeight: 100, scrollWidth: 240, clientWidth: 100 })).toBe(true);
  });
});

describe("hasFocusableDescendant", () => {
  it("ignores disabled, negative-tabindex, and hidden/inert candidates", () => {
    const { el } = createFakeHost({
      candidates: [
        { attrs: { disabled: "" } },
        { attrs: { tabindex: "-1" } },
        { attrs: { tabindex: "not-a-number" } },
        { attrs: { href: "#a" }, inHiddenOrInert: true },
      ],
    });
    expect(hasFocusableDescendant(el)).toBe(false);

    el.setCandidates([{ attrs: { tabindex: "0" } }]);
    expect(hasFocusableDescendant(el)).toBe(true);

    el.setCandidates([{ attrs: {} }]);
    expect(hasFocusableDescendant(el)).toBe(true);
  });

  it("skips candidates hidden via computed display or visibility styles and handles getComputedStyle errors", () => {
    const { el } = createFakeHost({
      candidates: [{ attrs: { id: "hidden-display" } }, { attrs: { id: "hidden-vis" } }],
    });
    const origGetComputedStyle = globalThis.getComputedStyle;
    try {
      globalThis.getComputedStyle = ((node: Element) => {
        const id = node.getAttribute("id");
        if (id === "hidden-display") return { display: "none", visibility: "visible" } as CSSStyleDeclaration;
        if (id === "hidden-vis") return { display: "block", visibility: "hidden" } as CSSStyleDeclaration;
        return { display: "block", visibility: "visible" } as CSSStyleDeclaration;
      }) as typeof getComputedStyle;

      expect(hasFocusableDescendant(el)).toBe(false);

      el.setCandidates([{ attrs: { id: "visible" } }]);
      expect(hasFocusableDescendant(el)).toBe(true);

      globalThis.getComputedStyle = (() => {
        throw new Error("detached");
      }) as typeof getComputedStyle;
      expect(hasFocusableDescendant(el)).toBe(true);
    } finally {
      globalThis.getComputedStyle = origGetComputedStyle;
    }
  });
});

describe("keyboardScrollable", () => {
  it("preserves pre-existing host tabindex, role, and aria-label attributes", () => {
    const { el } = createFakeHost({
      scrollHeight: 400,
      clientHeight: 200,
      attrs: { tabindex: "0", role: "listbox", "aria-label": "Custom widget" },
    });
    const h = createHarness();
    const action = keyboardScrollable(el, {
      ariaLabel: "Ignored label",
      raf: h.raf,
      caf: h.caf,
      ResizeObserver: h.ResizeObserver,
      MutationObserver: h.MutationObserver,
    });

    // Must not overwrite pre-existing attributes.
    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBe("listbox");
    expect(el.getAttribute("aria-label")).toBe("Custom widget");

    // Must not remove pre-existing attributes when overflow stops or on destroy.
    el.scrollHeight = 100;
    h.resizeDeliveries[0]([{ target: el }]);
    h.flushFrames();
    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBe("listbox");
    expect(el.getAttribute("aria-label")).toBe("Custom widget");

    action.destroy();
    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBe("listbox");
    expect(el.getAttribute("aria-label")).toBe("Custom widget");
  });

  it("works with default options when no arguments are passed", () => {
    const { el } = createFakeHost({ scrollHeight: 400, clientHeight: 200 });
    const action = keyboardScrollable(el);
    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBeNull();
    action.update();
    expect(el.getAttribute("tabindex")).toBe("0");
    action.destroy();
    expect(el.getAttribute("tabindex")).toBeNull();
  });
  it("applies tabindex=0 and region label only when overflowing without focusable descendants", () => {
    const { el } = createFakeHost({ scrollHeight: 100, clientHeight: 100 });
    const h = createHarness();
    const action = keyboardScrollable(el, {
      ariaLabel: "Coverage source",
      raf: h.raf,
      caf: h.caf,
      ResizeObserver: h.ResizeObserver,
      MutationObserver: h.MutationObserver,
    });

    // Not overflowing initially -> no tabindex, no landmark attributes.
    expect(el.getAttribute("tabindex")).toBeNull();
    expect(el.getAttribute("role")).toBeNull();
    expect(el.getAttribute("aria-label")).toBeNull();

    // Vertical overflow triggered via resize.
    el.scrollHeight = 400;
    h.resizeDeliveries[0]([{ target: el }]);
    h.flushFrames();

    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBe("region");
    expect(el.getAttribute("aria-label")).toBe("Coverage source");

    // Stops overflowing -> removes tabindex, role, and aria-label.
    el.scrollHeight = 100;
    h.resizeDeliveries[0]([{ target: el }]);
    h.flushFrames();

    expect(el.getAttribute("tabindex")).toBeNull();
    expect(el.getAttribute("role")).toBeNull();
    expect(el.getAttribute("aria-label")).toBeNull();

    action.destroy();
  });

  it("removes tabindex when focusable children appear and restores when they disappear", () => {
    const { el } = createFakeHost({ scrollWidth: 500, clientWidth: 200 });
    const h = createHarness();
    const action = keyboardScrollable(el, {
      ariaLabel: "Git blame",
      raf: h.raf,
      caf: h.caf,
      ResizeObserver: h.ResizeObserver,
      MutationObserver: h.MutationObserver,
    });

    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBe("region");
    expect(el.getAttribute("aria-label")).toBe("Git blame");

    // Focusable descendant added via DOM mutation -> coalesced onto frame.
    el.setCandidates([{ attrs: {} }]);
    h.mutationDeliveries[0]([{ type: "childList", target: el }]);
    h.mutationDeliveries[0]([{ type: "childList", target: el }]);
    expect(h.raf).toHaveBeenCalledTimes(1);
    h.flushFrames();

    expect(el.getAttribute("tabindex")).toBeNull();
    expect(el.getAttribute("role")).toBeNull();
    expect(el.getAttribute("aria-label")).toBeNull();

    // Descendant removed -> becomes focusable again.
    el.setCandidates([]);
    h.mutationDeliveries[0]([{ type: "childList", target: el }]);
    h.flushFrames();

    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("aria-label")).toBe("Git blame");

    action.destroy();
  });

  it("preserves tabindex while host holds document.activeElement and cleans up on blur", () => {
    const { el, doc } = createFakeHost({ scrollHeight: 500, clientHeight: 200 });
    const h = createHarness();
    const action = keyboardScrollable(el, {
      ariaLabel: "Markdown preview",
      raf: h.raf,
      caf: h.caf,
      ResizeObserver: h.ResizeObserver,
      MutationObserver: h.MutationObserver,
    });

    expect(el.getAttribute("tabindex")).toBe("0");
    doc.activeElement = el;

    // Overflow disappears while the user is focused on the pane.
    el.scrollHeight = 150;
    h.resizeDeliveries[0]([{ target: el }]);
    h.flushFrames();

    // Must NOT drop focus mid-scroll.
    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBe("region");
    expect(el.getAttribute("aria-label")).toBe("Markdown preview");

    // Once focus leaves, blur schedules cleanup.
    doc.activeElement = null;
    el.dispatch("blur");
    h.flushFrames();

    expect(el.getAttribute("tabindex")).toBeNull();
    expect(el.getAttribute("role")).toBeNull();
    expect(el.getAttribute("aria-label")).toBeNull();

    action.destroy();
  });

  it("supports update() for ariaLabel and enabled opt-out, and ignores host attribute mutations", () => {
    const { el } = createFakeHost({ scrollHeight: 400, clientHeight: 200 });
    const h = createHarness();
    const action = keyboardScrollable(el, {
      ariaLabel: "Initial label",
      raf: h.raf,
      caf: h.caf,
      ResizeObserver: h.ResizeObserver,
      MutationObserver: h.MutationObserver,
    });

    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("aria-label")).toBe("Initial label");

    // Host-only attribute mutations should not schedule redundant frames.
    h.mutationDeliveries[0]([{ type: "attributes", target: el }]);
    expect(h.raf).not.toHaveBeenCalled();

    // Updating label updates aria-label in place.
    action.update({ ariaLabel: "Updated label" });
    expect(el.getAttribute("aria-label")).toBe("Updated label");

    // Clearing label removes role and aria-label while keeping tabindex.
    action.update({ ariaLabel: "" });
    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("role")).toBeNull();
    expect(el.getAttribute("aria-label")).toBeNull();

    // Disabling removes tabindex cleanly.
    action.update({ enabled: false, ariaLabel: "Updated label" });
    expect(el.getAttribute("tabindex")).toBeNull();

    action.destroy();
  });

  it("cleans up observers, listeners, pending frames, and applied attributes on destroy()", () => {
    const { el } = createFakeHost({ scrollHeight: 400, clientHeight: 200 });
    const h = createHarness();
    const action = keyboardScrollable(el, {
      ariaLabel: "Binary hex dump",
      raf: h.raf,
      caf: h.caf,
      ResizeObserver: h.ResizeObserver,
      MutationObserver: h.MutationObserver,
    });

    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.listenerCount("blur")).toBe(1);
    expect(el.listenerCount("load")).toBe(1);

    // Queue a pending mutation frame and destroy before it flushes.
    h.mutationDeliveries[0]([{ type: "childList", target: el }]);
    action.destroy();

    expect(h.caf).toHaveBeenCalledTimes(1);
    expect(h.isResizeDisconnected()).toBe(true);
    expect(h.isMutationDisconnected()).toBe(true);
    expect(el.listenerCount("blur")).toBe(0);
    expect(el.listenerCount("load")).toBe(0);
    expect(el.getAttribute("tabindex")).toBeNull();
    expect(el.getAttribute("role")).toBeNull();
    expect(el.getAttribute("aria-label")).toBeNull();

    // Flushing cancelled frame or firing stale mutation does nothing.
    h.flushFrames();
    h.mutationDeliveries[0]([{ type: "childList", target: el }]);
    expect(el.getAttribute("tabindex")).toBeNull();
  });

  it("re-evaluates on descendant image load events", () => {
    const { el } = createFakeHost({ scrollHeight: 100, clientHeight: 100 });
    const h = createHarness();
    const action = keyboardScrollable(el, {
      ariaLabel: "Image preview",
      raf: h.raf,
      caf: h.caf,
      ResizeObserver: h.ResizeObserver,
      MutationObserver: h.MutationObserver,
    });

    expect(el.getAttribute("tabindex")).toBeNull();
    el.scrollHeight = 800;
    el.dispatch("load");
    h.flushFrames();

    expect(el.getAttribute("tabindex")).toBe("0");
    expect(el.getAttribute("aria-label")).toBe("Image preview");

    action.destroy();
  });
});
