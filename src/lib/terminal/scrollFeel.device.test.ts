// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  GESTURE_GAP_MS,
  SMOOTH_SCROLL_MS,
  SUBROW_SETTLE_MS,
  WHEEL_LOG_LIMIT,
  createGestureClassifier,
  createScrollFeel,
  createWheelLog,
  glideDuration,
  isWheelNotch,
  scrollFeelOptions,
  subRowOffsetPx,
  type ScrollGuardTerminal,
  type WheelSample,
} from "./scrollFeel";
import { WHEEL_DEBUG_KEY, WHEEL_LOG_GLOBAL, wheelDiagnostic } from "./wheelDiagnostic";

afterEach(() => vi.unstubAllGlobals());

describe("isWheelNotch", () => {
  it("takes a legacy wheelDeltaY that is a non-zero multiple of 120 for a notch", () => {
    expect(isWheelNotch({ deltaY: -100, deltaMode: 0, wheelDeltaY: 120 })).toBe(true);
    expect(isWheelNotch({ deltaY: -300, deltaMode: 0, wheelDeltaY: 360 })).toBe(true);
  });

  it("takes a line-mode event for a notch", () => {
    expect(isWheelNotch({ deltaY: -3, deltaMode: 1 })).toBe(true);
  });

  it("does not take trackpad deltas for a notch: fractional, not a multiple of a notch, or sub-pixel", () => {
    expect(isWheelNotch({ deltaY: -12.5, deltaMode: 0, wheelDeltaY: 37.5 })).toBe(false);
    expect(isWheelNotch({ deltaY: -13, deltaMode: 0, wheelDeltaY: 39 })).toBe(false);
    expect(isWheelNotch({ deltaY: -0.1, deltaMode: 0, wheelDeltaY: 120 })).toBe(false);
    expect(isWheelNotch({ deltaY: -0.4, deltaMode: 1 })).toBe(false);
    expect(isWheelNotch({ deltaY: 0, deltaMode: 0, wheelDeltaY: 0 })).toBe(false);
    expect(isWheelNotch({ deltaY: Number.NaN })).toBe(false);
  });

  it("falls back to a whole-number deltaY only where the legacy field does not exist", () => {
    expect(isWheelNotch({ deltaY: -100 })).toBe(true);
    expect(isWheelNotch({ deltaY: -12.5 })).toBe(false);
  });
});

describe("the gesture classifier", () => {
  const notch = { deltaY: -100, deltaMode: 0, wheelDeltaY: 120 };
  const finger = { deltaY: -12.5, deltaMode: 0, wheelDeltaY: 37.5 };

  it("decides at the first event after a pause and keeps the class for the gesture", () => {
    const classify = createGestureClassifier();
    expect(classify(notch, 0).gestureNotch).toBe(true);
    expect(classify(notch, 70).gestureNotch).toBe(true);
    expect(classify(finger, 1000).gestureNotch).toBe(false);
  });

  it("lets one non-notch event end the notch class for the rest of the gesture, until a pause", () => {
    const classify = createGestureClassifier();
    classify(notch, 0);
    expect(classify(finger, 10).gestureNotch).toBe(false);
    expect(classify(notch, 20).gestureNotch).toBe(false);
    expect(classify(notch, 20 + GESTURE_GAP_MS + 1).gestureNotch).toBe(true);
  });

  it("reports what the event carried, for the diagnostic", () => {
    const sample = createGestureClassifier()({ ...notch, deltaMode: 0 }, 5);
    expect(sample).toEqual({ at: 5, deltaY: -100, wheelDeltaY: 120, deltaMode: 0, notch: true, gestureNotch: true });
    expect(createGestureClassifier()({ deltaY: -100 }, 0).wheelDeltaY).toBeNull();
  });
});

describe("the wheel log", () => {
  it("keeps the last WHEEL_LOG_LIMIT samples", () => {
    const log = createWheelLog();
    const classify = createGestureClassifier();
    for (let i = 0; i < WHEEL_LOG_LIMIT + 7; i += 1) log.push(classify({ deltaY: -100, wheelDeltaY: 120 }, i));
    expect(log.samples()).toHaveLength(WHEEL_LOG_LIMIT);
    expect(log.samples()[0].at).toBe(7);
  });
});

