import { beforeEach, describe, expect, it, vi } from "vitest";
import { createUiScaleApplier, installDisplayPreferences } from "./displayPreferences";
import { interfaceStore } from "../stores/interfaceStore";

describe("displayPreferences", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  it("resolves the native zoom setter once and reuses it across scale updates", async () => {
    const setZoom = vi.fn().mockResolvedValue(undefined);
    const resolveZoomSetter = vi.fn().mockResolvedValue(setZoom);
    const applyScale = createUiScaleApplier(resolveZoomSetter);

    await applyScale(1.1);
    await applyScale(1.25);

    expect(resolveZoomSetter).toHaveBeenCalledTimes(1);
    expect(setZoom).toHaveBeenNthCalledWith(1, 1.1);
    expect(setZoom).toHaveBeenNthCalledWith(2, 1.25);
  });

  it("shares in-flight zoom setter resolution and serializes concurrent scale updates", async () => {
    let resolveSetter!: (fn: (scale: number) => Promise<void>) => void;
    const applied: number[] = [];
    const setZoom = vi.fn(async (scale: number) => {
      applied.push(scale);
    });
    const resolveZoomSetter = vi.fn(
      () =>
        new Promise<((scale: number) => Promise<void>) | null>((resolve) => {
          resolveSetter = resolve;
        }),
    );
    const applyScale = createUiScaleApplier(resolveZoomSetter);

    const first = applyScale(1.1);
    const second = applyScale(1.25);
    await Promise.resolve();
    resolveSetter(setZoom);
    await Promise.all([first, second]);

    expect(resolveZoomSetter).toHaveBeenCalledTimes(1);
    expect(applied).toEqual([1.1, 1.25]);
  });

  it("subscribes to shared interface and theme stores and cleans up on stop", () => {
    const stop = installDisplayPreferences();
    expect(typeof stop).toBe("function");
    expect(() => {
      interfaceStore.setFontScale(1.1);
      interfaceStore.setTabWidth(2);
      interfaceStore.setReduceMotion(true);
      stop();
    }).not.toThrow();
  });
});
