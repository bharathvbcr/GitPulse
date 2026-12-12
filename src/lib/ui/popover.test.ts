import { afterEach, describe, expect, it, vi } from "vitest";
import { popover, restoreFocusTo, type PopoverOptions } from "./popover";

/**
 * A window that remembers exactly which listeners are attached, on which
 * phase. The phase is the point: every call site that moved onto this action
 * used to spell its own `addEventListener`/`removeEventListener` pair, and
 * the capture flag was the detail that silently differed between them.
 */
function fakeWindow(viewport = { width: 1000, height: 800 }) {
  const listeners: Array<{ type: string; handler: EventListener; capture: boolean }> = [];
  const win = {
    innerWidth: viewport.width,
    innerHeight: viewport.height,
    addEventListener(type: string, handler: EventListener, capture?: boolean) {
      listeners.push({ type, handler, capture: capture === true });
    },
    removeEventListener(type: string, handler: EventListener, capture?: boolean) {
      const index = listeners.findIndex(
        (entry) =>
          entry.type === type && entry.handler === handler && entry.capture === (capture === true),
      );
      if (index >= 0) listeners.splice(index, 1);
    },
    setTimeout: (callback: () => void, _ms?: number) => {
      callback();
      return 0;
    },
  };
  vi.stubGlobal("window", win);
  return {
    listeners,
    /** Deliver an event the way the browser would, to matching listeners only. */
    dispatch(type: string, event: Record<string, unknown>, capture = false) {
      for (const entry of [...listeners]) {
        if (entry.type === type && entry.capture === capture) {
          entry.handler(event as unknown as Event);
        }
      }
    },
    shape: () => listeners.map((entry) => `${entry.type}${entry.capture ? ":capture" : ""}`).sort(),
  };
}

/**
 * A popover node with a measurable box and a real style bag. `offsetWidth` is
 * writable here, unlike the real read-only DOM property, so a test can make
 * content change the panel's size the way a submenu page does.
 */
type MeasurableNode = HTMLElement & {
  offsetWidth: number;
  offsetHeight: number;
  style: Record<string, string>;
};

function fakeNode(size = { width: 100, height: 50 }, contained: unknown[] = []): MeasurableNode {
  const style: Record<string, string> = {};
  return {
    nodeType: 1,
    offsetWidth: size.width,
    offsetHeight: size.height,
    style,
    contains: (other: unknown) => contained.includes(other),
    closest: () => null,
  } as unknown as MeasurableNode;
}

/** An element target whose `closest` answers a selector, as `dismiss.ts` probes it. */
function target(matches: string | null) {
  return { nodeType: 1, closest: (selector: string) => (matches === selector ? {} : null) };
}

const anchorElement = (rect: Partial<DOMRect>) =>
  ({ getBoundingClientRect: () => rect as DOMRect }) as unknown as HTMLElement;

afterEach(() => vi.unstubAllGlobals());

describe("popover listener registration", () => {
  it("registers only what the call site asks for", () => {
    const win = fakeWindow();
    const handle = popover(fakeNode(), { dismiss: { pointer: "none" } });
    expect(win.shape()).toEqual([]);
    handle.destroy();
  });

  it("puts each listener on the phase its job requires", () => {
    const win = fakeWindow();
    const handle = popover(fakeNode(), {
      dismiss: { pointer: "pointerdown", contextmenu: true, scroll: true, resize: true, escape: "capture" },
    });
    // pointerdown and Escape capture so a stopPropagation below cannot
    // suppress dismissal; scroll captures because scroll does not bubble at
    // all, so a bubble listener would never see an inner scroller move.
    expect(win.shape()).toEqual([
      "contextmenu",
      "keydown:capture",
      "pointerdown:capture",
      "resize",
      "scroll:capture",
    ]);
    handle.destroy();
  });

  it("keeps the click spelling on the bubble phase", () => {
    // Two context menus stop propagation on their own container and rely on
    // bubbling to stay open while a row runs. Capture would silently take
    // that away.
    const win = fakeWindow();
    const handle = popover(fakeNode(), { dismiss: { pointer: "click" } });
    expect(win.shape()).toEqual(["click"]);
    handle.destroy();
  });

  it("removes every listener it added when the popover closes", () => {
    // The whole reason the action lives on the popover node: destroy is the
    // close, so a leaked listener cannot outlive the panel.
    const win = fakeWindow();
    const handle = popover(fakeNode(), {
      dismiss: { pointer: "pointerdown", contextmenu: true, scroll: true, resize: true, escape: "bubble" },
    });
    expect(win.listeners).toHaveLength(5);
    handle.destroy();
    expect(win.listeners).toEqual([]);
  });

  it("re-registers when an update moves a listener to another phase", () => {
    const win = fakeWindow();
    const handle = popover(fakeNode(), { dismiss: { pointer: "none", escape: "bubble" } });
    expect(win.shape()).toEqual(["keydown"]);
    handle.update({ dismiss: { pointer: "none", escape: "capture" } });
    expect(win.shape()).toEqual(["keydown:capture"]);
    handle.destroy();
    expect(win.listeners).toEqual([]);
  });

  it("does not churn listeners when only the anchor moves", () => {
    const win = fakeWindow();
    const options = (x: number): PopoverOptions => ({
      anchor: { kind: "point", x, y: 0 },
      dismiss: { resize: true },
    });
    const handle = popover(fakeNode(), options(10));
    const first = win.listeners[0];
    handle.update(options(20));
    expect(win.listeners[0]).toBe(first);
    handle.destroy();
  });
});

