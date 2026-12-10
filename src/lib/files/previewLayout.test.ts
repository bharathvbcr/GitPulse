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

  it("resolves wide, compact-inline, and compact-stacked breakpoints consistently", () => {
    expect(resolvePreviewLayout(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH)).toEqual({
      mode: "wide",
      splitDirection: "horizontal",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH - 1)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(PREVIEW_TOOLBAR_INLINE_MIN_WIDTH)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(PREVIEW_TOOLBAR_INLINE_MIN_WIDTH - 1)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "stacked",
    });
  });

  it("forces vertical split on narrow widths and honors user preference when wide", () => {
    expect(resolvePreviewSplitDirection(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH - 1, "horizontal")).toEqual({
      direction: "vertical",
      canToggle: false,
    });
    expect(resolvePreviewSplitDirection(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH, "horizontal")).toEqual({
      direction: "horizontal",
      canToggle: true,
    });
    expect(resolvePreviewSplitDirection(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH, "vertical")).toEqual({
      direction: "vertical",
      canToggle: true,
    });
  });
});
