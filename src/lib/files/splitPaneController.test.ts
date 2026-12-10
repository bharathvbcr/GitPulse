import { describe, expect, it, vi } from "vitest";
import {
  computeSplitDragRatio,
  computeSplitSashKeyRatio,
  SPLIT_RATIO_MAX,
  SPLIT_RATIO_MIN,
  SPLIT_RATIO_STEP,
  startSplitPaneDrag,
  type SplitDragWindowTarget,
} from "./splitPaneController";

function createMockWindow() {
  const listeners = new Map<string, Set<EventListenerOrEventListenerObject>>();
  const target: SplitDragWindowTarget = {
    addEventListener(type, listener) {
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(listener);
    },
    removeEventListener(type, listener) {
      listeners.get(type)?.delete(listener);
    },
  };
  const dispatch = (type: string, event: Partial<PointerEvent> = {}) => {
    for (const listener of [...(listeners.get(type) ?? [])]) {
      if (typeof listener === "function") {
        listener(event as Event);
      } else {
        listener.handleEvent(event as Event);
      }
    }
  };
  const listenerCount = (type: string) => listeners.get(type)?.size ?? 0;
  return { target, dispatch, listenerCount };
}

describe("splitPaneController", () => {
  it("computes keyboard sash ratios with clamping and axis-specific keys", () => {
    expect(computeSplitSashKeyRatio("horizontal", "ArrowLeft", 50)).toBe(50 - SPLIT_RATIO_STEP);
    expect(computeSplitSashKeyRatio("horizontal", "ArrowRight", 50)).toBe(50 + SPLIT_RATIO_STEP);
    expect(computeSplitSashKeyRatio("horizontal", "ArrowLeft", SPLIT_RATIO_MIN)).toBe(
      SPLIT_RATIO_MIN,
    );
    expect(computeSplitSashKeyRatio("horizontal", "ArrowRight", SPLIT_RATIO_MAX)).toBe(
      SPLIT_RATIO_MAX,
    );
    expect(computeSplitSashKeyRatio("horizontal", "Home", 60)).toBe(SPLIT_RATIO_MIN);
    expect(computeSplitSashKeyRatio("horizontal", "End", 40)).toBe(SPLIT_RATIO_MAX);
    expect(computeSplitSashKeyRatio("horizontal", "ArrowUp", 50)).toBeNull();
    expect(computeSplitSashKeyRatio("horizontal", "Enter", 50)).toBeNull();

    expect(computeSplitSashKeyRatio("vertical", "ArrowUp", 50)).toBe(50 - SPLIT_RATIO_STEP);
    expect(computeSplitSashKeyRatio("vertical", "ArrowDown", 50)).toBe(50 + SPLIT_RATIO_STEP);
    expect(computeSplitSashKeyRatio("vertical", "Home", 60)).toBe(SPLIT_RATIO_MIN);
    expect(computeSplitSashKeyRatio("vertical", "End", 40)).toBe(SPLIT_RATIO_MAX);
    expect(computeSplitSashKeyRatio("vertical", "ArrowLeft", 50)).toBeNull();
  });

  it("computes clamped and 0.1%-rounded drag ratios and guards non-positive rects", () => {
    const rect = { left: 100, top: 50, width: 400, height: 200 };
    expect(computeSplitDragRatio("horizontal", rect, 300, 0)).toBe(50);
    expect(computeSplitDragRatio("horizontal", rect, 100, 0)).toBe(SPLIT_RATIO_MIN);
    expect(computeSplitDragRatio("horizontal", rect, 999, 0)).toBe(SPLIT_RATIO_MAX);
    expect(computeSplitDragRatio("horizontal", rect, 233, 0)).toBe(33.3);
    expect(computeSplitDragRatio("horizontal", { ...rect, width: 0 }, 200, 0)).toBeNull();

    expect(computeSplitDragRatio("vertical", rect, 0, 150)).toBe(50);
    expect(computeSplitDragRatio("vertical", rect, 0, 10)).toBe(SPLIT_RATIO_MIN);
    expect(computeSplitDragRatio("vertical", rect, 0, 500)).toBe(SPLIT_RATIO_MAX);
    expect(computeSplitDragRatio("vertical", { ...rect, height: 0 }, 0, 100)).toBeNull();
  });

  it("starts a pointer drag session, emits clamped ratios, and cleans up idempotently", () => {
    const win = createMockWindow();
    const preventDefault = vi.fn();
    const ratios: number[] = [];
    const dragStates: boolean[] = [];
    const onEnd = vi.fn();
    const host = {
      getBoundingClientRect: () => ({ left: 100, top: 20, width: 400, height: 200 }),
    };

    // Ignores non-primary button and missing host
    expect(
      startSplitPaneDrag({
        event: { button: 2, preventDefault },
        host,
        axis: "horizontal",
        onRatio: (r) => ratios.push(r),
        targetWindow: win.target,
      }),
    ).toBeNull();
    expect(
      startSplitPaneDrag({
        event: { button: 0, preventDefault },
        host: null,
        axis: "horizontal",
        onRatio: (r) => ratios.push(r),
        targetWindow: win.target,
      }),
    ).toBeNull();
    expect(preventDefault).not.toHaveBeenCalled();

    const cleanup = startSplitPaneDrag({
      event: { button: 0, preventDefault },
      host,
      axis: "horizontal",
      onRatio: (r) => ratios.push(r),
      onDragStateChange: (d) => dragStates.push(d),
      onEnd,
      targetWindow: win.target,
    });

    expect(cleanup).not.toBeNull();
    expect(preventDefault).toHaveBeenCalledTimes(1);
    expect(dragStates).toEqual([true]);
    expect(win.listenerCount("pointermove")).toBe(1);
    expect(win.listenerCount("pointerup")).toBe(1);
    expect(win.listenerCount("pointercancel")).toBe(1);

    win.dispatch("pointermove", { clientX: 250, clientY: 0 });
    win.dispatch("pointermove", { clientX: 10, clientY: 0 });
    expect(ratios).toEqual([37.5, SPLIT_RATIO_MIN]);

    win.dispatch("pointerup");
    expect(dragStates).toEqual([true, false]);
    expect(onEnd).toHaveBeenCalledTimes(1);
    expect(win.listenerCount("pointermove")).toBe(0);
    expect(win.listenerCount("pointerup")).toBe(0);
    expect(win.listenerCount("pointercancel")).toBe(0);

    // Calling cleanup again is a no-op
    cleanup?.();
    expect(dragStates).toEqual([true, false]);
    expect(onEnd).toHaveBeenCalledTimes(1);
  });
});