describe("popover dismissal", () => {
  const dismissals = (options: PopoverOptions) => {
    const seen: string[] = [];
    return { seen, options: { ...options, onDismiss: (reason: string) => seen.push(reason) } };
  };

  it("treats the call site's selector as inside, trigger included", () => {
    const win = fakeWindow();
    const { seen, options } = dismissals({ dismiss: { inside: "[data-x]" } });
    const handle = popover(fakeNode(), options as PopoverOptions);
    win.dispatch("pointerdown", { target: target("[data-x]") }, true);
    expect(seen).toEqual([]);
    win.dispatch("pointerdown", { target: target(null) }, true);
    expect(seen).toEqual(["pointer"]);
    handle.destroy();
  });

  it("falls back to its own subtree when no selector is given", () => {
    const win = fakeWindow();
    const inside = { nodeType: 1 };
    const node = fakeNode({ width: 100, height: 50 }, [inside]);
    const { seen, options } = dismissals({});
    const handle = popover(node, options as PopoverOptions);
    win.dispatch("pointerdown", { target: inside }, true);
    expect(seen).toEqual([]);
    win.dispatch("pointerdown", { target: { nodeType: 1 } }, true);
    expect(seen).toEqual(["pointer"]);
    handle.destroy();
  });

  it("judges scroll by containment even when a selector is set", () => {
    // A scroll inside the panel is the reader reading the list, not leaving
    // it. Judging it by the `inside` selector would count a scroll of the
    // page behind the trigger as inside and never dismiss at all.
    const win = fakeWindow();
    const inner = { nodeType: 1 };
    const node = fakeNode({ width: 100, height: 50 }, [inner]);
    const { seen, options } = dismissals({ dismiss: { inside: "[data-x]", scroll: true } });
    const handle = popover(node, options as PopoverOptions);
    win.dispatch("scroll", { target: inner }, true);
    expect(seen).toEqual([]);
    win.dispatch("scroll", { target: target("[data-x]") }, true);
    expect(seen).toEqual(["scroll"]);
    handle.destroy();
  });

  it("keeps a panel open on an incidental scroll or resize while its text field has focus", () => {
    // A menu being typed into is not a menu being left. On the WebView2 runner
    // the terminal pill's menu (search box focused) was closed by a scroll
    // somewhere else on the page between two keystrokes, taking the box and
    // what was typed with it.
    const win = fakeWindow();
    const field = { nodeType: 1, tagName: "INPUT", type: "text" };
    const button = { nodeType: 1, tagName: "BUTTON" };
    const checkbox = { nodeType: 1, tagName: "INPUT", type: "checkbox" };
    const node = fakeNode({ width: 100, height: 50 }, [field, button, checkbox]);
    let active: unknown = field;
    vi.stubGlobal("document", { get activeElement() { return active; } });
    const { seen, options } = dismissals({ dismiss: { scroll: true, resize: true } });
    const handle = popover(node, options as PopoverOptions);
    win.dispatch("scroll", { target: { nodeType: 1 } }, true);
    win.dispatch("resize", {});
    expect(seen).toEqual([]);
    // Pointer and Escape still close it: only the passive reasons are held back.
    for (const unfocused of [button, checkbox, { nodeType: 1, tagName: "BODY" }, null]) {
      active = unfocused;
      win.dispatch("scroll", { target: { nodeType: 1 } }, true);
      win.dispatch("resize", {});
    }
    expect(seen).toEqual(["scroll", "resize", "scroll", "resize", "scroll", "resize", "scroll", "resize"]);
    handle.destroy();
  });

  it("reports which reason closed it", () => {
    const win = fakeWindow();
    const { seen, options } = dismissals({
      dismiss: { inside: "[data-x]", contextmenu: true, resize: true, escape: "bubble" },
    });
    const handle = popover(fakeNode(), options as PopoverOptions);
    win.dispatch("contextmenu", { target: target(null) });
    win.dispatch("resize", {});
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} });
    expect(seen).toEqual(["contextmenu", "resize", "escape"]);
    handle.destroy();
  });

  it("stops one Escape from dismissing two things, but only when asked", () => {
    const win = fakeWindow();
    const stopped = vi.fn();
    const key = () => ({ key: "Escape", preventDefault() {}, stopPropagation: stopped });

    const bubble = popover(fakeNode(), { dismiss: { escape: "bubble" }, onDismiss: () => {} });
    win.dispatch("keydown", key());
    expect(stopped).not.toHaveBeenCalled();
    bubble.destroy();

    const capture = popover(fakeNode(), { dismiss: { escape: "capture" }, onDismiss: () => {} });
    win.dispatch("keydown", key(), true);
    expect(stopped).toHaveBeenCalledTimes(1);
    capture.destroy();
  });

  it("ignores keys that are not Escape", () => {
    const win = fakeWindow();
    const { seen, options } = dismissals({ dismiss: { escape: "capture" } });
    const handle = popover(fakeNode(), options as PopoverOptions);
    const prevented = vi.fn();
    win.dispatch("keydown", { key: "Tab", preventDefault: prevented, stopPropagation() {} }, true);
    expect(seen).toEqual([]);
    // A menu that owns Tab itself must still receive it.
    expect(prevented).not.toHaveBeenCalled();
    handle.destroy();
  });
});

