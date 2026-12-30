// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { defaultDropEffect, edgeStep, effectPermitted, installPageDragBridge, PageDataTransfer } from "./pageDrag";

/** Enough of an element for the bridge: events with a path up to the window, and nothing drawn. */
class FakeElement extends EventTarget {
  parentElement: FakeElement | null = null;
  isConnected = true;
  attributes = new Map<string, string>();
  style: Record<string, string> = {};
  scrollHeight = 0;
  clientHeight = 0;
  scrollWidth = 0;
  clientWidth = 0;
  constructor(readonly win: FakeWindow) {
    super();
  }
  getAttribute(name: string) {
    return this.attributes.get(name) ?? null;
  }
  setAttribute(name: string, value: string) {
    this.attributes.set(name, value);
  }
  removeAttribute(name: string) {
    this.attributes.delete(name);
  }
  getAttributeNames() {
    return [...this.attributes.keys()];
  }
  querySelectorAll() {
    return [];
  }
  cloneNode() {
    const copy = new FakeElement(this.win);
    copy.attributes = new Map(this.attributes);
    return copy;
  }
  getBoundingClientRect() {
    return { left: 0, top: 0, right: 100, bottom: 20, width: 100, height: 20 };
  }
  append(child: FakeElement) {
    child.parentElement = this;
  }
  remove() {
    this.win.ghosts -= 1;
  }
}

class FakeDragEvent extends Event {
  dataTransfer: PageDataTransfer | null = null;
  constructor(type: string, readonly init: DragEventInit) {
    super(type, init);
  }
}

class FakeWindow extends EventTarget {
  DragEvent = FakeDragEvent;
  under: FakeElement | null = null;
  ghosts = 0;
  document = {
    documentElement: Object.assign(new FakeElement(this), { dataset: {} as Record<string, string> }),
    body: new FakeElement(this),
    elementFromPoint: () => this.under,
    createElement: () => {
      this.ghosts += 1;
      return new FakeElement(this);
    },
  };
  /** Node reads `capture` from an options object only, where browsers also take the bare boolean. */
  override removeEventListener(type: string, listener: EventListener | null, options?: boolean | EventListenerOptions) {
    super.removeEventListener(type, listener, typeof options === "boolean" ? { capture: options } : options);
  }
  overflow = new Map<unknown, { overflowX: string; overflowY: string }>();
  getComputedStyle(el?: unknown) {
    return this.overflow.get(el) ?? { overflowX: "visible", overflowY: "visible" };
  }
}

function pointer(win: FakeWindow, type: string, init: Partial<PointerEvent> = {}) {
  const event = Object.assign(new Event(type, { cancelable: true }), { clientX: 50, clientY: 5, buttons: 1, ...init });
  win.dispatchEvent(event);
  return event;
}

