import { describe, expect, it } from "vitest";
import {
  PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH,
  PREVIEW_TOOLBAR_INLINE_MIN_WIDTH,
  resolvePreviewLayout,
  resolvePreviewSplitDirection,
} from "./previewLayout";

describe("previewLayout", () => {
  it("treats non-positive and non-finite widths as unmeasured wide defaults", () => {
    for (const width of [0, -10, Number.NaN, Number.POSITIVE_INFINITY]) {
      expect(resolvePreviewLayout(width)).toEqual({
        mode: "unmeasured",
        splitDirection: "horizontal",
        toolbar: "inline",
      });
    }
  });

  it("resolves split direction and toolbar layout across 560px and 620px thresholds", () => {
    expect(PREVIEW_TOOLBAR_INLINE_MIN_WIDTH).toBe(560);
    expect(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH).toBe(620);

    expect(resolvePreviewLayout(559)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "stacked",
    });
    expect(resolvePreviewLayout(560)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(619)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(620)).toEqual({
      mode: "wide",
      splitDirection: "horizontal",
      toolbar: "inline",
    });
  });

  it("forces vertical split below 620px and allows toggling at or above 620px", () => {
    expect(resolvePreviewSplitDirection(500, "horizontal")).toEqual({
      direction: "vertical",
      canToggle: false,
    });
    expect(resolvePreviewSplitDirection(620, "vertical")).toEqual({
      direction: "vertical",
      canToggle: true,
    });
    expect(resolvePreviewSplitDirection(620, "horizontal")).toEqual({
      direction: "horizontal",
      canToggle: true,
    });
  });
});