describe("popover placement", () => {
  it("leaves position alone when the panel has no anchor", () => {
    // CSS already places these — an `absolute` dropdown under its trigger, a
    // fixed corner panel. Writing left/top would fight it.
    fakeWindow();
    const node = fakeNode();
    const handle = popover(node, { dismiss: { inside: "[data-x]" } });
    expect(node.style).toEqual({});
    handle.destroy();
  });

  it("places a point anchor where it was asked", () => {
    fakeWindow();
    const node = fakeNode();
    const handle = popover(node, { anchor: { kind: "point", x: 10, y: 20 } });
    expect(node.style).toEqual({ left: "10px", top: "20px" });
    handle.destroy();
  });

  it("pulls a panel back inside rather than off the right or bottom edge", () => {
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 100, height: 50 });
    const handle = popover(node, { anchor: { kind: "point", x: 980, y: 790 } });
    expect(node.style).toEqual({ left: "900px", top: "750px" });
    handle.destroy();
  });

  it("keeps a left-rail menu inside the window instead of growing past the trigger", () => {
    // The Tasks navigator is 188px on the left edge. A 320px panel opened
    // flush with a plus at ~160px would paint past a 400px window unless
    // clamp pulls it back. The old add-repo menu did that growth in CSS
    // (`right:0` + 260px inside 188px); the owner has to refuse it.
    fakeWindow({ width: 400, height: 300 });
    const node = fakeNode({ width: 320, height: 240 });
    const handle = popover(node, {
      anchor: { kind: "element", element: anchorElement({ left: 160, bottom: 40, top: 14 }), gap: 6 },
      inset: 8,
    });
    expect(Number.parseFloat(node.style.left)).toBeGreaterThanOrEqual(8);
    expect(Number.parseFloat(node.style.left) + 320).toBeLessThanOrEqual(400);
    expect(Number.parseFloat(node.style.top)).toBeGreaterThanOrEqual(8);
    expect(Number.parseFloat(node.style.top) + 240).toBeLessThanOrEqual(300);
    handle.destroy();
  });

  it("opens an element anchor below its trigger, across the gap", () => {
    fakeWindow();
    const node = fakeNode();
    const handle = popover(node, {
      anchor: { kind: "element", element: anchorElement({ left: 40, bottom: 30, top: 8 }), gap: 6 },
    });
    expect(node.style).toEqual({ left: "40px", top: "36px" });
    handle.destroy();
  });

  it("grows a status-bar panel upward by its measured height", () => {
    // "below" is off the bottom of the window for a trigger on the last row,
    // so the panel is placed by its own height above the trigger.
    fakeWindow();
    const node = fakeNode({ width: 288, height: 220 });
    const handle = popover(node, {
      anchor: { kind: "element", element: anchorElement({ left: 40, top: 300 }), gap: 6, place: "above" },
    });
    expect(node.style).toEqual({ left: "40px", top: "74px" });
    handle.destroy();
  });

  it("clamps an upward panel that is taller than the room above it", () => {
    // A raw `bottom:` would run off the top of the window and put the head of
    // the list out of reach.
    fakeWindow();
    const node = fakeNode({ width: 288, height: 400 });
    const handle = popover(node, {
      anchor: { kind: "element", element: anchorElement({ left: 40, top: 100 }), gap: 6, place: "above" },
    });
    expect(node.style.top).toBe("0px");
    handle.destroy();
  });

  it("honours a keep-out inset on every edge", () => {
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 100, height: 50 });
    const flush = popover(node, { anchor: { kind: "point", x: 0, y: 0 }, inset: 8 });
    expect(node.style).toEqual({ left: "8px", top: "8px" });
    flush.destroy();

    const overflowing = popover(node, { anchor: { kind: "point", x: 990, y: 795 }, inset: 8 });
    expect(node.style).toEqual({ left: "892px", top: "742px" });
    overflowing.destroy();
  });

  it("prefers the measured box over the estimate", () => {
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 100, height: 50 });
    const handle = popover(node, {
      anchor: { kind: "point", x: 980, y: 20 },
      estimate: { width: 400, height: 400 },
    });
    // 900, not 600: the estimate is a fallback, never a correction.
    expect(node.style.left).toBe("900px");
    handle.destroy();
  });

  it("falls back to the estimate only when the node has no layout box", () => {
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 0, height: 0 });
    const handle = popover(node, {
      anchor: { kind: "point", x: 980, y: 20 },
      estimate: { width: 200, height: 100 },
    });
    expect(node.style.left).toBe("800px");
    handle.destroy();
  });

  it("re-places when content changed the panel's size but not its anchor", () => {
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 100, height: 50 });
    const at = (revision: string): PopoverOptions => ({
      anchor: { kind: "point", x: 950, y: 20 },
      revision,
    });
    const handle = popover(node, at("root"));
    expect(node.style.left).toBe("900px");
    node.offsetWidth = 300;
    handle.update(at("submenu"));
    expect(node.style.left).toBe("700px");
    handle.destroy();
  });

  it("re-places an above-anchored panel via ResizeObserver when content grows after update", () => {
    fakeWindow({ width: 1000, height: 900 });
    const observers: Array<() => void> = [];
    const disconnect = vi.fn();
    vi.stubGlobal(
      "ResizeObserver",
      class {
        constructor(cb: () => void) {
          observers.push(cb);
        }
        observe() {}
        disconnect = disconnect;
      },
    );

    const node = fakeNode({ width: 320, height: 200 });
    const handle = popover(node, {
      anchor: {
        kind: "element",
        element: anchorElement({ left: 600, right: 920, top: 860, bottom: 888 }),
        gap: 6,
        place: "above",
        align: "end",
      },
    });
    // Initially 860 - 6 - 200 = 654 -> bottom edge 854.
    expect(node.style.top).toBe("654px");
    expect(observers).toHaveLength(1);

    // Simulate Svelte mounting a taller conditional child after action mount/update.
    node.offsetHeight = 310;
    for (const cb of observers) cb();
    expect(node.style.top).toBe("544px");
    expect(544 + 310).toBeLessThanOrEqual(860 - 6);

    handle.destroy();
    expect(disconnect).toHaveBeenCalledTimes(1);
  });

  it("lines an end-aligned panel up with its trigger's right edge", () => {
    // A trigger at the right of a narrow pane: opening flush-left would push
    // the panel across the neighbouring pane instead of under its own button.
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 320, height: 200 });
    const handle = popover(node, {
      anchor: {
        kind: "element",
        element: anchorElement({ left: 240, right: 300, top: 40, bottom: 60 }),
        gap: 6,
        align: "end",
      },
    });
    expect(node.style).toEqual({ left: "0px", top: "66px" });
    handle.destroy();

    const wide = fakeNode({ width: 120, height: 200 });
    const fits = popover(wide, {
      anchor: {
        kind: "element",
        element: anchorElement({ left: 240, right: 300, top: 40, bottom: 60 }),
        gap: 6,
        align: "end",
      },
    });
    expect(wide.style).toEqual({ left: "180px", top: "66px" });
    fits.destroy();
  });

  it("falls back to the left edge when an end anchor reports no right edge", () => {
    fakeWindow();
    const node = fakeNode({ width: 100, height: 50 });
    const handle = popover(node, {
      anchor: { kind: "element", element: anchorElement({ left: 40, top: 8, bottom: 30 }), gap: 6, align: "end" },
    });
    expect(node.style).toEqual({ left: "40px", top: "36px" });
    handle.destroy();
  });

  it("flips a below panel above its trigger when only the room above holds it", () => {
    // A trigger in the bottom dock: clamping alone would slide the panel up
    // over the very button that opened it.
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 200, height: 300 });
    const handle = popover(node, {
      anchor: { kind: "element", element: anchorElement({ left: 40, top: 700, bottom: 724 }), gap: 6 },
      inset: 8,
    });
    expect(node.style).toEqual({ left: "40px", top: "394px" });
    handle.destroy();
  });

  it("flips an above panel below its trigger when only the room below holds it", () => {
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNode({ width: 200, height: 300 });
    const handle = popover(node, {
      anchor: {
        kind: "element",
        element: anchorElement({ left: 40, top: 60, bottom: 84 }),
        gap: 6,
        place: "above",
      },
      inset: 8,
    });
    expect(node.style).toEqual({ left: "40px", top: "90px" });
    handle.destroy();
  });

  it("keeps the asked-for side and clamps when neither side holds the panel", () => {
    fakeWindow({ width: 1000, height: 400 });
    const node = fakeNode({ width: 200, height: 300 });
    const handle = popover(node, {
      anchor: { kind: "element", element: anchorElement({ left: 40, top: 180, bottom: 204 }), gap: 6 },
      inset: 8,
    });
    // Below was asked for and does not fit; above does not fit either. The
    // clamp keeps it on screen rather than flipping to an equally bad side.
    expect(node.style).toEqual({ left: "40px", top: "92px" });
    handle.destroy();
  });

  it("never overlaps a trigger that has room on either side", () => {
    // Exhaustive sweep of trigger positions down a window: whenever either
    // side can hold the panel, the panel must not cover the trigger.
    const height = 600;
    fakeWindow({ width: 800, height });
    for (const place of ["below", "above"] as const) {
      for (let top = 0; top <= height - 24; top += 7) {
        const rect = { left: 100, right: 160, top, bottom: top + 24 };
        const node = fakeNode({ width: 240, height: 250 });
        const handle = popover(node, {
          anchor: { kind: "element", element: anchorElement(rect), gap: 6, place },
          inset: 8,
        });
        const y = Number.parseFloat(node.style.top);
        expect(y).toBeGreaterThanOrEqual(8);
        expect(y + 250).toBeLessThanOrEqual(height - 8 + 1e-9);
        const roomy = rect.bottom + 6 + 250 <= height - 8 || rect.top - 6 - 250 >= 8;
        if (roomy) {
          const overlaps = y < rect.bottom && y + 250 > rect.top;
          expect(overlaps, `${place} trigger at ${top}`).toBe(false);
        }
        handle.destroy();
      }
    }
  });

  it("waits for an element anchor rather than placing against nothing", () => {
    fakeWindow();
    const node = fakeNode();
    const handle = popover(node, { anchor: { kind: "element", element: null } });
    expect(node.style).toEqual({});
    handle.destroy();
  });
});

