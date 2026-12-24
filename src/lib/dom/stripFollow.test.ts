// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { followStrip, HAND_FRAMES } from "./stripFollow";

describe("followStrip", () => {
  let frames: Map<number, FrameRequestCallback>;

  beforeEach(() => {
    frames = new Map();
    let next = 0;
    vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
      next += 1;
      frames.set(next, cb);
      return next;
    });
    vi.stubGlobal("cancelAnimationFrame", (id: number) => frames.delete(id));
  });
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  function strip() {
    const scroller = new EventTarget();
    const host = new EventTarget();
    const again = vi.fn();
    const follow = followStrip(scroller, host, again);
    return {
      follow,
      again,
      input: (type: string, more: object = {}) => host.dispatchEvent(Object.assign(new Event(type), more)),
      scroll: () => scroller.dispatchEvent(new Event("scroll")),
      frame: (count = 1) => {
        for (let i = 0; i < count; i += 1) {
          const due = [...frames.values()];
          frames.clear();
          for (const cb of due) cb(0);
        }
      },
    };
  }

  it("brings the active item back when the browser moved the strip", () => {
    // CI, 2026-12-23: the tabs got narrower and wider again within one frame. The browser had pushed the
    // strip back to its shorter end, and the tab was out of view at its new place and at its old one.
    const { follow, scroll } = strip();
    follow.revealed();
    scroll();
    expect(follow.strayed(false)).toBe(true);
  });

  it("does not pull the strip back between a click and the scroll it asked for", () => {
    // WebView2, 2026-12-23: the scroll button's glide started some frames after the click. A tab had got wider
    // in between and pushed the active one out of view; bringing that back ended the glide before it began.
    const { follow, again, input, scroll, frame } = strip();
    follow.revealed();
    input("click");
    expect(follow.strayed(false)).toBe(false);
    frame(HAND_FRAMES - 1);
    scroll();
    expect(follow.strayed(false)).toBe(false);
    frame(HAND_FRAMES * 3);
    expect(again).not.toHaveBeenCalled();
    expect(follow.strayed(false)).toBe(false);
  });

  it("still follows when a title pushes the item out right after a click that scrolled nothing, once no scroll came", () => {
    const { follow, again, input, frame } = strip();
    input("click");
    expect(follow.strayed(false)).toBe(false);
    frame(HAND_FRAMES - 1);
    expect(again).not.toHaveBeenCalled();
    frame();
    expect(again).toHaveBeenCalledTimes(1);
    expect(follow.strayed(false)).toBe(true);
    follow.revealed();
    frame(HAND_FRAMES * 3);
    expect(again).toHaveBeenCalledTimes(1);
  });

  it("does not ask again when the item is back in view, was revealed, or the strip is gone", () => {
    for (const settle of [(s: ReturnType<typeof strip>) => s.follow.strayed(true), (s: ReturnType<typeof strip>) => s.follow.revealed(), (s: ReturnType<typeof strip>) => s.follow.stop()]) {
      const one = strip();
      one.input("click");
      one.follow.strayed(false);
      settle(one);
      one.frame(HAND_FRAMES * 3);
      expect(one.again).not.toHaveBeenCalled();
    }
  });

  it("leaves a strip the person scrolled away, whatever moves it afterwards", () => {
    const { follow, input, scroll, frame } = strip();
    input("wheel");
    scroll();
    expect(follow.strayed(false)).toBe(false);
    frame(HAND_FRAMES * 3);
    scroll();
    expect(follow.strayed(false)).toBe(false);
  });

  it.each(["wheel", "touchmove", "pointerdown", "click", "keydown", "focusin", "dragover"])("takes a scroll after %s for the person's", (type) => {
    const { follow, input, scroll } = strip();
    input(type);
    scroll();
    expect(follow.strayed(false)).toBe(false);
  });

  it("takes a pointer that moves for the person's only while a button is held", () => {
    const passing = strip();
    passing.input("pointermove", { buttons: 0 });
    passing.scroll();
    expect(passing.follow.strayed(false)).toBe(true);
    const dragging = strip();
    dragging.input("pointermove", { buttons: 1 });
    dragging.scroll();
    expect(dragging.follow.strayed(false)).toBe(false);
  });

  it("keeps a long smooth scroll the person's to its end, however many frames it takes", () => {
    const { follow, input, scroll, frame } = strip();
    input("click");
    frame(HAND_FRAMES - 1);
    for (let i = 0; i < HAND_FRAMES * 5; i += 1) {
      scroll();
      expect(follow.strayed(true)).toBe(false);
      frame();
    }
    scroll();
    expect(follow.strayed(false)).toBe(false);
  });

  it("does not put a scroll down to an input long past", () => {
    const { follow, input, scroll, frame } = strip();
    input("wheel");
    frame(HAND_FRAMES);
    expect(frames.size).toBe(0);
    scroll();
    expect(follow.strayed(false)).toBe(true);
  });

  it("follows again once the item is back in view, or was brought there", () => {
    const back = strip();
    back.input("wheel");
    back.scroll();
    expect(back.follow.strayed(false)).toBe(false);
    back.scroll();
    expect(back.follow.strayed(true)).toBe(false);
    back.frame(HAND_FRAMES);
    expect(back.follow.strayed(false)).toBe(true);

    // The click that chose another tab does not claim the browser's next push.
    const chosen = strip();
    chosen.input("click");
    chosen.follow.revealed();
    chosen.scroll();
    expect(chosen.follow.strayed(false)).toBe(true);
  });

  it("leaves no listener and no frame behind", () => {
    const { follow, input, scroll } = strip();
    input("wheel");
    follow.stop();
    expect(frames.size).toBe(0);
    input("wheel");
    scroll();
    expect(frames.size).toBe(0);
    expect(follow.strayed(false)).toBe(true);
  });
});
