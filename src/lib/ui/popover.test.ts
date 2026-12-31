// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it, vi } from "vitest";
import { POPOVER_PAGE, popover, popoverExit, popoverTakesEscape, restoreFocusTo, type PopoverOptions } from "./popover";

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

  it("closes on a scroll only of what holds its anchor element", () => {
    // The anchor moving out from under the panel is the reason a scroll
    // dismisses, and only a scroller holding the anchor can move it. The
    // terminal pill's hover menu was closed, before anything in it had focus,
    // by the dock's tab strip scrolling a tab into view: a scroller that does
    // not contain the pill (harness G5b, Chrome, 12-07).
    const win = fakeWindow();
    const anchor = anchorElement({ left: 40, bottom: 30, top: 8 });
    const unrelated = { nodeType: 1, contains: (other: unknown) => other === unrelated };
    const holder = { nodeType: 1, contains: (other: unknown) => other === holder || other === anchor };
    const doc = { nodeType: 9, contains: (other: unknown) => other === anchor || other === holder || other === unrelated };
    const { seen, options } = dismissals({
      anchor: { kind: "element", element: anchor, gap: 6 },
      dismiss: { scroll: true },
    });
    const handle = popover(fakeNode(), options as PopoverOptions);
    win.dispatch("scroll", { target: unrelated }, true);
    expect(seen).toEqual([]);
    win.dispatch("scroll", { target: holder }, true);
    expect(seen).toEqual(["scroll"]);
    win.dispatch("scroll", { target: doc }, true);
    expect(seen).toEqual(["scroll", "scroll"]);
    // A target that is not a node (the window itself) cannot be judged: it closes.
    win.dispatch("scroll", { target: win }, true);
    expect(seen).toEqual(["scroll", "scroll", "scroll"]);
    handle.destroy();
  });

  it("closes on any outside scroll once its anchor element has left the document", () => {
    const win = fakeWindow();
    const anchor = Object.assign(anchorElement({ left: 40, bottom: 30, top: 8 }), { isConnected: false });
    const unrelated = { nodeType: 1, contains: () => false };
    const { seen, options } = dismissals({ anchor: { kind: "element", element: anchor, gap: 6 }, dismiss: { scroll: true } });
    const handle = popover(fakeNode(), options as PopoverOptions);
    win.dispatch("scroll", { target: unrelated }, true);
    expect(seen).toEqual(["scroll"]);
    handle.destroy();
  });

  it("closes on any outside scroll while its anchor element is missing", () => {
    // Nothing to test containment against, so it cannot rule the scroll out.
    for (const element of [null, undefined]) {
      const win = fakeWindow();
      const unrelated = { nodeType: 1, contains: () => false };
      const { seen, options } = dismissals({ anchor: { kind: "element", element, gap: 6 }, dismiss: { scroll: true } });
      const handle = popover(fakeNode(), options as PopoverOptions);
      win.dispatch("scroll", { target: unrelated }, true);
      expect(seen).toEqual(["scroll"]);
      handle.destroy();
    }
  });

  it("judges a scroll against the anchor element an update swapped in", () => {
    const win = fakeWindow();
    const first = anchorElement({ left: 40, bottom: 30, top: 8 });
    const second = anchorElement({ left: 80, bottom: 30, top: 8 });
    const holdsFirst = { nodeType: 1, contains: (other: unknown) => other === first };
    const holdsSecond = { nodeType: 1, contains: (other: unknown) => other === second };
    const { seen, options } = dismissals({ anchor: { kind: "element", element: first, gap: 6 }, dismiss: { scroll: true } });
    const handle = popover(fakeNode(), options as PopoverOptions);
    handle.update({ ...options, anchor: { kind: "element", element: second, gap: 6 } } as PopoverOptions);
    win.dispatch("scroll", { target: holdsFirst }, true);
    expect(seen).toEqual([]);
    win.dispatch("scroll", { target: holdsSecond }, true);
    expect(seen).toEqual(["scroll"]);
    handle.destroy();
  });

  it("keeps closing a point-anchored panel on any outside scroll", () => {
    // A point has no element to test: the content under it may have moved.
    const win = fakeWindow();
    const unrelated = { nodeType: 1, contains: () => false };
    const { seen, options } = dismissals({ anchor: { kind: "point", x: 10, y: 10 }, dismiss: { scroll: true } });
    const handle = popover(fakeNode(), options as PopoverOptions);
    win.dispatch("scroll", { target: unrelated }, true);
    expect(seen).toEqual(["scroll"]);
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

describe("an Escape that a popover will take", () => {
  it("closes only the popover, though the page behind it hears the key first", () => {
    const win = fakeWindow();
    let rowOpen = true;
    // As the pull request list does: on window, from before the popover opened.
    window.addEventListener("keydown", () => {
      if (!popoverTakesEscape()) rowOpen = false;
    });
    let handle: { destroy(): void } | null = popover(fakeNode(), {
      dismiss: { escape: "bubble" },
      onDismiss: () => { handle?.destroy(); handle = null; },
    });
    const escape = () => win.dispatch("keydown", { key: "Escape", preventDefault() {} });
    escape();
    expect([handle, rowOpen]).toEqual([null, true]);
    escape();
    expect(rowOpen).toBe(false);
  });

  it("is not claimed by one that leaves Escape alone, is on its way out, or has left the document", () => {
    fakeWindow();
    const quiet = popover(fakeNode(), { dismiss: { escape: "none" } });
    expect(popoverTakesEscape()).toBe(false);
    quiet.update({ dismiss: { escape: "bubble" } });
    expect(popoverTakesEscape()).toBe(true);
    quiet.destroy();
    expect(popoverTakesEscape()).toBe(false);

    const node = fakeNode();
    const leaving = popover(node, { dismiss: { escape: "bubble" } });
    popoverExit(node);
    expect(popoverTakesEscape()).toBe(false);
    leaving.destroy();

    const gone = fakeNode();
    const detached = popover(gone, { dismiss: { escape: "bubble" } });
    Object.defineProperty(gone, "isConnected", { value: false });
    expect(popoverTakesEscape()).toBe(false);
    detached.destroy();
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

describe("popover outside a browser", () => {
  it("is inert under SSR instead of throwing", () => {
    vi.stubGlobal("window", undefined);
    const handle = popover(fakeNode(), { anchor: { kind: "point", x: 1, y: 2 }, dismiss: { resize: true } });
    expect(() => handle.update({})).not.toThrow();
    expect(() => handle.destroy()).not.toThrow();
  });
});

describe("popover menuKeyboard mode", () => {
  interface FakeMenuItem {
    nodeType: 1;
    role: "menuitem" | "menuitemradio";
    disabled?: boolean;
    ariaDisabled?: boolean;
    focus: ReturnType<typeof vi.fn>;
    contains: (other: unknown) => boolean;
  }

  function makeMenuItem(
    role: "menuitem" | "menuitemradio" = "menuitem",
    opts: { disabled?: boolean; ariaDisabled?: boolean } = {},
  ): FakeMenuItem {
    const item: FakeMenuItem = {
      nodeType: 1,
      role,
      disabled: opts.disabled,
      ariaDisabled: opts.ariaDisabled,
      focus: vi.fn(),
      contains: (other: unknown) => other === item,
    };
    return item;
  }

  function fakeMenuNode(getItems: () => FakeMenuItem[]) {
    let active: unknown = null;
    vi.stubGlobal("document", {
      get activeElement() {
        return active;
      },
    });
    const containerFocus = vi.fn(() => {
      active = node;
    });
    const style: Record<string, string> = {};
    const node = {
      nodeType: 1,
      offsetWidth: 180,
      offsetHeight: 120,
      style,
      tabIndex: 0,
      hasAttribute: () => false,
      contains: (other: unknown) => other === node || getItems().includes(other as FakeMenuItem),
      closest: () => null,
      focus: containerFocus,
      querySelectorAll: (selector: string) => {
        expect(selector).toContain('[role="menuitem"]:not(:disabled):not([aria-disabled="true"])');
        expect(selector).toContain('[role="menuitemradio"]:not(:disabled):not([aria-disabled="true"])');
        return getItems().filter((item) => !item.disabled && !item.ariaDisabled);
      },
    } as unknown as HTMLElement & { focus: ReturnType<typeof vi.fn>; tabIndex: number };

    const bindFocus = (item: FakeMenuItem) => {
      item.focus.mockImplementation(() => {
        active = item;
      });
      return item;
    };

    return {
      node,
      bindFocus,
      setActive: (el: unknown) => {
        active = el;
      },
      getActive: () => active,
    };
  }

  function keyEvent(key: string, extra: Record<string, unknown> = {}) {
    const preventDefault = vi.fn();
    const stopPropagation = vi.fn();
    return {
      event: { key, preventDefault, stopPropagation, ...extra },
      preventDefault,
      stopPropagation,
    };
  }

  it("focuses the first enabled item on open, skipping disabled and aria-disabled items", () => {
    fakeWindow();
    const disabled = makeMenuItem("menuitem", { disabled: true });
    const ariaDisabled = makeMenuItem("menuitemradio", { ariaDisabled: true });
    const firstEnabled = makeMenuItem("menuitemradio");
    const secondEnabled = makeMenuItem("menuitem");
    const items = [disabled, ariaDisabled, firstEnabled, secondEnabled];
    const menu = fakeMenuNode(() => items);
    items.forEach(menu.bindFocus);

    const handle = popover(menu.node, { menuKeyboard: true });
    expect(disabled.focus).not.toHaveBeenCalled();
    expect(ariaDisabled.focus).not.toHaveBeenCalled();
    expect(firstEnabled.focus).toHaveBeenCalledTimes(1);
    expect(menu.getActive()).toBe(firstEnabled);
    handle.destroy();
  });

  it("falls back to focusing the menu container when all items are disabled", () => {
    fakeWindow();
    const items = [
      makeMenuItem("menuitem", { disabled: true }),
      makeMenuItem("menuitemradio", { ariaDisabled: true }),
    ];
    const menu = fakeMenuNode(() => items);
    items.forEach(menu.bindFocus);

    const handle = popover(menu.node, { menuKeyboard: true });
    expect(menu.node.tabIndex).toBe(-1);
    expect(menu.node.focus).toHaveBeenCalledTimes(1);
    expect(menu.getActive()).toBe(menu.node);
    handle.destroy();
  });

  it("wraps ArrowDown and ArrowUp across live enabled items and supports Home/End", () => {
    const win = fakeWindow();
    const a = makeMenuItem("menuitem");
    const disabled = makeMenuItem("menuitem", { disabled: true });
    const b = makeMenuItem("menuitemradio");
    const c = makeMenuItem("menuitem");
    let items = [a, disabled, b, c];
    const menu = fakeMenuNode(() => items);
    items.forEach(menu.bindFocus);

    const handle = popover(menu.node, { menuKeyboard: true });
    expect(menu.getActive()).toBe(a);

    // ArrowDown skips disabled -> b -> c -> wraps to a
    const down1 = keyEvent("ArrowDown");
    win.dispatch("keydown", down1.event, true);
    expect(down1.preventDefault).toHaveBeenCalledTimes(1);
    expect(down1.stopPropagation).toHaveBeenCalledTimes(1);
    expect(menu.getActive()).toBe(b);

    win.dispatch("keydown", keyEvent("ArrowDown").event, true);
    expect(menu.getActive()).toBe(c);

    win.dispatch("keydown", keyEvent("ArrowDown").event, true);
    expect(menu.getActive()).toBe(a);

    // ArrowUp wraps from first to last
    win.dispatch("keydown", keyEvent("ArrowUp").event, true);
    expect(menu.getActive()).toBe(c);

    // Home and End jump directly to first and last enabled items
    win.dispatch("keydown", keyEvent("Home").event, true);
    expect(menu.getActive()).toBe(a);

    // Dynamically enable an item at the end to verify live querying
    const d = menu.bindFocus(makeMenuItem("menuitem"));
    items = [a, disabled, b, c, d];
    win.dispatch("keydown", keyEvent("End").event, true);
    expect(menu.getActive()).toBe(d);

    handle.destroy();
  });

  it("does not intercept Arrow, Home, or End keys when event.target is an interactive form control", () => {
    const win = fakeWindow();
    const a = makeMenuItem("menuitem");
    const b = makeMenuItem("menuitem");
    const items = [a, b];
    const menu = fakeMenuNode(() => items);
    items.forEach(menu.bindFocus);

    const handle = popover(menu.node, { menuKeyboard: true });
    a.focus.mockClear();
    b.focus.mockClear();

    const controls = [
      { nodeType: 1, tagName: "SELECT" },
      { nodeType: 1, tagName: "INPUT" },
      { nodeType: 1, tagName: "TEXTAREA" },
      { nodeType: 1, tagName: "DIV", isContentEditable: true },
    ];

    for (const target of controls) {
      for (const key of ["ArrowDown", "ArrowUp", "Home", "End"]) {
        const ev = keyEvent(key, { target });
        win.dispatch("keydown", ev.event, true);
        expect(ev.preventDefault).not.toHaveBeenCalled();
        expect(ev.stopPropagation).not.toHaveBeenCalled();
      }
    }
    expect(a.focus).not.toHaveBeenCalled();
    expect(b.focus).not.toHaveBeenCalled();
    handle.destroy();
  });

  it("dismisses on Escape and restores focus via restoreFocusTo and onEscape", () => {
    const win = fakeWindow();
    const items = [makeMenuItem("menuitem")];
    const menu = fakeMenuNode(() => items);
    items.forEach(menu.bindFocus);

    const openerFocus = vi.fn();
    const opener = { isConnected: true, focus: openerFocus } as unknown as HTMLElement;
    const onDismiss = vi.fn();
    const onEscape = vi.fn();

    const handle = popover(menu.node, {
      menuKeyboard: {
        restoreFocusTo: () => opener,
        onEscape,
      },
      onDismiss,
    });

    const esc = keyEvent("Escape");
    win.dispatch("keydown", esc.event, true);
    expect(esc.preventDefault).toHaveBeenCalledTimes(1);
    expect(esc.stopPropagation).toHaveBeenCalledTimes(1);
    expect(onDismiss).toHaveBeenCalledWith("escape");
    expect(openerFocus).toHaveBeenCalledTimes(1);
    expect(onEscape).toHaveBeenCalledTimes(1);
    handle.destroy();
  });

  it("respects focusOnOpen: false and preserves default popover behavior when menuKeyboard is omitted", () => {
    const win = fakeWindow();
    const a = makeMenuItem("menuitem");
    const b = makeMenuItem("menuitem");
    const items = [a, b];
    const menu = fakeMenuNode(() => items);
    items.forEach(menu.bindFocus);

    const noAutoFocus = popover(menu.node, { menuKeyboard: { focusOnOpen: false } });
    expect(a.focus).not.toHaveBeenCalled();
    noAutoFocus.destroy();

    const plain = popover(menu.node, { dismiss: { escape: "capture" } });
    const down = keyEvent("ArrowDown");
    win.dispatch("keydown", down.event, true);
    expect(down.preventDefault).not.toHaveBeenCalled();
    expect(a.focus).not.toHaveBeenCalled();
    plain.destroy();
  });

  it("stops intercepting keys as soon as popoverExit or outrostart begins, before destroy() runs", () => {
    const win = fakeWindow();
    const a = makeMenuItem("menuitem");
    const b = makeMenuItem("menuitem");
    const items = [a, b];
    const menu = fakeMenuNode(() => items);
    items.forEach(menu.bindFocus);

    const nodeListeners = new Map<string, EventListener[]>();
    (menu.node as unknown as { addEventListener: (t: string, h: EventListener) => void }).addEventListener = (
      type,
      handler,
    ) => {
      nodeListeners.set(type, [...(nodeListeners.get(type) ?? []), handler]);
    };
    (menu.node as unknown as { removeEventListener: (t: string, h: EventListener) => void }).removeEventListener = (
      type,
      handler,
    ) => {
      nodeListeners.set(
        type,
        (nodeListeners.get(type) ?? []).filter((h) => h !== handler),
      );
    };

    const onDismiss = vi.fn();
    const handle = popover(menu.node, { menuKeyboard: true, onDismiss });
    a.focus.mockClear();
    b.focus.mockClear();

    // Starting the exit transition deactivates listeners immediately while the node is still mounted.
    popoverExit(menu.node);

    const downWhileExiting = keyEvent("ArrowDown");
    win.dispatch("keydown", downWhileExiting.event, true);
    expect(downWhileExiting.preventDefault).not.toHaveBeenCalled();
    expect(downWhileExiting.stopPropagation).not.toHaveBeenCalled();
    expect(b.focus).not.toHaveBeenCalled();

    const escWhileExiting = keyEvent("Escape");
    win.dispatch("keydown", escWhileExiting.event, true);
    expect(escWhileExiting.preventDefault).not.toHaveBeenCalled();
    expect(onDismiss).not.toHaveBeenCalled();

    // A two-way transition that reverses its outro says so with introstart.
    for (const h of nodeListeners.get("introstart") ?? []) h({} as Event);
    const downAfterReopen = keyEvent("ArrowDown");
    win.dispatch("keydown", downAfterReopen.event, true);
    expect(downAfterReopen.preventDefault).toHaveBeenCalledTimes(1);
    expect(b.focus).toHaveBeenCalledTimes(1);

    // Custom outro transitions also deactivate via the standard Svelte outrostart event.
    for (const h of nodeListeners.get("outrostart") ?? []) h({} as Event);
    a.focus.mockClear();
    const downAfterOutroEvent = keyEvent("ArrowDown");
    win.dispatch("keydown", downAfterOutroEvent.event, true);
    expect(downAfterOutroEvent.preventDefault).not.toHaveBeenCalled();
    expect(a.focus).not.toHaveBeenCalled();

    handle.destroy();
  });

  it("listens again when the panel is reopened during its exit, which Svelte reports only by lifting inert", () => {
    const win = fakeWindow();
    const menu = fakeMenuNode(() => []);
    const onDismiss = vi.fn();
    const handle = popover(menu.node, { dismiss: { escape: "capture", pointer: "pointerdown" }, onDismiss });

    // transitions.js `out()`: inert first, then the transition function.
    menu.node.inert = true;
    popoverExit(menu.node);
    win.dispatch("keydown", keyEvent("Escape").event, true);
    expect(onDismiss).not.toHaveBeenCalled();

    // `in()` on an `out:`-only transition: inert is restored and no event is dispatched.
    menu.node.inert = false;
    win.dispatch("keydown", keyEvent("Escape").event, true);
    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(onDismiss).toHaveBeenLastCalledWith("escape");

    // And the exit that follows silences it again.
    menu.node.inert = true;
    popoverExit(menu.node);
    win.dispatch("keydown", keyEvent("Escape").event, true);
    expect(onDismiss).toHaveBeenCalledTimes(1);
    handle.destroy();
  });
});

describe("popover dialogKeyboard mode", () => {
  class FakeElement {
    nodeType = 1;
    focus = vi.fn(() => {
      doc.activeElement = this;
    });
    ownerDocument = doc;
    hasAttribute = () => false;
    getAttribute = () => null;
  }
  const doc: { activeElement: unknown; body: unknown } = { activeElement: null, body: { nodeType: 1 } };

  function fakeDialog(items: FakeElement[]) {
    doc.activeElement = doc.body;
    vi.stubGlobal("document", doc);
    vi.stubGlobal("HTMLElement", FakeElement);
    const node = Object.assign(fakeNode({ width: 180, height: 120 }, items), {
      ownerDocument: doc,
      hasAttribute: () => false,
      focus: vi.fn(),
      querySelectorAll: () => items,
    });
    return node as MeasurableNode & { focus: ReturnType<typeof vi.fn> };
  }

  const tab = (from: unknown, shiftKey = false) => ({
    key: "Tab",
    shiftKey,
    target: from,
    preventDefault: vi.fn(),
    stopPropagation: vi.fn(),
  });

  it("leaves focus and Tab alone unless a panel asks", () => {
    const win = fakeWindow();
    const items = [new FakeElement(), new FakeElement()];
    const handle = popover(fakeDialog(items), { dismiss: { escape: "capture" } });
    expect(doc.activeElement).toBe(doc.body);
    const event = tab(items[1]);
    win.dispatch("keydown", event, true);
    expect(event.preventDefault).not.toHaveBeenCalled();
    handle.destroy();
  });

  it("moves focus in once on open: to the asked-for element, else the first that takes it, else the panel", () => {
    fakeWindow();
    const items = [new FakeElement(), new FakeElement()];
    const asked: PopoverOptions = { dialogKeyboard: { initialFocus: () => items[1] as unknown as HTMLElement } };
    const handle = popover(fakeDialog(items), asked);
    expect(items[1].focus).toHaveBeenCalledTimes(1);
    handle.update(asked);
    expect(items[1].focus).toHaveBeenCalledTimes(1);
    handle.destroy();

    popover(fakeDialog(items), { dialogKeyboard: { initialFocus: () => null } }).destroy();
    expect(items[0].focus).toHaveBeenCalledTimes(1);

    const empty = fakeDialog([]);
    popover(empty, { dialogKeyboard: true }).destroy();
    expect(empty.focus).toHaveBeenCalledTimes(1);
    expect(empty.tabIndex).toBe(-1);
  });

  it("keeps Tab inside, takes it from the page, and leaves another surface's alone", () => {
    const win = fakeWindow();
    const items = [new FakeElement(), new FakeElement()];
    const handle = popover(fakeDialog(items), { dialogKeyboard: true });
    win.dispatch("keydown", tab(items[0], true), true);
    expect(doc.activeElement).toBe(items[1]);
    win.dispatch("keydown", tab(items[1]), true);
    expect(doc.activeElement).toBe(items[0]);

    doc.activeElement = doc.body;
    win.dispatch("keydown", tab(doc.body), true);
    expect(doc.activeElement).toBe(items[0]);

    const elsewhere = tab(new FakeElement());
    win.dispatch("keydown", elsewhere, true);
    expect(elsewhere.preventDefault).not.toHaveBeenCalled();
    handle.destroy();
  });

  it("closes on Escape without moving focus itself, so the site's own restore is the only one", () => {
    const win = fakeWindow();
    const items = [new FakeElement()];
    const onDismiss = vi.fn();
    const handle = popover(fakeDialog(items), { dialogKeyboard: true, onDismiss });
    win.dispatch("keydown", { ...tab(items[0]), key: "Escape" }, true);
    expect(onDismiss).toHaveBeenCalledExactlyOnceWith("escape");
    handle.destroy();
    expect(doc.activeElement).toBe(items[0]);
    expect(items[0].focus).toHaveBeenCalledTimes(1);
  });
});

describe("a popover of a page that is hidden", () => {
  /** Observers that a test sets off, as a browser does when a box changes and once at the start. */
  function observers() {
    const live = new Map<object, { run: () => void; on: unknown }>();
    vi.stubGlobal("ResizeObserver", class {
      constructor(private readonly run: () => void) {}
      observe(on: unknown) { live.set(this, { run: this.run, on }); }
      disconnect() { live.delete(this); }
    });
    return { report: (on: unknown) => { for (const one of [...live.values()]) if (one.on === on) one.run(); }, count: () => live.size };
  }
  function pageWithMenu() {
    const page = { boxes: 1, getClientRects: () => ({ length: page.boxes }) };
    const parent = { closest: (selector: string) => (selector === "[data-popover-page]" ? page : null) };
    return { page, node: Object.assign(fakeNode(), { parentElement: parent }) as unknown as MeasurableNode };
  }

  it("closes when the page loses its box, and not while it has one", () => {
    fakeWindow();
    const seen = observers(), { page, node } = pageWithMenu(), onDismiss = vi.fn();
    const handle = popover(node, { onDismiss });
    seen.report(page);
    expect(onDismiss).not.toHaveBeenCalled();
    page.boxes = 0;
    seen.report(page);
    expect(onDismiss.mock.calls).toEqual([["hidden"]]);
    handle.destroy();
    expect(seen.count()).toBe(0);
  });

  it("closes when it opens for a page that is hidden already, which WebKit's observer does not report", () => {
    fakeWindow();
    observers();
    const frames: Array<() => void> = [];
    Object.assign(window, { requestAnimationFrame: (run: () => void) => frames.push(run) });
    const { page, node } = pageWithMenu(), onDismiss = vi.fn();
    page.boxes = 0;
    popover(node, { onDismiss });
    expect(onDismiss, "a page that comes up in the same task keeps its menu").not.toHaveBeenCalled();
    for (const run of frames) run();
    expect(onDismiss.mock.calls).toEqual([["hidden"]]);
  });

  it("watches nothing for one outside every page", () => {
    fakeWindow();
    const seen = observers();
    popover(fakeNode(), {});
    expect(seen.count()).toBe(1);
  });

  it("has every page of the app marked that is hidden while another shows", () => {
    const app = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    const hidden = app.match(/<div[^>]*class:hidden=\{(?:(?:\$interfaceStore\.)?globalSurface !== |!fleetOpen)[^\n]*/g) ?? [];
    expect(hidden).toHaveLength(4);
    for (const root of hidden) expect(root).toContain(POPOVER_PAGE);
  });
});