describe("reduced motion and the setting", () => {
  const media = (matches: boolean) => {
    const listeners = new Set<() => void>();
    const list = {
      matches,
      media: "(prefers-reduced-motion: reduce)",
      addEventListener: (_type: string, fn: () => void) => listeners.add(fn),
      removeEventListener: (_type: string, fn: () => void) => listeners.delete(fn),
    };
    return { list, listeners, flip(next: boolean) { list.matches = next; for (const fn of [...listeners]) fn(); } };
  };

  it("sets the glide to 0 when motion is reduced or the setting is off", () => {
    vi.stubGlobal("matchMedia", () => ({ matches: true }));
    expect(glideDuration(true)).toBe(0);
    expect(scrollFeelOptions(true).smoothScrollDuration).toBe(0);
    vi.unstubAllGlobals();
    expect(glideDuration(true)).toBe(SMOOTH_SCROLL_MS);
    expect(glideDuration(false)).toBe(0);
  });

  function open(options: { smoothScrollDuration?: number }, enabled: () => boolean) {
    const listeners: Array<(event: WheelEvent) => void> = [];
    const element = {
      addEventListener: (_t: string, fn: (event: WheelEvent) => void) => listeners.push(fn),
      removeEventListener: (_t: string, fn: (event: WheelEvent) => void) => { listeners.splice(listeners.indexOf(fn), 1); },
    } as unknown as HTMLElement;
    const moved: number[] = [];
    const terminal: ScrollGuardTerminal = {
      element, options, modes: { mouseTrackingMode: "none" }, buffer: { active: { viewportY: 50, baseY: 50, type: "normal" } },
      scrollLines: (n) => moved.push(n),
    };
    const samples: WheelSample[] = [];
    const feel = createScrollFeel(terminal, { enabled, onSample: (s) => samples.push(s) });
    const send = (event: { deltaY: number; deltaMode?: number; wheelDeltaY?: number }, at: number) => listeners.forEach((fn) => fn({ timeStamp: at, ...event } as WheelEvent));
    return { feel, send, moved, samples, listeners };
  }

  it("follows the preference live and removes its listeners on teardown", () => {
    const query = media(false);
    vi.stubGlobal("matchMedia", () => query.list);
    const options = { smoothScrollDuration: SMOOTH_SCROLL_MS };
    const { feel, listeners } = open(options, () => true);
    expect(query.listeners.size).toBe(1);
    query.flip(true);
    expect(options.smoothScrollDuration).toBe(0);
    query.flip(false);
    expect(options.smoothScrollDuration).toBe(SMOOTH_SCROLL_MS);
    feel.detach();
    expect(query.listeners.size).toBe(0);
    expect(listeners).toHaveLength(0);
  });

  it("applies the setting on refresh and keeps the guard quiet while it is off", () => {
    let on = true;
    const options = { smoothScrollDuration: SMOOTH_SCROLL_MS };
    const { feel, send, moved } = open(options, () => on);
    on = false;
    feel.refresh();
    expect(options.smoothScrollDuration).toBe(0);
    send({ deltaY: -100, wheelDeltaY: 120, deltaMode: 0 }, 0);
    expect(moved).toEqual([]);
    on = true;
    feel.refresh();
    expect(options.smoothScrollDuration).toBe(SMOOTH_SCROLL_MS);
  });
});

