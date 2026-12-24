// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { AVATAR_STYLES, GraphRenderer, GRAPH_DENSITY_CONFIGS } from "../GraphRenderer";
import { createOffscreenSurface } from "../graphCache";
import { codeGraphThemeFromElement } from "../codeGraph/themeFromCss";

afterEach(() => vi.unstubAllGlobals());

describe("GraphRenderer.setGlobalDensity", () => {
  it("moves rows and avatars together, for each density of the app", () => {
    const renderer = new GraphRenderer();
    const seen = (["compact", "comfortable", "spacious"] as const).map((density) => {
      renderer.setGlobalDensity(density);
      expect(renderer.getConfig()).toEqual(GRAPH_DENSITY_CONFIGS[density]);
      return [renderer.getRowY(2), renderer.getAvatarStyle()];
    });
    // The third row's middle: 2.5 rows down.
    expect(seen).toEqual([
      [65, AVATAR_STYLES.compact],
      [90, AVATAR_STYLES.spacious],
      [105, AVATAR_STYLES.spacious],
    ]);
  });
});

describe("createOffscreenSurface", () => {
  function browser(context: object | null) {
    const canvas = { width: 0, height: 0, getContext: vi.fn(() => context) };
    vi.stubGlobal("document", { createElement: vi.fn(() => canvas) });
    return canvas;
  }

  it("sizes the strip in device pixels and keeps it opaque unless told otherwise", () => {
    const context = { imageSmoothingEnabled: false, imageSmoothingQuality: "low" };
    const canvas = browser(context);
    expect(createOffscreenSurface(120, 40.4, 2)).toEqual({ canvas, ctx: context });
    expect([canvas.width, canvas.height]).toEqual([240, 81]);
    expect(canvas.getContext).toHaveBeenLastCalledWith("2d", { alpha: false });
    expect(context).toEqual({ imageSmoothingEnabled: true, imageSmoothingQuality: "high" });
    createOffscreenSurface(120, 40, 2, false);
    expect(canvas.getContext).toHaveBeenLastCalledWith("2d", { alpha: true });
  });

  it("answers null where nothing can be drawn, so that the caller paints directly", () => {
    expect(createOffscreenSurface(10, 10, 1)).toBeNull();
    browser(null);
    expect(createOffscreenSurface(10, 10, 1)).toBeNull();
  });
});

describe("codeGraphThemeFromElement", () => {
  it("reads the tokens that the element inherits, spaces included", () => {
    const element = {} as Element;
    const style = vi.fn(() => ({
      getPropertyValue: (name: string) => (name === "--c-accent" ? " 1 2 3" : ""),
    }));
    vi.stubGlobal("getComputedStyle", style);
    const theme = codeGraphThemeFromElement(element);
    expect(style).toHaveBeenCalledWith(element);
    expect(theme.hover).toBe("rgb(1 2 3)");
    expect(theme.selection).not.toBe(theme.hover);
  });
});
