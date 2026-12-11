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