describe("the glide follows the device, and the guard follows the glide", () => {
  const notch = { deltaY: -100, deltaMode: 0, wheelDeltaY: 120 };
  const finger = { deltaY: -12.5, deltaMode: 0, wheelDeltaY: 37.5 };

  function rig() {
    const writes: number[] = [];
    let duration: number | undefined = SMOOTH_SCROLL_MS;
    const options = { get smoothScrollDuration() { return duration; }, set smoothScrollDuration(value: number | undefined) { writes.push(value ?? -1); duration = value; } };
    const listeners: Array<(event: WheelEvent) => void> = [];
    const element = { addEventListener: (_t: string, fn: (event: WheelEvent) => void) => listeners.push(fn), removeEventListener: () => {} } as unknown as HTMLElement;
    const moved: number[] = [];
    const buffer = { viewportY: 50, baseY: 50, type: "normal" as const };
    createScrollFeel({ element, options, modes: { mouseTrackingMode: "none" }, buffer: { active: buffer }, scrollLines: (n) => { moved.push(n); buffer.viewportY += n; } });
    return { writes, moved, send: (event: object, at: number) => listeners.forEach((fn) => fn({ timeStamp: at, ...event } as WheelEvent)), get duration() { return duration; } };
  }

  it("never touches the duration or the view for a trackpad beyond switching the glide off once", () => {
    const r = rig();
    for (let at = 0; at < 600; at += 8) r.send(finger, at);
    expect(r.moved).toEqual([]);
    expect(r.writes).toEqual([0]);
    expect(r.duration).toBe(0);
  });

  it("switches the glide on once when the device changes to a wheel, and does not write per event", () => {
    const r = rig();
    r.send(finger, 0);
    expect(r.writes).toEqual([0]);
    for (let at = 1000; at < 1000 + 70 * 20; at += 70) r.send(notch, at);
    // 0 -> (guard: already 0, no toggle) -> 150, then nothing for the other 19 events.
    expect(r.writes).toEqual([0, SMOOTH_SCROLL_MS]);
    expect(r.moved).toEqual([-1]);
    expect(r.duration).toBe(SMOOTH_SCROLL_MS);
  });

  it("a sub-pixel trackpad event at the bottom does not move the view", () => {
    const r = rig();
    r.send({ deltaY: -0.1, deltaMode: 0, wheelDeltaY: -0.3 }, 0);
    expect(r.moved).toEqual([]);
  });

  it("caches reduced-motion instead of calling matchMedia on every wheel event", () => {
    let matchMediaCalls = 0;
    const listeners = new Set<() => void>();
    const list = {
      matches: false,
      media: "(prefers-reduced-motion: reduce)",
      addEventListener: (_type: string, fn: () => void) => listeners.add(fn),
      removeEventListener: (_type: string, fn: () => void) => listeners.delete(fn),
    };
    vi.stubGlobal("matchMedia", () => {
      matchMediaCalls += 1;
      return list;
    });
    const wheelListeners: Array<(event: WheelEvent) => void> = [];
    const element = {
      addEventListener: (_t: string, fn: (event: WheelEvent) => void) => wheelListeners.push(fn),
      removeEventListener: () => {},
    } as unknown as HTMLElement;
    const options = { smoothScrollDuration: SMOOTH_SCROLL_MS };
    const buffer = { viewportY: 50, baseY: 50, type: "normal" as const };
    const feel = createScrollFeel({
      element,
      options,
      modes: { mouseTrackingMode: "none" },
      buffer: { active: buffer },
      scrollLines: (n) => { buffer.viewportY += n; },
    });
    expect(matchMediaCalls).toBe(1);
    for (let i = 0; i < 60; i += 1) {
      wheelListeners.forEach((fn) => fn({ timeStamp: i * 8, deltaY: -12.5, deltaMode: 0, wheelDeltaY: 37.5 } as unknown as WheelEvent));
    }
    expect(matchMediaCalls).toBe(1);
    feel.detach();
  });
});

