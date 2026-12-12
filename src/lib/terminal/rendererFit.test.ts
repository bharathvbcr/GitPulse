import { afterEach, describe, expect, it, vi } from "vitest";
import {
  createGpuRenderer,
  createGpuSlots,
  GPU_HIDE_GRACE_MS,
  GPU_LOSS_BUDGET,
  GPU_RECOVER_DELAY_MS,
  gpuPolicy,
  type GpuAddon,
  type GpuState,
} from "./gpuRenderer";
import { fitActionForRendererChange } from "./rendererFit";

function addon() {
  let loss: (() => void) | null = null;
  return {
    fireLoss: () => loss?.(),
    dispose() {},
    onContextLoss(listener: () => void) {
      loss = listener;
      return {
        dispose: () => {
          loss = null;
        },
      };
    },
  };
}

/** A renderer that reports each change as the component sees it, and what the fit policy does with it. */
function rig() {
  const addons: ReturnType<typeof addon>[] = [];
  const slots = createGpuSlots();
  const seen: Array<{ state: GpuState; previous: GpuState; transient: boolean; action: string }> =
    [];
  const renderer = createGpuRenderer({
    attach: (): GpuAddon => {
      const made = addon();
      addons.push(made);
      return made;
    },
    slots,
    policy: { ...gpuPolicy, hideGraceMs: GPU_HIDE_GRACE_MS },
    onChange: (state, previous, transient) =>
      seen.push({
        state,
        previous,
        transient,
        action: fitActionForRendererChange(state, previous, transient),
      }),
  });
  const actions = () => seen.map((entry) => `${entry.previous}>${entry.state}:${entry.action}`);
  return { renderer, addons, slots, seen, actions };
}

afterEach(() => {
  vi.useRealTimers();
});

describe("which renderer changes re-fit the grid", () => {
  it("fits to WebGL when it attaches, and to nothing else about the attach", () => {
    const r = rig();
    r.renderer.sync(true);
    expect(r.actions()).toEqual(["dom>webgl:refit"]);
    r.renderer.dispose();
  });

  it("holds the grid through a context loss and its recovery, and re-fits to nothing new after", () => {
    vi.useFakeTimers();
    const r = rig();
    r.renderer.sync(true);
    r.addons[0]!.fireLoss();
    expect(r.seen.at(-1)).toMatchObject({ state: "reset", transient: true, action: "hold" });
    vi.advanceTimersByTime(GPU_RECOVER_DELAY_MS + 10);
    expect(r.seen.at(-1)).toMatchObject({
      state: "webgl",
      previous: "reset",
      transient: false,
      action: "refit",
    });
    r.renderer.dispose();
  });

  it("holds the grid through an idle shed, because an attach follows it", () => {
    const r = rig();
    r.renderer.sync(true);
    r.slots.setSuspended!(true);
    expect(r.seen.at(-1)).toMatchObject({
      state: "dom",
      previous: "webgl",
      transient: true,
      action: "hold",
    });
    r.slots.setSuspended!(false);
    expect(r.seen.at(-1)).toMatchObject({
      state: "webgl",
      previous: "dom",
      transient: false,
      action: "refit",
    });
    r.renderer.dispose();
  });

  it("re-fits when DOM is what the pane keeps: the setting off, the hold ending unwanted, the loss budget spent", () => {
    vi.useFakeTimers();
    const off = rig();
    off.renderer.sync(true);
    off.renderer.sync(true, false);
    expect(off.seen.at(-1)).toMatchObject({ state: "dom", transient: false, action: "refit" });

    const held = rig();
    held.renderer.sync(true);
    held.renderer.sync(false);
    vi.advanceTimersByTime(GPU_HIDE_GRACE_MS + 10);
    expect(held.seen.at(-1)).toMatchObject({ state: "dom", transient: false, action: "refit" });

    const spent = rig();
    spent.renderer.sync(true);
    for (let i = 0; i <= GPU_LOSS_BUDGET + 1 && spent.renderer.state() !== "lost"; i++) {
      spent.addons.at(-1)!.fireLoss();
      vi.advanceTimersByTime(GPU_RECOVER_DELAY_MS + 10);
    }
    expect(spent.renderer.state()).toBe("lost");
    expect(spent.seen.at(-1)).toMatchObject({ state: "lost", transient: false, action: "refit" });
    for (const r of [off, held, spent]) r.renderer.dispose();
  });

  it("never re-fits for a change to the state it was already in", () => {
    expect(fitActionForRendererChange("dom", "dom", false)).toBe("hold");
  });
});

describe("a pane nobody is looking at", () => {
  it("is not re-fitted for a swap, even a settled one: reveal fits it to the renderer it shows with", () => {
    expect(fitActionForRendererChange("dom", "webgl", false, false)).toBe("hold");
    expect(fitActionForRendererChange("webgl", "dom", false, false)).toBe("hold");
    expect(fitActionForRendererChange("dom", "webgl", false, true)).toBe("refit");
    expect(fitActionForRendererChange("dom", "webgl", false)).toBe("refit");
  });
});