describe("restoreFocusTo", () => {
  it("focuses the opener once the popover is gone", () => {
    fakeWindow();
    const focus = vi.fn();
    restoreFocusTo({ isConnected: true, focus } as unknown as HTMLElement);
    expect(focus).toHaveBeenCalledTimes(1);
  });

  it("never focuses a node that left the document", () => {
    // A background refresh can delete the row whose kebab opened the menu;
    // focusing a detached node silently drops focus to <body>.
    fakeWindow();
    const focus = vi.fn();
    restoreFocusTo({ isConnected: false, focus } as unknown as HTMLElement);
    restoreFocusTo(null);
    restoreFocusTo(undefined);
    expect(focus).not.toHaveBeenCalled();
  });
});

describe("popover dialog focus management", () => {
  class FakeElement {
    nodeType = 1;
    isConnected = true;
    attributes = new Map<string, string>();
    focusCalls = 0;
    ownerDocument: { activeElement: unknown };
    children: FakeElement[] = [];
    style: Record<string, string> = {};
    offsetWidth = 200;
    offsetHeight = 120;
    disabled = false;
    tagName = "BUTTON";
    private keyListeners: Array<(event: KeyboardEvent) => void> = [];
    private focusInListeners: Array<() => void> = [];
    private focusOutListeners: Array<(event: FocusEvent) => void> = [];
    private outroStartListeners: Array<() => void> = [];

    constructor(
      doc: { activeElement: unknown },
      attributes: Record<string, string> = {},
      children: FakeElement[] = [],
    ) {
      this.ownerDocument = doc;
      for (const [k, v] of Object.entries(attributes)) this.attributes.set(k, v);
      this.children = children;
    }

    getAttribute(name: string): string | null {
      return this.attributes.has(name) ? (this.attributes.get(name) as string) : null;
    }

    hasAttribute(name: string): boolean {
      return this.attributes.has(name);
    }

    setAttribute(name: string, value: string): void {
      this.attributes.set(name, value);
    }

    contains(other: unknown): boolean {
      return other === this || this.children.some((child) => child === other || child.contains(other));
    }

    querySelectorAll(): FakeElement[] {
      return this.children;
    }

    closest(): null {
      return null;
    }

    getBoundingClientRect(): DOMRect {
      return { left: 40, top: 40, right: 120, bottom: 64 } as DOMRect;
    }

    addEventListener(type: string, handler: EventListener): void {
      if (type === "keydown") this.keyListeners.push(handler as (event: KeyboardEvent) => void);
      else if (type === "focusin") this.focusInListeners.push(handler as () => void);
      else if (type === "focusout") this.focusOutListeners.push(handler as (event: FocusEvent) => void);
      else if (type === "outrostart") this.outroStartListeners.push(handler as () => void);
    }

    removeEventListener(type: string, handler: EventListener): void {
      if (type === "keydown") {
        this.keyListeners = this.keyListeners.filter((fn) => fn !== handler);
      } else if (type === "focusin") {
        this.focusInListeners = this.focusInListeners.filter((fn) => fn !== handler);
      } else if (type === "focusout") {
        this.focusOutListeners = this.focusOutListeners.filter((fn) => fn !== handler);
      } else if (type === "outrostart") {
        this.outroStartListeners = this.outroStartListeners.filter((fn) => fn !== handler);
      }
    }

    dispatchFocusIn(): void {
      for (const fn of [...this.focusInListeners]) fn();
    }

    dispatchFocusOut(relatedTarget: unknown): void {
      for (const fn of [...this.focusOutListeners]) fn({ relatedTarget } as FocusEvent);
    }

    dispatchOutroStart(): void {
      for (const fn of [...this.outroStartListeners]) fn();
    }

    dispatchKeyDown(event: Partial<KeyboardEvent>): { prevented: boolean } {
      let prevented = Boolean(event.defaultPrevented);
      const synthetic = {
        key: "",
        shiftKey: false,
        altKey: false,
        ctrlKey: false,
        metaKey: false,
        ...event,
        get defaultPrevented() {
          return prevented;
        },
        preventDefault() {
          prevented = true;
        },
        stopPropagation() {},
      } as KeyboardEvent;
      for (const listener of [...this.keyListeners]) listener(synthetic);
      return { prevented };
    }

    focus(): void {
      this.focusCalls += 1;
      if (!this.attributes.has("data-inert")) {
        this.ownerDocument.activeElement = this;
      }
    }
  }

  function setupDom() {
    const doc: { activeElement: unknown } = { activeElement: null };
    vi.stubGlobal("HTMLElement", FakeElement);
    vi.stubGlobal("document", doc);
    const rafQueue: Array<() => void> = [];
    const win = fakeWindow();
    const winObj = globalThis.window as unknown as Record<string, unknown>;
    winObj.requestAnimationFrame = (cb: () => void) => {
      rafQueue.push(cb);
      return rafQueue.length;
    };
    winObj.cancelAnimationFrame = (id: number) => {
      rafQueue[id - 1] = () => {};
    };
    const flushRaf = () => {
      while (rafQueue.length > 0) {
        const cb = rafQueue.shift();
        cb?.();
      }
    };
    return { doc, win, flushRaf };
  }

  it("moves initial focus to the first focusable control in a role='dialog' popover", () => {
    const { doc, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const first = new FakeElement(doc);
    const second = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [first, second]);

    const handle = popover(dialog as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement },
    });
    expect(doc.activeElement).toBe(trigger);
    flushRaf();
    expect(doc.activeElement).toBe(first);
    expect(first.focusCalls).toBe(1);
    handle.destroy();
  });

  it("prefers focus.initial when provided", () => {
    const { doc, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const first = new FakeElement(doc);
    const preferred = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [first, preferred]);

    const handle = popover(dialog as unknown as HTMLElement, {
      focus: { initial: () => preferred as unknown as HTMLElement },
    });
    flushRaf();
    expect(doc.activeElement).toBe(preferred);
    expect(first.focusCalls).toBe(0);
    handle.destroy();
  });

  it("does not override focus if a compliant caller already moved focus inside the dialog", () => {
    const { doc, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const first = new FakeElement(doc);
    const customTarget = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [first, customTarget]);

    const handle = popover(dialog as unknown as HTMLElement, {});
    // Simulate caller `tick().then(() => customTarget.focus())` running before rAF.
    customTarget.focus();
    flushRaf();
    expect(doc.activeElement).toBe(customTarget);
    expect(first.focusCalls).toBe(0);
    handle.destroy();
  });

  it("sets tabindex='-1' and focuses the dialog container when no enabled focusables exist", () => {
    const { doc, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const dialog = new FakeElement(doc, { role: "dialog" }, []);
    const handle = popover(dialog as unknown as HTMLElement, {});
    flushRaf();
    expect(dialog.getAttribute("tabindex")).toBe("-1");
    expect(doc.activeElement).toBe(dialog);
    handle.destroy();
  });

  it("leaves non-dialog popovers (e.g. role='menu') unmanaged by default", () => {
    const { doc, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const item = new FakeElement(doc);
    const menu = new FakeElement(doc, { role: "menu" }, [item]);
    const handle = popover(menu as unknown as HTMLElement, {
      dismiss: { escape: "bubble" },
      onDismiss: () => {},
    });
    flushRaf();
    expect(doc.activeElement).toBe(trigger);
    expect(item.focusCalls).toBe(0);

    const res = menu.dispatchKeyDown({ key: "Tab" });
    expect(res.prevented).toBe(false);
    handle.destroy();
  });

  it("cycles focus on Tab and Shift+Tab inside a role='dialog' popover", () => {
    const { doc, flushRaf } = setupDom();
    const first = new FakeElement(doc);
    const second = new FakeElement(doc);
    const third = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [first, second, third]);

    const handle = popover(dialog as unknown as HTMLElement, {});
    flushRaf();
    expect(doc.activeElement).toBe(first);

    expect(dialog.dispatchKeyDown({ key: "Tab" }).prevented).toBe(true);
    expect(doc.activeElement).toBe(second);

    expect(dialog.dispatchKeyDown({ key: "Tab" }).prevented).toBe(true);
    expect(doc.activeElement).toBe(third);

    // Wraps from last back to first.
    expect(dialog.dispatchKeyDown({ key: "Tab" }).prevented).toBe(true);
    expect(doc.activeElement).toBe(first);

    // Shift+Tab wraps from first back to last.
    expect(dialog.dispatchKeyDown({ key: "Tab", shiftKey: true }).prevented).toBe(true);
    expect(doc.activeElement).toBe(third);

    handle.destroy();
  });

  it("restores focus on Escape using focus.restoreTo, then anchor.element, then recorded opener", () => {
    const { doc, win, flushRaf } = setupDom();
    const opener = new FakeElement(doc);
    const anchorEl = new FakeElement(doc);
    const explicit = new FakeElement(doc);

    // 1. Explicit focus.restoreTo wins over anchor.element and opener.
    doc.activeElement = opener;
    const btn1 = new FakeElement(doc);
    const d1 = new FakeElement(doc, { role: "dialog" }, [btn1]);
    const h1 = popover(d1 as unknown as HTMLElement, {
      anchor: { kind: "element", element: anchorEl as unknown as HTMLElement },
      focus: { restoreTo: explicit as unknown as HTMLElement },
      dismiss: { escape: "capture" },
      onDismiss: () => {},
    });
    flushRaf();
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} }, true);
    expect(doc.activeElement).toBe(explicit);
    h1.destroy();

    // 2. anchor.element wins over recorded opener.
    doc.activeElement = opener;
    const btn2 = new FakeElement(doc);
    const d2 = new FakeElement(doc, { role: "dialog" }, [btn2]);
    const h2 = popover(d2 as unknown as HTMLElement, {
      anchor: { kind: "element", element: anchorEl as unknown as HTMLElement },
      dismiss: { escape: "bubble" },
      onDismiss: () => {},
    });
    flushRaf();
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} });
    expect(doc.activeElement).toBe(anchorEl);
    h2.destroy();

    // 3. Recorded opener is used when neither restoreTo nor element anchor is set.
    doc.activeElement = opener;
    const btn3 = new FakeElement(doc);
    const d3 = new FakeElement(doc, { role: "dialog" }, [btn3]);
    const h3 = popover(d3 as unknown as HTMLElement, {
      dismiss: { escape: "bubble" },
      onDismiss: () => {},
    });
    flushRaf();
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} });
    expect(doc.activeElement).toBe(opener);
    h3.destroy();
  });

  it("restores focus on destroy when activeElement is still inside the dialog (internal close)", () => {
    const { doc, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const closeBtn = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [closeBtn]);
    const handle = popover(dialog as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement },
    });
    flushRaf();
    expect(doc.activeElement).toBe(closeBtn);

    // Internal Close button or selection item closes the popover without going through onDismiss.
    handle.destroy();
    expect(doc.activeElement).toBe(trigger);
  });

  it("does not restore focus on outside pointer, contextmenu, scroll, or resize dismissals", () => {
    const { doc, win, flushRaf } = setupDom();

    for (const [eventType, capture, dismissOpts] of [
      ["pointerdown", true, { pointer: "pointerdown" as const }],
      ["contextmenu", false, { contextmenu: true }],
      ["scroll", true, { scroll: true }],
      ["resize", false, { resize: true }],
    ] as const) {
      const trigger = new FakeElement(doc);
      doc.activeElement = trigger;

      const innerBtn = new FakeElement(doc);
      const dialog = new FakeElement(doc, { role: "dialog" }, [innerBtn]);
      const handle = popover(dialog as unknown as HTMLElement, {
        anchor: { kind: "element", element: trigger as unknown as HTMLElement },
        dismiss: dismissOpts,
        onDismiss: () => {},
      });
      flushRaf();
      expect(doc.activeElement).toBe(innerBtn);

      win.dispatch(eventType, { target: new FakeElement(doc) }, capture);
      handle.destroy();
      // Focus must NOT be pulled back to trigger.
      expect(doc.activeElement).toBe(innerBtn);
      expect(trigger.focusCalls).toBe(0);
    }
  });

  it("does not restore focus or consume the latch when onDismiss returns false", () => {
    const { doc, win, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const innerBtn = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [innerBtn]);
    let busy = true;
    const handle = popover(dialog as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement },
      dismiss: { escape: "capture" },
      onDismiss: () => {
        if (busy) return false;
      },
    });
    flushRaf();
    expect(doc.activeElement).toBe(innerBtn);

    // First Escape while busy is refused: focus stays inside dialog and latch is not consumed.
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} }, true);
    expect(doc.activeElement).toBe(innerBtn);
    expect(trigger.focusCalls).toBe(0);

    // Second Escape once no longer busy is accepted and restores focus to trigger.
    busy = false;
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} }, true);
    expect(doc.activeElement).toBe(trigger);
    expect(trigger.focusCalls).toBe(1);
    handle.destroy();
  });

  it("ignores focus.initial targets outside the popover or disabled and falls back to the first focusable descendant", () => {
    const { doc, flushRaf } = setupDom();
    const outside = new FakeElement(doc);
    const disabledChild = new FakeElement(doc);
    disabledChild.disabled = true;
    const enabledChild = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [disabledChild, enabledChild]);

    // 1. focus.initial returns an element outside the popover.
    const h1 = popover(dialog as unknown as HTMLElement, {
      focus: { initial: () => outside as unknown as HTMLElement },
    });
    flushRaf();
    expect(doc.activeElement).toBe(enabledChild);
    expect(outside.focusCalls).toBe(0);
    h1.destroy();

    // 2. focus.initial returns a disabled descendant.
    doc.activeElement = null;
    const h2 = popover(dialog as unknown as HTMLElement, {
      focus: { initial: () => disabledChild as unknown as HTMLElement },
    });
    flushRaf();
    expect(doc.activeElement).toBe(enabledChild);
    expect(disabledChild.focusCalls).toBe(0);
    h2.destroy();
  });

  it("repositions the popover on scroll and resize when typing suppresses dismissal", () => {
    const { doc, win, flushRaf } = setupDom();
    let triggerTop = 40;
    const trigger = new FakeElement(doc);
    trigger.getBoundingClientRect = () =>
      ({ left: 40, top: triggerTop, right: 120, bottom: triggerTop + 24 }) as DOMRect;
    const input = new FakeElement(doc);
    input.tagName = "INPUT";
    const dialog = new FakeElement(doc, { role: "dialog" }, [input]);
    const onDismiss = vi.fn();

    const handle = popover(dialog as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement, gap: 6 },
      dismiss: { scroll: true, resize: true },
      onDismiss,
    });
    flushRaf();
    expect(doc.activeElement).toBe(input);
    expect(dialog.style.top).toBe("70px");

    // Anchor moves during scroll while typing: stays open and repositions.
    triggerTop = 120;
    win.dispatch("scroll", { target: new FakeElement(doc) }, true);
    flushRaf();
    expect(onDismiss).not.toHaveBeenCalled();
    expect(dialog.style.top).toBe("150px");

    // Anchor moves during resize while typing: stays open and repositions.
    triggerTop = 180;
    win.dispatch("resize", {});
    flushRaf();
    expect(onDismiss).not.toHaveBeenCalled();
    expect(dialog.style.top).toBe("210px");
    handle.destroy();
  });

  it("respects focus.restoreOnDestroy: false for navigation closes while keeping Escape restoration", () => {
    const { doc, win, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const navBtn = new FakeElement(doc);
    const d1 = new FakeElement(doc, { role: "dialog" }, [navBtn]);
    const h1 = popover(d1 as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement },
      focus: { restoreOnDestroy: false },
    });
    flushRaf();
    expect(doc.activeElement).toBe(navBtn);
    h1.destroy();
    expect(trigger.focusCalls).toBe(0);

    // Escape still restores focus even when restoreOnDestroy is false.
    const d2 = new FakeElement(doc, { role: "dialog" }, [navBtn]);
    const h2 = popover(d2 as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement },
      focus: { restoreOnDestroy: false },
      dismiss: { escape: "capture" },
      onDismiss: () => {},
    });
    flushRaf();
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} }, true);
    expect(doc.activeElement).toBe(trigger);
    expect(trigger.focusCalls).toBe(1);
    h2.destroy();
  });

  it("skips disabled restore targets and falls back to the next enabled candidate", () => {
    const { doc, win, flushRaf } = setupDom();
    const opener = new FakeElement(doc);
    const disabledTrigger = new FakeElement(doc);
    disabledTrigger.disabled = true;
    doc.activeElement = opener;

    const innerBtn = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [innerBtn]);
    const handle = popover(dialog as unknown as HTMLElement, {
      anchor: { kind: "element", element: disabledTrigger as unknown as HTMLElement },
      dismiss: { escape: "capture" },
      onDismiss: () => {},
    });
    flushRaf();
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} }, true);
    expect(disabledTrigger.focusCalls).toBe(0);
    expect(doc.activeElement).toBe(opener);
    handle.destroy();
  });

  it("cancels pending initial focus when Escape dismisses before the first animation frame", () => {
    const { doc, win, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const innerBtn = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [innerBtn]);
    const handle = popover(dialog as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement },
      dismiss: { escape: "capture" },
      onDismiss: () => {},
    });

    // Escape fires BEFORE flushRaf runs initial focus.
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} }, true);
    expect(doc.activeElement).toBe(trigger);

    // Flushing rAF during the outro must NOT steal focus back into the closing dialog.
    flushRaf();
    expect(innerBtn.focusCalls).toBe(0);
    expect(doc.activeElement).toBe(trigger);
    handle.destroy();
  });

  it("ignores Escape during outro and resets focus state when reopened mid-outro", async () => {
    const { doc, win, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const innerBtn = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [innerBtn]);
    const onDismiss = vi.fn();
    const opts = {
      anchor: { kind: "element" as const, element: trigger as unknown as HTMLElement },
      dismiss: { escape: "capture" as const },
      onDismiss,
    };
    const handle = popover(dialog as unknown as HTMLElement, opts);
    flushRaf();
    expect(doc.activeElement).toBe(innerBtn);

    // First Escape dismisses and restores focus to trigger; Svelte starts outro.
    let stopped = false;
    win.dispatch(
      "keydown",
      { key: "Escape", preventDefault() {}, stopPropagation() { stopped = true; } },
      true,
    );
    dialog.dispatchOutroStart();
    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(stopped).toBe(true);
    expect(doc.activeElement).toBe(trigger);

    // Second Escape while still exiting (outroing) must NOT be intercepted.
    stopped = false;
    win.dispatch(
      "keydown",
      { key: "Escape", preventDefault() {}, stopPropagation() { stopped = true; } },
      true,
    );
    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(stopped).toBe(false);

    // Allow microtask to mark awaitingReopen, then simulate Svelte cancelling outro via update().
    await Promise.resolve();
    handle.update(opts);
    flushRaf();
    expect(doc.activeElement).toBe(innerBtn);

    // Subsequent Escape on the reopened popover restores focus again.
    win.dispatch("keydown", { key: "Escape", preventDefault() {}, stopPropagation() {} }, true);
    expect(onDismiss).toHaveBeenCalledTimes(2);
    expect(doc.activeElement).toBe(trigger);
    handle.destroy();
  });

  it("restores focus on destroy even when portal.destroy() detaches the dialog before popover.destroy()", () => {
    const { doc, flushRaf } = setupDom();
    const trigger = new FakeElement(doc);
    doc.activeElement = trigger;

    const closeBtn = new FakeElement(doc);
    const dialog = new FakeElement(doc, { role: "dialog" }, [closeBtn]);
    const handle = popover(dialog as unknown as HTMLElement, {
      anchor: { kind: "element", element: trigger as unknown as HTMLElement },
    });
    flushRaf();
    dialog.dispatchFocusIn();
    expect(doc.activeElement).toBe(closeBtn);

    // Simulate `portal.destroy()` running first: removes node and blurs activeElement to body.
    dialog.isConnected = false;
    doc.activeElement = null;

    handle.destroy();
    expect(doc.activeElement).toBe(trigger);
  });
});

describe("popover outside a browser", () => {
  it("is inert under SSR instead of throwing", () => {
    vi.stubGlobal("window", undefined);
    const handle = popover(fakeNode(), { anchor: { kind: "point", x: 1, y: 2 }, dismiss: { resize: true } });
    expect(() => handle.update({})).not.toThrow();
    expect(() => handle.destroy()).not.toThrow();
  });
});