describe("installPageDragBridge", () => {
  let win: FakeWindow;
  let row: FakeElement;
  let target: FakeElement;
  let heard: string[];
  let stop: () => void;

  const record = (el: FakeElement, name: string) => {
    for (const type of ["dragstart", "dragenter", "dragover", "dragleave", "drop", "dragend"]) {
      el.addEventListener(type, () => heard.push(`${name}:${type}`));
    }
  };
  /** The browser's own dragstart. Dispatched at the window with the row as its target, since these fakes have no tree. */
  const lift = (from: FakeElement = row) => {
    const event = Object.assign(new Event("dragstart", { cancelable: true }), { clientX: 1, clientY: 1 });
    Object.defineProperty(event, "target", { value: from });
    win.dispatchEvent(event);
    return event;
  };

  beforeEach(() => {
    vi.useFakeTimers();
    win = new FakeWindow();
    row = new FakeElement(win);
    row.setAttribute("draggable", "true");
    target = new FakeElement(win);
    heard = [];
    record(row, "row");
    record(target, "target");
    row.addEventListener("dragstart", (event) => {
      const transfer = (event as FakeDragEvent).dataTransfer!;
      transfer.setData("Text", "/repo/a.ts");
      transfer.effectAllowed = "copy";
    });
    const timerHost = {
      setTimeout: (handler: () => void, ms: number) => setTimeout(handler, ms),
      clearTimeout: (handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>),
      addEventListener: () => {},
      removeEventListener: () => {},
      isHidden: () => false,
    };
    stop = installPageDragBridge(win as unknown as Window, { isNative: () => true, timerHost });
  });
  afterEach(() => {
    stop();
    vi.useRealTimers();
  });

  const accept = () =>
    target.addEventListener("dragover", (event) => {
      event.preventDefault();
      (event as FakeDragEvent).dataTransfer!.dropEffect = "copy";
    });

  it("plays a whole drag from the pointer, in the browser's order", () => {
    accept();
    let dropped = "";
    target.addEventListener("drop", (event) => (dropped = (event as FakeDragEvent).dataTransfer!.getData("text/plain")));
    expect(lift().defaultPrevented).toBe(true);
    win.under = target;
    pointer(win, "pointermove");
    expect(win.document.documentElement.dataset.pageDrag).toBe("copy");
    pointer(win, "pointerup", { buttons: 0 });
    expect(dropped).toBe("/repo/a.ts");
    expect(heard).toEqual([
      "row:dragstart",
      "target:dragenter",
      "target:dragover",
      "target:dragover",
      "target:drop",
      "row:dragend",
    ]);
    expect(win.ghosts).toBe(0);
    expect(win.document.documentElement.dataset.pageDrag).toBeUndefined();
  });

  it("leaves a press that hardly moved to be the click it was", () => {
    accept();
    lift();
    win.under = target;
    pointer(win, "pointermove", { clientX: 5 });
    expect(pointer(win, "pointerup", { clientX: 5, buttons: 0 }).defaultPrevented).toBe(false);
    const click = new Event("click", { cancelable: true });
    win.dispatchEvent(click);
    expect(click.defaultPrevented).toBe(false);
    expect(heard).not.toContain("target:drop");
    expect(heard.at(-1)).toBe("row:dragend");
  });

  it("drops nothing on a target that did not accept", () => {
    lift();
    win.under = target;
    pointer(win, "pointermove");
    pointer(win, "pointerup", { buttons: 0 });
    expect(heard).not.toContain("target:drop");
    expect(heard.slice(-2)).toEqual(["target:dragleave", "row:dragend"]);
  });

  it("does not drop when the target answers with an effect the source forbids", () => {
    target.addEventListener("dragover", (event) => {
      event.preventDefault();
      (event as FakeDragEvent).dataTransfer!.dropEffect = "move";
    });
    lift();
    win.under = target;
    pointer(win, "pointermove");
    pointer(win, "pointerup", { buttons: 0 });
    expect(heard).not.toContain("target:drop");
  });

  it.each([
    ["Escape", () => win.dispatchEvent(Object.assign(new Event("keydown", { cancelable: true }), { key: "Escape" }))],
    ["the button released outside the window", () => pointer(win, "pointermove", { buttons: 0 })],
    ["the window losing focus", () => win.dispatchEvent(new Event("blur"))],
    ["teardown", () => stop()],
  ])("%s puts the drag back", (_name, end) => {
    accept();
    lift();
    win.under = target;
    pointer(win, "pointermove");
    end();
    expect(heard).not.toContain("target:drop");
    expect(heard.at(-1)).toBe("row:dragend");
    expect(win.ghosts).toBe(0);
  });

  it("goes on when a control loses focus to a pane that opened under the drag", () => {
    accept();
    lift();
    const blur = new Event("blur");
    Object.defineProperty(blur, "target", { value: target });
    win.dispatchEvent(blur);
    win.under = target;
    pointer(win, "pointermove");
    pointer(win, "pointerup", { buttons: 0 });
    expect(heard).toContain("target:drop");
  });

  it("keeps telling a target the pointer is resting on it", () => {
    accept();
    lift();
    win.under = target;
    pointer(win, "pointermove");
    const before = heard.length;
    vi.advanceTimersByTime(400);
    expect(heard.length - before).toBe(5);
  });

  it("starts nothing when the component refuses, or for what the browser drags itself", () => {
    const text = new FakeElement(win);
    expect(lift(text).defaultPrevented).toBe(false);
    row.addEventListener("dragstart", (event) => event.preventDefault());
    lift();
    win.under = target;
    pointer(win, "pointermove");
    expect(heard).toEqual(["row:dragstart"]);
  });

  it("asks whether it is needed as each drag starts", () => {
    stop();
    let needed = false;
    stop = installPageDragBridge(win as unknown as Window, { isNative: () => true, enabled: () => needed });
    expect(lift().defaultPrevented).toBe(false);
    needed = true;
    expect(lift().defaultPrevented).toBe(true);
  });
});