describe("sub-row pixel scrolling", () => {
  it("computes continuous sub-pixel offsets across row boundaries and returns 0 at exact rows", () => {
    expect(subRowOffsetPx(0, 15)).toBe(0);
    expect(subRowOffsetPx(15, 15)).toBe(0);
    expect(subRowOffsetPx(4, 15)).toBe(-4);
    expect(subRowOffsetPx(7, 15)).toBe(-7);
    // Crossing half-row (7.5): xterm advances row 0 -> 1 (-15px), offset flips to +7px (visual y: 8 -> 7)
    expect(subRowOffsetPx(8, 15)).toBe(7);
    expect(subRowOffsetPx(14, 15)).toBe(1);
    expect(subRowOffsetPx(Number.NaN, 15)).toBe(0);
    expect(subRowOffsetPx(5, 0)).toBe(0);
  });

  /** xterm as the shift sees it: 15 px rows, a queued draw for every row change, and a log of what reaches the screen. */
  function rig() {
    const log: string[] = [];
    const listeners = new Map<string, () => void>();
    const style = {
      transition: "",
      _t: "",
      get transform() { return this._t; },
      set transform(value: string) { this._t = value; log.push(value === "" ? "rest" : value.replace(/.*, (-?[\d.]+)px, 0\)/, "shift $1")); },
    };
    let scrolled: ((event: { scrollTop: number; inSmoothScrolling?: boolean; scrollTopChanged?: boolean }) => void) | null = null;
    let drawn: (() => void) | null = null;
    const active = { viewportY: 40, baseY: 50, type: "normal" as "normal" | "alternate" };
    const modes = { mouseTrackingMode: "none" };
    const queue: { _rowStart?: number; _rowEnd?: number } = {};
    const draw = () => { log.push(`draw ${active.viewportY}`); drawn?.(); };
    const at = { scrollTop: 600 };
    const cell = { height: 15 };
    /** The furthest position, as xterm last measured it; it clamps to this. */
    let furthest = 50 * 15;
    const scroll = (to: number, inSmoothScrolling = false) => {
      const scrollTop = Math.max(0, Math.min(to, furthest));
      at.scrollTop = scrollTop;
      const row = Math.round(scrollTop / cell.height);
      if (row !== active.viewportY) { active.viewportY = row; queue._rowStart = 0; queue._rowEnd = 9; }
      if (measures) {
        measures = false;
        viewport._isSyncing = true;
        try { scrolled?.({ scrollTop, scrollTopChanged: false }); } finally { viewport._isSyncing = false; }
      }
      scrolled?.({ scrollTop, inSmoothScrolling, scrollTopChanged: true });
    };
    let measures = false;
    const model = { _smoothScrolling: null as { to: { scrollTop: number }; startTime: number; duration: number } | null };
    const scrollable = {
      _scrollable: model,
      onScroll: (run: typeof scrolled) => { scrolled = run; return { dispose: () => { scrolled = null; } }; },
      getScrollPosition: () => at,
      getScrollDimensions: () => ({ height: 10 * cell.height, scrollHeight: furthest + 10 * cell.height }),
      setScrollPosition(update: { scrollTop: number; reuseAnimation?: boolean }) {
        // As `SmoothScrollingOperation.start` does: 10 ms are taken to have passed.
        if (update.reuseAnimation) { model._smoothScrolling = { to: { scrollTop: update.scrollTop }, startTime: Date.now() - 10, duration: 160 }; return; }
        model._smoothScrolling = null;
        scroll(update.scrollTop);
      },
      setScrollDimensions(size: { height: number; scrollHeight: number }) {
        furthest = size.scrollHeight - size.height;
        if (at.scrollTop > furthest) scroll(furthest);
      },
    };
    const plain = scrollable.setScrollPosition;
    const viewport = { _scrollableElement: scrollable, _isSyncing: false };
    const feel = createScrollFeel({
      element: {
        addEventListener: (type: string, run: () => void) => { listeners.set(type, run); },
        removeEventListener: (type: string) => { listeners.delete(type); },
        querySelector: () => ({ isConnected: true, offsetHeight: 150, style }),
      } as unknown as HTMLElement,
      rows: 10,
      options: { smoothScrollDuration: SMOOTH_SCROLL_MS },
      modes,
      buffer: { active },
      dimensions: { css: { cell } },
      onRender: (run) => { drawn = run; return { dispose: () => { drawn = null; } }; },
      _core: {
        _renderService: { refreshRows: draw, _renderDebouncer: queue },
        _viewport: viewport,
      },
      scrollLines: () => {},
    });
    return {
      feel, log, style, active, modes, listeners, scroll, at, cell, draw, model, scrollable,
      measureDuringNextScroll() { measures = true; },
      patched: () => scrollable.setScrollPosition !== plain,
      /** A new line while there is room: the range grows, and at the bottom xterm follows. */
      addLine() {
        const follows = active.viewportY === active.baseY;
        active.baseY += 1;
        furthest += cell.height;
        viewport._isSyncing = true;
        try {
          scrolled?.({ scrollTop: at.scrollTop, scrollTopChanged: false });
          if (follows) { active.viewportY += 1; queue._rowStart = 0; queue._rowEnd = 9; scrollable.setScrollPosition({ scrollTop: active.viewportY * cell.height }); }
        } finally { viewport._isSyncing = false; }
      },
      /** A new line drops the oldest: the same text is a row lower in number, and xterm asks for that whole row. */
      dropLine() {
        active.viewportY -= 1;
        viewport._isSyncing = true;
        try { scrollable.setScrollPosition({ scrollTop: active.viewportY * cell.height }); } finally { viewport._isSyncing = false; }
      },
      /** The next animation frame: xterm draws what is queued. */
      frame() { if (queue._rowStart === undefined) return; queue._rowStart = queue._rowEnd = undefined; draw(); },
      subscribed: () => scrolled !== null || drawn !== null,
    };
  }

  it("holds a trackpad's shift until xterm drew the rows it belongs to, and asks for no draw of its own", () => {
    // Shifting first left the old rows at the new offset for a frame: a jump back of almost a row.
    // A draw of its own would be made inside the wheel event, on top of xterm's.
    const r = rig();
    r.scroll(596);
    expect(r.log).toEqual(["shift 4.00"]);
    r.scroll(590);
    expect(r.log).toEqual(["shift 4.00"]);
    r.frame();
    expect(r.log).toEqual(["shift 4.00", "draw 39", "shift -5.00"]);
    r.feel.detach();
  });

  it("draws once per row in a glide, which is already inside a frame", () => {
    const r = rig();
    r.scroll(596, true);
    r.scroll(590, true);
    expect(r.log).toEqual(["shift 4.00", "draw 39", "shift -5.00"]);
    r.frame();
    expect(r.log).toHaveLength(3);
    r.feel.detach();
  });

  it("costs nothing while output carries the view along at the tail", () => {
    const r = rig();
    r.scroll(750);
    for (let i = 0; i < 3; i += 1) { r.addLine(); r.frame(); }
    expect(r.log).toEqual(["draw 51", "draw 52", "draw 53"]);
    r.feel.detach();
  });

  it("takes a scroll for one though xterm measures new lines in the middle of it", () => {
    const r = rig();
    // The range's event comes first, from inside the scroll's own, and already has its position.
    r.measureDuringNextScroll();
    r.scroll(590);
    r.frame();
    expect(r.style.transform).toBe("translate3d(0, -5.00px, 0)");
    r.feel.detach();
  });

  it("holds the shift through new lines until it is time to rest", () => {
    for (const from of [750, 600]) {
      const r = rig();
      r.scroll(from);
      r.frame();
      r.scroll(from - 4);
      for (let i = 0; i < 5; i += 1) { r.addLine(); r.draw(); }
      expect(r.style.transform, String(from)).toBe("translate3d(0, 4.00px, 0)");
      r.feel.detach();
    }
  });

  it("comes to rest while lines keep coming, at the bottom and further up", () => {
    vi.useFakeTimers();
    try {
      for (const [from, by] of [[750, -4], [600, 4]]) {
        const r = rig();
        r.scroll(from);
        r.frame();
        r.scroll(from + by);
        expect(r.style.transform).not.toBe("");
        // Each line raises the event of a scroll; taken for one, the shift stayed for as long as a build printed.
        for (let i = 0; i < 30; i += 1) { r.addLine(); r.frame(); vi.advanceTimersByTime(16); }
        expect(r.style.transform, String(from)).toBe("");
        expect(r.active.viewportY, String(from)).toBe(from === 750 ? 80 : 41);
        expect(vi.getTimerCount()).toBe(0);
        r.feel.detach();
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it("comes to rest on the next row the way it was going, never back", () => {
    vi.useFakeTimers();
    try {
      const r = rig();
      r.scroll(596); // up: row 40 lies behind, so row 39 is drawn where it is, 11 px off, and eases in
      r.log.length = 0;
      vi.advanceTimersByTime(SUBROW_SETTLE_MS + 5);
      expect(r.log).toEqual([]);
      r.frame();
      expect(r.log).toEqual(["draw 39", "shift -11.00", "rest"]);
      expect(r.style.transition).not.toBe("");
      expect(r.at.scrollTop).toBe(585);
      expect(vi.getTimerCount()).toBe(0);
      // Scrolled on before that row was drawn: the scroll wins.
      r.scroll(581);
      vi.advanceTimersByTime(SUBROW_SETTLE_MS + 5);
      r.scroll(568);
      r.frame();
      expect(r.style.transform).toBe("translate3d(0, 2.00px, 0)");
      r.feel.detach();
    } finally {
      vi.useRealTimers();
    }
  });

  it("eases to the row drawn when that is the way it was going, and xterm's own position rests there too", () => {
    vi.useFakeTimers();
    try {
      const r = rig();
      r.scroll(590);
      r.scroll(596);
      vi.advanceTimersByTime(SUBROW_SETTLE_MS + 5);
      expect(r.style.transform).toBe("");
      expect(r.style.transition).not.toBe("");
      // Left at 596, the next pixel of scrolling would jump by the four that were eased away.
      expect(r.at.scrollTop).toBe(600);
      expect(vi.getTimerCount()).toBe(0);
      r.scroll(599);
      expect(r.style.transition).toBe("");
      expect(r.style.transform).toBe("translate3d(0, 1.00px, 0)");
      r.feel.detach();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the part of a row it scrolled when a full history drops lines", () => {
    // xterm sets a whole row for each one: a slow scroll never got past its first event.
    const r = rig();
    r.scroll(596);
    for (let i = 0; i < 30; i += 1) r.dropLine();
    expect(r.at.scrollTop).toBe(596 - 30 * 15);
    // The text on screen has not changed, so nothing is drawn and the next event need not wait for it.
    r.scroll(r.at.scrollTop - 2);
    expect(r.log).toEqual(["shift 4.00", "shift 6.00"]);
    r.feel.detach();
    expect(r.patched()).toBe(false);
  });

  it("keeps the text on its row from every place between two, at the row heights text sizes give", () => {
    // Rounded to whole pixels, a place near the middle became the next row.
    for (const height of [12, 12.5, 14.5, 17, 20.5, 21.5, 27.5]) {
      for (let part = -0.49; part < 0.5; part += 0.02) {
        const r = rig();
        r.cell.height = height;
        r.draw();
        r.scroll((40 + part) * height);
        for (let i = 0; i < 30; i += 1) r.dropLine();
        const where = `${height} px, ${part.toFixed(2)} of a row`;
        expect(r.active.viewportY, where).toBe(10);
        expect(r.at.scrollTop, where).toBeCloseTo((10 + part) * height, 6);
        r.feel.detach();
      }
    }
  });

  it("lets a glide run on when a full history drops lines: the rest of the way in the rest of the time", () => {
    vi.useFakeTimers();
    try {
      const r = rig();
      const began = Date.now() - 60;
      r.scroll(590, true);
      const moved = Date.now();
      r.model._smoothScrolling = { to: { scrollTop: 540 }, startTime: began, duration: 160 };
      vi.advanceTimersByTime(7);
      // However many lines there are between two frames, it is the same glide: from
      // where it last moved, ending when it would have.
      for (let i = 1; i <= 3; i += 1) {
        r.dropLine();
        expect(r.at.scrollTop).toBe(590 - i * 15);
        expect(r.model._smoothScrolling).toEqual({ to: { scrollTop: 540 - i * 15 }, startTime: moved, duration: 100 });
      }
      // On its way to the bottom it still ends at the bottom.
      r.model._smoothScrolling = { to: { scrollTop: 750 }, startTime: Date.now(), duration: 160 };
      r.dropLine();
      expect(r.model._smoothScrolling.to.scrollTop).toBe(750);
      r.feel.detach();
    } finally {
      vi.useRealTimers();
    }
  });

  it("lets xterm follow its buffer even if carrying fails", () => {
    // An exception there would leave xterm's own flag set, and it would never follow again.
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const r = rig();
    r.scroll(596);
    r.scrollable.getScrollDimensions = () => { throw new Error("another xterm"); };
    r.dropLine();
    expect(r.at.scrollTop).toBe(39 * 15);
    expect(warn).toHaveBeenCalledOnce();
    expect(r.patched()).toBe(false);
    warn.mockRestore();
    r.feel.detach();
  });

  it("returns to the bottom from a nudge there: a row up would stop following output", () => {
    vi.useFakeTimers();
    try {
      const r = rig();
      r.scroll(750);
      r.frame();
      r.scroll(746);
      vi.advanceTimersByTime(SUBROW_SETTLE_MS + 5);
      expect(r.active.viewportY).toBe(50);
      expect(r.at.scrollTop).toBe(750);
      r.feel.detach();
    } finally {
      vi.useRealTimers();
    }
  });

  it("puts xterm's position back on a row when the rows change height", () => {
    for (const height of [20, 11]) {
      const r = rig();
      r.scroll(596);
      r.cell.height = height;
      r.draw();
      expect(r.style.transform).toBe("");
      // xterm's range was still the old rows': clamped to it, the view went to another row.
      expect(r.active.viewportY, `${height} px`).toBe(40);
      expect(r.at.scrollTop, `${height} px`).toBe(40 * height);
      r.feel.detach();
    }
  });

  it("never shifts the alternate screen or a program that reads the mouse, and drops a shift they find", () => {
    const r = rig();
    r.scroll(596);
    r.active.type = "alternate";
    r.scroll(484);
    r.frame();
    expect(r.style.transform).toBe("");
    r.active.type = "normal";
    r.modes.mouseTrackingMode = "any";
    r.scroll(476);
    expect(r.style.transform).toBe("");
    r.feel.detach();
  });

  it("lets go of xterm on detach, also in the middle of a scroll", () => {
    vi.useFakeTimers();
    try {
      const r = rig();
      r.scroll(596);
      r.feel.detach();
      expect(r.style.transform).toBe("");
      expect(r.subscribed()).toBe(false);
      expect(r.listeners.size).toBe(0);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("the opt-in wheel diagnostic", () => {
  it("does nothing unless the flag is set", () => {
    const target: Record<string, unknown> = {};
    expect(wheelDiagnostic({ storage: { getItem: () => null }, target })).toBeUndefined();
    expect(wheelDiagnostic({ storage: { getItem: () => "0" }, target })).toBeUndefined();
    expect(target[WHEEL_LOG_GLOBAL]).toBeUndefined();
  });

  it("is off when storage is unreadable", () => {
    expect(wheelDiagnostic({ storage: { getItem: () => { throw new Error("denied"); } } })).toBeUndefined();
  });

  it("logs each sample to the debug channel and keeps the last ones for the console", () => {
    const target: Record<string, unknown> = {};
    const lines: unknown[][] = [];
    const reads: string[] = [];
    const sink = wheelDiagnostic({ storage: { getItem: (key) => { reads.push(key); return "1"; } }, target, debug: (...args) => lines.push(args) });
    expect(sink).toBeDefined();
    expect(reads).toEqual([WHEEL_DEBUG_KEY]);
    const classify = createGestureClassifier();
    sink?.(classify({ deltaY: -100, deltaMode: 0, wheelDeltaY: 120 }, 0));
    sink?.(classify({ deltaY: -12.5, deltaMode: 0, wheelDeltaY: 37.5 }, 10));
    expect(lines[0][0]).toBe("[gitpulse-terminal]");
    expect(lines[0][2]).toBe("deltaY=-100 wheelDeltaY=120 deltaMode=0 notch=true gesture=notch (glide)");
    expect(lines[1][2]).toContain("gesture=direct");
    const read = target[WHEEL_LOG_GLOBAL] as () => WheelSample[];
    expect(read().map((s) => s.deltaY)).toEqual([-100, -12.5]);
  });
});
