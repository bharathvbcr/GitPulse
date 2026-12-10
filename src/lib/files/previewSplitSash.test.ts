import { describe, expect, it, vi } from "vitest";
import {
  handleSplitSashKeydown,
  SPLIT_RATIO_KEY_STEP,
  SPLIT_RATIO_MAX,
  SPLIT_RATIO_MIN,
  startSplitSashDrag,
} from "./previewSplitSash";

describe("previewSplitSash", () => {
  it("adjusts horizontal and vertical ratios on Arrow, Home, and End keys", () => {
    const changes: number[] = [];
    const makeKeyEvent = (key: string) => {
      const preventDefault = vi.fn();
      return { event: { key, preventDefault } as unknown as KeyboardEvent, preventDefault };
    };

    const left = makeKeyEvent("ArrowLeft");
    expect(handleSplitSashKeydown(left.event, "horizontal", 50, (r) => changes.push(r))).toBe(true);
    expect(left.preventDefault).toHaveBeenCalledOnce();
    expect(changes.at(-1)).toBe(50 - SPLIT_RATIO_KEY_STEP);

    const right = makeKeyEvent("ArrowRight");
    expect(handleSplitSashKeydown(right.event, "horizontal", 73, (r) => changes.push(r))).toBe(true);
    expect(changes.at(-1)).toBe(SPLIT_RATIO_MAX);

    const up = makeKeyEvent("ArrowUp");
    expect(handleSplitSashKeydown(up.event, "vertical", 27, (r) => changes.push(r))).toBe(true);
    expect(changes.at(-1)).toBe(SPLIT_RATIO_MIN);

    const down = makeKeyEvent("ArrowDown");
    expect(handleSplitSashKeydown(down.event, "vertical", 50, (r) => changes.push(r))).toBe(true);
    expect(changes.at(-1)).toBe(50 + SPLIT_RATIO_KEY_STEP);

    const home = makeKeyEvent("Home");
    expect(handleSplitSashKeydown(home.event, "horizontal", 60, (r) => changes.push(r))).toBe(true);
    expect(changes.at(-1)).toBe(SPLIT_RATIO_MIN);

    const end = makeKeyEvent("End");
    expect(handleSplitSashKeydown(end.event, "vertical", 40, (r) => changes.push(r))).toBe(true);
    expect(changes.at(-1)).toBe(SPLIT_RATIO_MAX);

    const ignored = makeKeyEvent("ArrowUp");
    expect(handleSplitSashKeydown(ignored.event, "horizontal", 50, (r) => changes.push(r))).toBe(
      false,
    );
    expect(ignored.preventDefault).not.toHaveBeenCalled();
  });

  it("ignores non-primary pointer buttons or missing host element", () => {
    const preventDefault = vi.fn();
    const onDragChange = vi.fn();
    const cleanup = startSplitSashDrag({
      event: { button: 2, preventDefault } as unknown as PointerEvent,
      host: {} as HTMLElement,
      axis: "horizontal",
      onRatioChange: vi.fn(),
      onDragChange,
    });
    expect(cleanup).toBeNull();
    expect(preventDefault).not.toHaveBeenCalled();
    expect(onDragChange).not.toHaveBeenCalled();
  });

  it("tracks pointermove and cleans up listeners on pointerup", () => {
    const listeners = new Map<string, Set<EventListener>>();
    const origWindow = globalThis.window;
    const fakeWindow = {
      addEventListener: (type: string, fn: EventListener) => {
        if (!listeners.has(type)) listeners.set(type, new Set());
        listeners.get(type)!.add(fn);
      },
      removeEventListener: (type: string, fn: EventListener) => {
        listeners.get(type)?.delete(fn);
      },
    };
    Object.defineProperty(globalThis, "window", { value: fakeWindow, configurable: true });

    try {
      const ratios: number[] = [];
      const dragStates: boolean[] = [];
      const onEnd = vi.fn();
      const preventDefault = vi.fn();
      const host = {
        getBoundingClientRect: () => ({ left: 100, top: 50, width: 400, height: 200 }),
      } as unknown as HTMLElement;

      const cleanup = startSplitSashDrag({
        event: { button: 0, preventDefault } as unknown as PointerEvent,
        host,
        axis: "horizontal",
        onRatioChange: (r) => ratios.push(r),
        onDragChange: (d) => dragStates.push(d),
        onEnd,
      });

      expect(cleanup).not.toBeNull();
      expect(preventDefault).toHaveBeenCalledOnce();
      expect(dragStates).toEqual([true]);

      for (const fn of listeners.get("pointermove") ?? []) {
        fn({ clientX: 350, clientY: 0 } as unknown as Event);
        fn({ clientX: 600, clientY: 0 } as unknown as Event);
        fn({ clientX: 100, clientY: 0 } as unknown as Event);
      }
      expect(ratios).toEqual([62.5, 75, 25]);

      for (const fn of [...(listeners.get("pointerup") ?? [])]) {
        fn({} as Event);
      }
      expect(dragStates).toEqual([true, false]);
      expect(onEnd).toHaveBeenCalledOnce();
      expect(listeners.get("pointermove")?.size ?? 0).toBe(0);

      // Idempotent cleanup
      cleanup?.();
      expect(onEnd).toHaveBeenCalledOnce();
    } finally {
      Object.defineProperty(globalThis, "window", { value: origWindow, configurable: true });
    }
  });
});