describe("drop effects", () => {
  it("offers and permits what effectAllowed says", () => {
    expect(defaultDropEffect("copyMove")).toBe("move");
    expect(defaultDropEffect("copy")).toBe("copy");
    expect(defaultDropEffect("none")).toBe("none");
    expect(effectPermitted("copyMove", "copy")).toBe(true);
    expect(effectPermitted("copy", "move")).toBe(false);
    expect(effectPermitted("all", "none")).toBe(false);
  });
});

describe("a strip whose wheel the page handles", () => {
  // `bindHorizontalWheel` makes it `overflow-x: hidden` on macOS. It still
  // scrolls, so a tab held at its edge must still pan it.
  it.each([
    ["overflow auto", "auto", false, true],
    ["hidden and page-scrolled", "hidden", true, true],
    ["only hidden", "hidden", false, false],
  ])("%s", (_name, overflowX, owned, pans) => {
    vi.useFakeTimers();
    const win = new FakeWindow();
    const tab = new FakeElement(win);
    tab.setAttribute("draggable", "true");
    const strip = Object.assign(new FakeElement(win), { scrollWidth: 900, clientWidth: 100, scrollBy: vi.fn() });
    if (owned) strip.setAttribute("data-gp-wheel-owned", "");
    strip.getBoundingClientRect = () => ({ left: 0, top: 0, right: 400, bottom: 20, width: 400, height: 20 });
    win.overflow.set(strip, { overflowX, overflowY: "hidden" });
    win.under = strip;
    strip.addEventListener("dragover", (e) => e.preventDefault());
    const timerHost = {
      setTimeout: (handler: () => void, ms: number) => setTimeout(handler, ms),
      clearTimeout: (handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>),
      addEventListener: () => {}, removeEventListener: () => {}, isHidden: () => false,
    };
    const stop = installPageDragBridge(win as unknown as Window, { isNative: () => true, timerHost });
    tab.addEventListener("dragstart", (e) => (e as FakeDragEvent).dataTransfer!.setData("Text", "tab"));
    const lift = Object.assign(new Event("dragstart", { cancelable: true }), { clientX: 200, clientY: 5 });
    Object.defineProperty(lift, "target", { value: tab });
    win.dispatchEvent(lift);
    pointer(win, "pointermove", { clientX: 398 });
    vi.advanceTimersByTime(400);
    expect(strip.scrollBy.mock.calls.length > 0).toBe(pans);
    if (pans) expect(strip.scrollBy.mock.calls[0][0]).toBeGreaterThan(0);
    stop();
    vi.useRealTimers();
  });
});

describe("edgeStep", () => {
  it("scrolls near an edge, and not in a box too short to have a middle", () => {
    expect(edgeStep(5, 0, 300)).toBeLessThan(0);
    expect(edgeStep(295, 0, 300)).toBeGreaterThan(0);
    expect(edgeStep(150, 0, 300)).toBe(0);
    expect(edgeStep(5, 0, 60)).toBe(0);
  });
});
