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

describe("native HTML Popover API mode", () => {
  type FakeNativeNode = MeasurableNode & {
    attrs: Map<string, string>;
    open: boolean;
    showPopover: ReturnType<typeof vi.fn>;
    hidePopover: ReturnType<typeof vi.fn>;
    focus: ReturnType<typeof vi.fn>;
    dispatchToggle(newState: "open" | "closed"): void;
  };

  function fakeNativeNode(
    options: {
      size?: { width: number; height: number };
      closedSize?: { width: number; height: number };
      focusables?: Array<{ focus: ReturnType<typeof vi.fn>; attrs?: Record<string, string> }>;
      autofocusEl?: { focus: ReturnType<typeof vi.fn> } | null;
      contained?: unknown[];
    } = {},
  ): FakeNativeNode {
    const attrs = new Map<string, string>();
    const listeners = new Map<string, EventListener[]>();
    const openSize = options.size ?? { width: 240, height: 180 };
    const closedSize = options.closedSize ?? { width: 0, height: 0 };
    const focusables = (options.focusables ?? []).map((item) => ({
      nodeType: 1,
      focus: item.focus,
      hasAttribute: (name: string) => name in (item.attrs ?? {}),
      getAttribute: (name: string) => (item.attrs ?? {})[name] ?? null,
    }));
    const contained = [...(options.contained ?? []), ...focusables, ...(options.autofocusEl ? [options.autofocusEl] : [])];
    const node: Record<string, unknown> = {
      nodeType: 1,
      attrs,
      open: false,
      style: {} as Record<string, string>,
      get offsetWidth() {
        return node.open ? openSize.width : closedSize.width;
      },
      get offsetHeight() {
        return node.open ? openSize.height : closedSize.height;
      },
      contains: (other: unknown) => other === node || contained.includes(other),
      closest: () => null,
      hasAttribute: (name: string) => attrs.has(name),
      getAttribute: (name: string) => attrs.get(name) ?? null,
      setAttribute: (name: string, value: string) => {
        attrs.set(name, value);
      },
      matches: (selector: string) => selector === ":popover-open" && Boolean(node.open),
      addEventListener: (type: string, fn: EventListener) => {
        const list = listeners.get(type) ?? [];
        list.push(fn);
        listeners.set(type, list);
      },
      removeEventListener: (type: string, fn: EventListener) => {
        const list = listeners.get(type);
        if (!list) return;
        const idx = list.indexOf(fn);
        if (idx >= 0) list.splice(idx, 1);
      },
      querySelector: (selector: string) => (selector === "[autofocus]" ? (options.autofocusEl ?? null) : null),
      querySelectorAll: () => focusables,
      focus: vi.fn(),
      showPopover: vi.fn(() => {
        node.open = true;
      }),
      hidePopover: vi.fn(() => {
        node.open = false;
      }),
      dispatchToggle(newState: "open" | "closed") {
        node.open = newState === "open";
        for (const fn of [...(listeners.get("toggle") ?? [])]) {
          fn({ newState } as unknown as Event);
        }
      },
    };
    return node as unknown as FakeNativeNode;
  }

  it("sets popover='auto', calls showPopover() before placing, and hides on destroy", () => {
    fakeWindow({ width: 1000, height: 800 });
    const node = fakeNativeNode({
      size: { width: 200, height: 150 },
      closedSize: { width: 0, height: 0 },
    });
    const handle = popover(node, {
      native: "auto",
      anchor: { kind: "element", element: anchorElement({ left: 40, top: 300, bottom: 324 }), gap: 6, place: "above" },
    });

    expect(node.attrs.get("popover")).toBe("auto");
    expect(node.showPopover).toHaveBeenCalledTimes(1);
    // Measured height (150) is only available after showPopover() opens the top layer.
    expect(node.style).toEqual({ left: "40px", top: "144px" });

    handle.destroy();
    expect(node.hidePopover).toHaveBeenCalledTimes(1);
  });

  it("supports popover='manual' for guarded dialogs", () => {
    const win = fakeWindow();
    const node = fakeNativeNode();
    const handle = popover(node, { native: "manual", dismiss: { escape: "capture" } });
    expect(node.attrs.get("popover")).toBe("manual");
    expect(node.showPopover).toHaveBeenCalledTimes(1);
    // Manual mode does not register the auto light-dismiss pointerup guard.
    expect(win.shape()).not.toContain("pointerup:capture");
    handle.destroy();
    expect(node.hidePopover).toHaveBeenCalledTimes(1);
  });

  it("moves initial focus to the first focusable control on toggle open", () => {
    fakeWindow();
    const firstFocus = vi.fn();
    const secondFocus = vi.fn();
    const node = fakeNativeNode({
      focusables: [{ focus: firstFocus }, { focus: secondFocus }],
    });
    vi.stubGlobal("document", { activeElement: null });

    const handle = popover(node, { native: "auto" });
    expect(firstFocus).not.toHaveBeenCalled();

    node.dispatchToggle("open");
    expect(firstFocus).toHaveBeenCalledTimes(1);
    expect(secondFocus).not.toHaveBeenCalled();
    handle.destroy();
  });

  it("prefers an [autofocus] descendant when present on toggle open", () => {
    fakeWindow();
    const firstFocus = vi.fn();
    const autoFocus = vi.fn();
    const node = fakeNativeNode({
      focusables: [{ focus: firstFocus }],
      autofocusEl: { focus: autoFocus },
    });
    vi.stubGlobal("document", { activeElement: null });

    const handle = popover(node, { native: "auto" });
    node.dispatchToggle("open");
    expect(autoFocus).toHaveBeenCalledTimes(1);
    expect(firstFocus).not.toHaveBeenCalled();
    handle.destroy();
  });

  it("falls back to focusing the dialog node when it has no focusable children", () => {
    fakeWindow();
    const node = fakeNativeNode({ focusables: [] });
    vi.stubGlobal("document", { activeElement: null });

    const handle = popover(node, { native: "auto" });
    node.dispatchToggle("open");
    expect(node.attrs.get("tabindex")).toBe("-1");
    expect(node.focus).toHaveBeenCalledTimes(1);
    handle.destroy();
  });

  it("syncs Svelte state via onDismiss when native light-dismiss closes the popover", () => {
    fakeWindow();
    const node = fakeNativeNode();
    const reasons: string[] = [];
    const handle = popover(node, {
      native: "auto",
      onDismiss: (reason) => reasons.push(reason),
    });

    node.dispatchToggle("closed");
    expect(reasons).toEqual(["pointer"]);
    handle.destroy();
  });

  it("does not double-toggle when the user clicks the trigger button to close a popover='auto'", () => {
    const win = fakeWindow();
    const node = fakeNativeNode();
    const triggerTarget = target("[data-trigger]");
    const reasons: string[] = [];
    const handle = popover(node, {
      native: "auto",
      dismiss: { inside: "[data-trigger]" },
      onDismiss: (reason) => reasons.push(reason),
    });

    win.dispatch("pointerdown", { target: triggerTarget }, true);
    win.dispatch("pointerup", { target: triggerTarget }, true);
    // Browser light-dismisses the auto popover right before the trigger's click fires.
    node.dispatchToggle("closed");
    expect(reasons).toEqual([]);
    handle.destroy();
  });

  it("restores focus to the trigger when closed internally while focus is inside, but not on outside pointer dismiss", () => {
    const win = fakeWindow();
    const openerFocus = vi.fn();
    const opener = { isConnected: true, focus: openerFocus } as unknown as HTMLElement;
    const innerControl = { nodeType: 1, focus: vi.fn() };

    // Internal close (e.g. clicking a Close button inside the dialog)
    const node1 = fakeNativeNode({ contained: [innerControl] });
    vi.stubGlobal("document", { activeElement: innerControl });
    const h1 = popover(node1, { native: { mode: "auto", returnFocusTo: opener } });
    h1.destroy();
    expect(openerFocus).toHaveBeenCalledTimes(1);

    // Outside pointer dismiss must not steal focus back to the trigger
    openerFocus.mockClear();
    const node2 = fakeNativeNode({ contained: [innerControl] });
    const h2 = popover(node2, {
      native: { mode: "auto", returnFocusTo: opener },
      onDismiss: () => h2.destroy(),
    });
    win.dispatch("pointerdown", { target: target(null) }, true);
    expect(openerFocus).not.toHaveBeenCalled();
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
