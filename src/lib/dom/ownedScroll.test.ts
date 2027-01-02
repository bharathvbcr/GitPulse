// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GESTURE_GAP_MS, keyScrollLeft, keyScrollTarget, MIN_THUMB_PX, selectionStep, ownScroll, scrollForThumb, thumbFor } from "./ownedScroll";

/** Enough of a scrolling element: a clamped position, a parent, and bubbling by hand. */
class Box {
  #top = 0;
  #left = 0;
  /** Sideways: this wide inside a view 100 across. */
  scrollWidth = 100;
  readonly clientWidth = 100;
  parentElement: Box | null = null;
  attributes = new Set<string>();
  listeners = new Map<string, Set<(event: unknown) => void>>();
  matches = "";
  constructor(readonly clientHeight = 100, readonly scrollHeight = 100, readonly overflowY = "auto") {}
  get scrollTop() { return this.#top; }
  set scrollTop(to: number) { this.#top = Math.min(this.scrollHeight - this.clientHeight, Math.max(0, to)); }
  get scrollLeft() { return this.#left; }
  set scrollLeft(to: number) { this.#left = Math.min(this.scrollWidth - this.clientWidth, Math.max(0, to)); }
  getBoundingClientRect() { return { top: 0, left: 0 }; }
  inside(parent: Box) { this.parentElement = parent; return this; }
  contains(other: Box | null) { for (let n = other; n; n = n.parentElement) if (n === this) return true; return false; }
  getAttribute(name: string) { return this.attributes.has(name) ? "" : null; }
  toggleAttribute(name: string, on: boolean) { if (on) this.attributes.add(name); else this.attributes.delete(name); return on; }
  closest(selector: string) { return this.matches && selector.includes(this.matches) ? this : null; }
  addEventListener(type: string, fn: (event: unknown) => void) { this.listeners.set(type, (this.listeners.get(type) ?? new Set()).add(fn)); }
  removeEventListener(type: string, fn: (event: unknown) => void) {
    this.listeners.get(type)?.delete(fn);
    if (this.listeners.get(type)?.size === 0) this.listeners.delete(type);
  }
  /** One document for all, reached by bubbling past the last parent. */
  get ownerDocument() { return page; }
  isConnected = true;
  own(axis: "x" | "y" = "y") { return ownScroll(this as unknown as HTMLElement, axis, true); }
}

const heardByPage = new Map<string, Set<(event: unknown) => void>>();
const page = {
  body: null as Box | null,
  documentElement: null as Box | null,
  addEventListener(type: string, fn: (event: unknown) => void) { heardByPage.set(type, (heardByPage.get(type) ?? new Set()).add(fn)); },
  removeEventListener(type: string, fn: (event: unknown) => void) { heardByPage.get(type)?.delete(fn); },
};

function fire(type: string, target: Box, init: Record<string, unknown>) {
  const event = {
    target, cancelable: true, defaultPrevented: false, deltaX: 0, deltaY: 0, deltaMode: 0, timeStamp: clock,
    ctrlKey: false, metaKey: false, altKey: false, shiftKey: false,
    preventDefault() { event.defaultPrevented ||= event.cancelable; }, ...init,
  };
  for (let n: Box | null = target; n; n = n.parentElement) n.listeners.get(type)?.forEach((fn) => fn(event));
  heardByPage.get(type)?.forEach((fn) => fn({ ...event, currentTarget: page }));
  return event;
}
let clock = 0;
const wheel = (target: Box, deltaY: number, init = {}) => fire("wheel", target, { deltaY, ...init });
const later = () => { clock += GESTURE_GAP_MS + 1; };

beforeEach(() => {
  later();
  vi.useFakeTimers();
  vi.stubGlobal("Element", Box);
  vi.stubGlobal("getComputedStyle", (el: Box) => ({ overflowX: "visible", overflowY: el.overflowY }));
});
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

describe("ownScroll", () => {
  it("does nothing off macOS", () => {
    const list = new Box(100, 1000);
    ownScroll(list as unknown as HTMLElement, "y", false);
    expect(list.attributes.size + list.listeners.size).toBe(0);
  });

  it("scrolls, claims the event, and gives everything back when it stops", () => {
    const list = new Box(100, 1000);
    const stop = list.own();
    expect(list.attributes.has("data-gp-wheel-owned-y")).toBe(true);
    expect(wheel(list, 30).defaultPrevented).toBe(true);
    expect(wheel(list, 1, { deltaMode: 1 }).defaultPrevented).toBe(true);
    expect(list.scrollTop).toBe(70);
    stop();
    expect(list.attributes.size + list.listeners.size).toBe(0);
  });

  it("leaves pinches, sideways swipes, nonsense and claimed events alone", () => {
    const list = new Box(100, 1000);
    list.own();
    for (const init of [{ ctrlKey: true }, { metaKey: true }, { deltaX: 40 }, { deltaY: Number.NaN }, { defaultPrevented: true }]) {
      wheel(list, 30, init);
    }
    expect(list.scrollTop).toBe(0);
  });

  it("holds a fling at a list's end, then lets the next gesture scroll the panel", () => {
    const panel = new Box(100, 1000);
    const list = new Box(100, 150).inside(panel);
    panel.own(); list.own();
    for (let i = 0; i < 5; i++) { wheel(list, 40); clock += 10; }
    expect([list.scrollTop, panel.scrollTop]).toEqual([50, 0]);
    later();
    wheel(list, 40);
    expect(panel.scrollTop).toBe(40);
  });

  it("keeps scrolling the panel when a list slides under the pointer", () => {
    const panel = new Box(100, 1000);
    const list = new Box(100, 500).inside(panel);
    panel.own(); list.own();
    wheel(panel, 40);
    clock += 10;
    wheel(list, 40);
    expect([list.scrollTop, panel.scrollTop]).toEqual([0, 80]);
  });

  it("leaves the wheel to a natively scrolled box inside it while that box has room", () => {
    const panel = new Box(100, 1000);
    const text = new Box(20, 60).inside(panel);
    panel.own();
    expect(wheel(text, 30).defaultPrevented).toBe(false);
    expect(panel.scrollTop).toBe(0);
    text.scrollTop = 40;
    wheel(text, 30);
    expect(panel.scrollTop).toBe(30);
  });

  it("leaves a gesture it can't stop to the native box around it, until that box has no room", () => {
    const outer = new Box(100, 1000);
    const list = new Box(100, 500).inside(outer);
    list.own();
    list.scrollTop = 400;
    // At its end the list declines, so WebKit scrolls the box around it and keeps the gesture.
    expect(wheel(list, 40).defaultPrevented).toBe(false);
    clock += 10;
    outer.scrollTop = 40;
    wheel(list, -30, { cancelable: false });
    expect(list.scrollTop).toBe(400);
    outer.scrollTop = 0;
    wheel(list, -30, { cancelable: false });
    expect(list.scrollTop).toBe(370);
  });

  it("scrolls for a gesture it can't stop when nothing native would, and only once", () => {
    const panel = new Box(100, 1000).inside(new Box(100, 1000, "visible"));
    const list = new Box(100, 150).inside(panel);
    panel.own(); list.own();
    // The second one brings the list to its end; the panel must not take that too.
    for (let i = 0; i < 2; i++) wheel(list, 30, { cancelable: false });
    expect([list.scrollTop, panel.scrollTop]).toEqual([50, 0]);
  });

  it("scrolls by key, innermost box first and once", () => {
    const panel = new Box(100, 1000);
    const list = new Box(100, 1000).inside(panel);
    panel.own(); list.own();
    fire("keydown", list, { key: "End" });
    vi.runAllTimers();
    expect([list.scrollTop, panel.scrollTop]).toEqual([900, 0]);
    fire("keydown", list, { key: "PageDown" });
    vi.runAllTimers();
    expect(panel.scrollTop).toBe(87.5);
  });

  it("leaves keys that a field, a button or a later listener uses", () => {
    const list = new Box(100, 1000);
    list.own();
    const field = new Box().inside(list), button = new Box().inside(list);
    field.matches = "input"; button.matches = "button";
    fire("keydown", field, { key: "End" });
    fire("keydown", button, { key: " " });
    // A window listener cancels it after this one has run.
    fire("keydown", list, { key: "ArrowDown" }).defaultPrevented = true;
    vi.runAllTimers();
    expect(list.scrollTop).toBe(0);
    fire("keydown", button, { key: "PageDown" });
    vi.runAllTimers();
    expect(list.scrollTop).toBe(87.5);
  });
});

describe("scroll keys with nothing focused", () => {
  let list: Box, row: Box, body: Box;
  const press = (target: Box) => fire("mousedown", target, { button: 1 });
  const key = (name: string, init = {}) => { fire("keydown", body, { key: name, ...init }); vi.runAllTimers(); };

  beforeEach(() => {
    body = new Box();
    page.body = body;
    list = new Box(100, 1000).inside(body);
    list.scrollWidth = 400;
    row = new Box().inside(list);
  });

  it("scroll the list pressed last, both ways, after its row has gone", () => {
    list.own("y"); list.own("x");
    key("PageDown");
    expect(list.scrollTop).toBe(0);
    press(row);
    row.parentElement = null;
    key("PageDown");
    key("ArrowRight");
    expect([list.scrollTop, list.scrollLeft]).toEqual([87.5, 40]);
  });

  it("move only the innermost list, and the one around it once that is at its end", () => {
    const panel = new Box(100, 1000).inside(body);
    list.inside(panel);
    list.own(); panel.own();
    press(row);
    key("End");
    expect([list.scrollTop, panel.scrollTop]).toEqual([900, 0]);
    key("ArrowDown");
    expect([list.scrollTop, panel.scrollTop]).toEqual([900, 40]);
  });

  it("are left alone after a press elsewhere, in a hidden or removed list, and when claimed", () => {
    list.own();
    press(row);
    key("End", { defaultPrevented: true });
    list.isConnected = false;
    key("End");
    list.isConnected = true;
    press(new Box().inside(body));
    key("End");
    const hidden = new Box(0, 1000).inside(body);
    hidden.own();
    press(hidden);
    key("End");
    expect([list.scrollTop, hidden.scrollTop]).toEqual([0, 0]);
  });

  it("are not taken from something that has the focus", () => {
    list.own();
    press(row);
    fire("keydown", new Box().inside(body), { key: "End" });
    vi.runAllTimers();
    expect(list.scrollTop).toBe(0);
  });

  it("cost a page nothing once its last list is gone", () => {
    const before = heardByPage.get("keydown")?.size ?? 0;
    const elsewhere = { ...page, heard: new Set<string>(),
      addEventListener(type: string) { this.heard.add(type); }, removeEventListener(type: string) { this.heard.delete(type); } };
    Object.defineProperty(list, "ownerDocument", { value: elsewhere });
    const stops = [list.own("y"), list.own("x")];
    expect([...elsewhere.heard].sort()).toEqual(["keydown", "mousedown"]);
    stops[0]();
    expect(elsewhere.heard.size).toBe(2);
    stops[1]();
    expect([elsewhere.heard.size, heardByPage.get("keydown")?.size ?? 0]).toEqual([0, before]);
  });
});

describe("keyScrollTarget", () => {
  const box = { scrollTop: 500, clientHeight: 100, scrollHeight: 1000 };
  const key = (name: string, mods = {}) =>
    keyScrollTarget({ key: name, shiftKey: false, metaKey: false, altKey: false, ctrlKey: false, ...mods }, box);
  it.each([
    ["ArrowUp", {}, 460], ["ArrowDown", {}, 540], [" ", { shiftKey: true }, 412.5], ["Home", {}, 0], ["End", {}, 900],
    ["ArrowUp", { metaKey: true }, 0], ["ArrowDown", { metaKey: true }, 900],
    ["Home", { metaKey: true }, null], ["ArrowDown", { altKey: true }, null], ["a", {}, null],
  ])("%s %o -> %s", (name, mods, to) => expect(key(name, mods)).toBe(to));
});

describe("the drawn scrollbar", () => {
  it("is absent when everything fits or nothing is measured", () => {
    expect(thumbFor(0, 100, 100)).toBeNull();
    expect(thumbFor(0, 0, 500)).toBeNull();
    expect(thumbFor(0, Number.NaN, 500)).toBeNull();
  });
  it("spans the track, stays grabbable, and clamps", () => {
    expect(thumbFor(0, 100, 400)).toEqual({ start: 0, length: 25 });
    expect(thumbFor(300, 100, 400)).toEqual({ start: 75, length: 25 });
    expect(thumbFor(9_999, 100, 400)!.start).toBe(75);
    expect(thumbFor(0, 100, 1_000_000)!.length).toBe(MIN_THUMB_PX);
  });
  it("puts the content where the thumb is dragged", () => {
    for (const [view, content] of [[100, 400], [300, 90_000], [20, 500]]) {
      for (const share of [0, 0.3, 1]) {
        const top = share * (content - view);
        const thumb = thumbFor(top, view, content)!;
        expect(scrollForThumb(thumb.start, view, content)).toBeCloseTo(view > MIN_THUMB_PX ? top : 0, 5);
      }
    }
  });
  it("takes the native scroll away only from a box the page scrolls, on macOS", () => {
    const css = readFileSync(new URL("../../app.css", import.meta.url), "utf8");
    expect(css).toMatch(/html\.macos \[data-gp-wheel-owned-y\] \{\s*overflow-y: hidden;/);
  });
});

describe("a list that scrolls both ways", () => {
  function wide() {
    const list = new Box(100, 1000);
    list.scrollWidth = 400;
    list.own("y");
    list.own("x");
    return list;
  }

  it("moves only the way the gesture mostly goes, and claims it", () => {
    const list = wide();
    expect([...list.attributes].sort()).toEqual(["data-gp-wheel-owned", "data-gp-wheel-owned-y"]);
    expect(wheel(list, 30, { deltaX: 12 }).defaultPrevented).toBe(true);
    expect([list.scrollTop, list.scrollLeft]).toEqual([30, 0]);
    expect(wheel(list, -4, { deltaX: 50 }).defaultPrevented).toBe(true);
    expect([list.scrollTop, list.scrollLeft]).toEqual([30, 50]);
    // A list as wide as its box has nothing to claim sideways.
    later();
    const narrow = new Box(100, 1000);
    narrow.own("x");
    expect(wheel(narrow, 0, { deltaX: 50 }).defaultPrevented).toBe(false);
  });

  it("answers the sideways keys only sideways", () => {
    const list = wide();
    const key = (name: string, more = {}) => keyScrollLeft({ key: name, shiftKey: false, metaKey: false, altKey: false, ctrlKey: false, ...more }, list);
    expect([key("ArrowRight"), key("ArrowLeft"), key("ArrowDown")]).toEqual([40, 0, null]);
    expect(key("ArrowRight", { metaKey: true })).toBeNull();
    list.scrollLeft = 290;
    expect(key("ArrowRight")).toBe(300);
  });
});

describe("a selection dragged past the edge", () => {
  const heard = new Map<string, (event: unknown) => void>();
  let selected = true;
  let list: Box;
  const move = (clientY: number, buttons = 1) => heard.get("mousemove")?.({ clientX: 10, clientY, buttons });
  const frames = (count: number) => vi.advanceTimersByTime(count * 16);

  beforeEach(() => {
    heard.clear();
    selected = true;
    vi.stubGlobal("window", {
      addEventListener: (type: string, fn: (event: unknown) => void) => heard.set(type, fn),
      removeEventListener: (type: string) => heard.delete(type),
    });
    vi.stubGlobal("document", {});
    vi.stubGlobal("requestAnimationFrame", (fn: () => void) => setTimeout(fn, 16));
    vi.stubGlobal("cancelAnimationFrame", (id: number) => clearTimeout(id));
    list = new Box(100, 1000);
    vi.stubGlobal("getSelection", () => ({ isCollapsed: !selected, anchorNode: list }));
    list.own();
  });

  it("scrolls while it is held there, and stops on release", () => {
    fire("mousedown", list, { button: 0, clientX: 10, clientY: 50 });
    move(90);
    frames(5);
    expect(list.scrollTop).toBe(0);
    move(130);
    frames(5);
    const held = list.scrollTop;
    expect(held).toBeCloseTo(5 * selectionStep(30), 5);
    heard.get("mouseup")?.({});
    frames(5);
    expect([list.scrollTop, heard.size]).toEqual([held, 0]);
  });

  it("leaves a press that selects nothing alone, and one whose release was missed", () => {
    selected = false;
    fire("mousedown", list, { button: 0, clientX: 10, clientY: 50 });
    move(130);
    frames(5);
    expect(list.scrollTop).toBe(0);
    selected = true;
    move(130, 0);
    frames(5);
    expect([list.scrollTop, heard.size]).toEqual([0, 0]);
  });

  it("is followed by the innermost list only", () => {
    const panel = new Box(100, 1000);
    panel.own();
    list.inside(panel);
    fire("mousedown", list, { button: 0, clientX: 10, clientY: 50 });
    move(130);
    frames(3);
    expect(list.scrollTop).toBeGreaterThan(0);
    expect(panel.scrollTop).toBe(0);
  });
});
