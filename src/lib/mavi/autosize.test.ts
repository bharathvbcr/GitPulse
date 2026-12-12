import { describe, expect, it, vi } from "vitest";
import { autosize } from "./autosize";

type FakeEntry = {
  target: Element;
  contentRect?: { width: number; height: number };
};

interface FakeTextarea {
  value: string;
  clientWidth: number;
  scrollHeight: number;
  style: { height: string };
  addEventListener: ReturnType<typeof vi.fn>;
  removeEventListener: ReturnType<typeof vi.fn>;
  dispatchInput: () => void;
}

function makeTextarea(opts: { value?: string; clientWidth?: number; scrollHeight?: number } = {}): FakeTextarea {
  const listeners = new Map<string, Set<() => void>>();
  return {
    value: opts.value ?? "",
    clientWidth: opts.clientWidth ?? 400,
    scrollHeight: opts.scrollHeight ?? 36,
    style: { height: "" },
    addEventListener: vi.fn((type: string, fn: () => void) => {
      const set = listeners.get(type) ?? new Set();
      set.add(fn);
      listeners.set(type, set);
    }),
    removeEventListener: vi.fn((type: string, fn: () => void) => {
      listeners.get(type)?.delete(fn);
    }),
    dispatchInput() {
      for (const fn of listeners.get("input") ?? []) fn();
    },
  };
}

function fakeResizeObserver(deliveries: Array<(entries: FakeEntry[]) => void>) {
  return class FakeResizeObserver {
    callback: (entries: FakeEntry[]) => void;
    observed = new Set<Element>();
    constructor(callback: (entries: FakeEntry[]) => void) {
      this.callback = callback;
      deliveries.push((entries) => this.callback(entries));
    }
    observe(target: Element) {
      this.observed.add(target);
    }
    unobserve(target: Element) {
      this.observed.delete(target);
    }
    disconnect() {
      this.observed.clear();
    }
  };
}

describe("autosize action", () => {
  it("sizes immediately on mount and clamps to minHeight and maxHeight", () => {
    const node = makeTextarea({ value: "hello\nworld", scrollHeight: 84 });
    const action = autosize(node as unknown as HTMLTextAreaElement, {
      value: "hello\nworld",
      maxHeight: 240,
      observeOptions: { ResizeObserver: fakeResizeObserver([]) as unknown as typeof ResizeObserver },
    });
    expect(node.style.height).toBe("84px");

    // Enforces maxHeight cap
    node.scrollHeight = 400;
    node.value = "a\n".repeat(30);
    action.update?.({ value: node.value, maxHeight: 240 });
    expect(node.style.height).toBe("240px");

    // Enforces minHeight floor (e.g. MaviNewThread 112px)
    node.scrollHeight = 42;
    node.value = "short";
    action.update?.({ value: "short", minHeight: 112, maxHeight: 240 });
    expect(node.style.height).toBe("112px");

    action.destroy?.();
  });

  it("avoids collapsing to 0px when scrollHeight is 0 and minHeight is 0", () => {
    const node = makeTextarea({ value: "", clientWidth: 0, scrollHeight: 0 });
    const action = autosize(node as unknown as HTMLTextAreaElement, {
      value: "",
      observeOptions: { ResizeObserver: fakeResizeObserver([]) as unknown as typeof ResizeObserver },
    });
    expect(node.style.height).toBe("");
    action.destroy?.();
  });

  it("resizes when trigger (textSize) changes or input fires, and skips redundant updates", () => {
    const node = makeTextarea({ value: "hello", scrollHeight: 40 });
    const action = autosize(node as unknown as HTMLTextAreaElement, {
      value: "hello",
      trigger: "md",
      observeOptions: { ResizeObserver: fakeResizeObserver([]) as unknown as typeof ResizeObserver },
    });
    expect(node.style.height).toBe("40px");

    // Same params: no-op
    node.scrollHeight = 99;
    action.update?.({ value: "hello", trigger: "md" });
    expect(node.style.height).toBe("40px");

    // Changing trigger (textSize) recalculates height
    node.scrollHeight = 56;
    action.update?.({ value: "hello", trigger: "lg" });
    expect(node.style.height).toBe("56px");

    // Native input event recalculates height
    node.scrollHeight = 72;
    node.dispatchInput();
    expect(node.style.height).toBe("72px");

    action.destroy?.();
    node.scrollHeight = 120;
    node.dispatchInput();
    expect(node.style.height).toBe("72px");
  });

  it("schedules a microtask resize when node.value has not synced yet during update", async () => {
    const node = makeTextarea({ value: "", scrollHeight: 36 });
    const action = autosize(node as unknown as HTMLTextAreaElement, {
      value: "",
      observeOptions: { ResizeObserver: fakeResizeObserver([]) as unknown as typeof ResizeObserver },
    });

    // Simulate Svelte updating action params before bind:value writes node.value
    action.update?.({ value: "line 1\nline 2\nline 3" });
    node.value = "line 1\nline 2\nline 3";
    node.scrollHeight = 96;

    await Promise.resolve();
    expect(node.style.height).toBe("96px");
    action.destroy?.();
  });

  it("coalesces ResizeObserver width updates to one animation frame and ignores height-only changes", () => {
    const queued: FrameRequestCallback[] = [];
    const raf = vi.fn((cb: FrameRequestCallback) => {
      queued.push(cb);
      return queued.length;
    });
    const caf = vi.fn();
    const deliveries: Array<(entries: FakeEntry[]) => void> = [];
    const node = makeTextarea({ value: "a long wrapping line", clientWidth: 500, scrollHeight: 44 });

    const action = autosize(node as unknown as HTMLTextAreaElement, {
      value: "a long wrapping line",
      observeOptions: {
        raf,
        caf,
        ResizeObserver: fakeResizeObserver(deliveries) as unknown as typeof ResizeObserver,
      },
    });
    expect(node.style.height).toBe("44px");
    expect(deliveries).toHaveLength(1);

    // Height-only ResizeObserver callback (same width) is ignored
    node.scrollHeight = 999;
    deliveries[0]([{ target: node as unknown as Element, contentRect: { width: 500, height: 80 } }]);
    expect(raf).toHaveBeenCalledTimes(1);
    queued[0](16);
    expect(node.style.height).toBe("44px");

    // Multiple width changes in one frame coalesce into a single rAF callback
    node.scrollHeight = 108;
    deliveries[0]([{ target: node as unknown as Element, contentRect: { width: 320, height: 44 } }]);
    deliveries[0]([{ target: node as unknown as Element, contentRect: { width: 260, height: 44 } }]);
    expect(raf).toHaveBeenCalledTimes(2);
    expect(node.style.height).toBe("44px");

    queued[1](32);
    expect(node.style.height).toBe("108px");

    // Destroy cancels pending rAF and stops resizing
    node.scrollHeight = 160;
    deliveries[0]([{ target: node as unknown as Element, contentRect: { width: 200, height: 108 } }]);
    action.destroy?.();
    expect(caf).toHaveBeenCalledWith(3);
    queued[2](48);
    expect(node.style.height).toBe("108px");
  });
});
