import { describe, expect, it } from "vitest";
import {
  computeSplitRatioFromKey,
  computeSplitRatioFromPointer,
  formatPreviewBytes,
  PREVIEW_SPLIT_DEFAULT_RATIO,
  PREVIEW_SPLIT_KEY_STEP,
  PREVIEW_SPLIT_MAX_RATIO,
  PREVIEW_SPLIT_MIN_RATIO,
  resolveLiveUpdateToggle,
} from "./previewSplit";

describe("previewSplit helpers", () => {
  it("exports expected split ratio constants", () => {
    expect(PREVIEW_SPLIT_MIN_RATIO).toBe(25);
    expect(PREVIEW_SPLIT_MAX_RATIO).toBe(75);
    expect(PREVIEW_SPLIT_DEFAULT_RATIO).toBe(50);
    expect(PREVIEW_SPLIT_KEY_STEP).toBe(5);
  });

  describe("formatPreviewBytes", () => {
    it("formats byte counts below 1 KiB as B", () => {
      expect(formatPreviewBytes(0)).toBe("0 B");
      expect(formatPreviewBytes(512)).toBe("512 B");
      expect(formatPreviewBytes(1023)).toBe("1023 B");
    });

    it("formats byte counts of 1 KiB or more as KiB with one decimal place", () => {
      expect(formatPreviewBytes(1024)).toBe("1.0 KiB");
      expect(formatPreviewBytes(1536)).toBe("1.5 KiB");
      expect(formatPreviewBytes(512 * 1024)).toBe("512.0 KiB");
    });
  });

  describe("computeSplitRatioFromPointer", () => {
    const rect = { left: 100, top: 200, width: 800, height: 400 };

    it("computes and rounds horizontal ratios to 0.1%", () => {
      expect(computeSplitRatioFromPointer("horizontal", 500, 0, rect)).toBe(50);
      expect(computeSplitRatioFromPointer("horizontal", 367, 0, rect)).toBe(33.4);
    });

    it("clamps horizontal ratios between 25 and 75", () => {
      expect(computeSplitRatioFromPointer("horizontal", 100, 0, rect)).toBe(25);
      expect(computeSplitRatioFromPointer("horizontal", 50, 0, rect)).toBe(25);
      expect(computeSplitRatioFromPointer("horizontal", 900, 0, rect)).toBe(75);
      expect(computeSplitRatioFromPointer("horizontal", 1200, 0, rect)).toBe(75);
    });

    it("computes and clamps vertical ratios between 25 and 75", () => {
      expect(computeSplitRatioFromPointer("vertical", 0, 400, rect)).toBe(50);
      expect(computeSplitRatioFromPointer("vertical", 0, 345, rect)).toBe(36.3);
      expect(computeSplitRatioFromPointer("vertical", 0, 200, rect)).toBe(25);
      expect(computeSplitRatioFromPointer("vertical", 0, 600, rect)).toBe(75);
    });

    it("returns null for zero or negative host dimensions", () => {
      expect(
        computeSplitRatioFromPointer("horizontal", 100, 100, { left: 0, top: 0, width: 0, height: 400 }),
      ).toBeNull();
      expect(
        computeSplitRatioFromPointer("horizontal", 100, 100, { left: 0, top: 0, width: -10, height: 400 }),
      ).toBeNull();
      expect(
        computeSplitRatioFromPointer("vertical", 100, 100, { left: 0, top: 0, width: 800, height: 0 }),
      ).toBeNull();
      expect(
        computeSplitRatioFromPointer("vertical", 100, 100, { left: 0, top: 0, width: 800, height: -5 }),
      ).toBeNull();
    });
  });

  describe("computeSplitRatioFromKey", () => {
    it("steps and clamps horizontal split ratios on ArrowLeft, ArrowRight, Home, and End", () => {
      expect(computeSplitRatioFromKey("horizontal", "ArrowLeft", 50)).toBe(45);
      expect(computeSplitRatioFromKey("horizontal", "ArrowLeft", 27)).toBe(25);
      expect(computeSplitRatioFromKey("horizontal", "ArrowRight", 50)).toBe(55);
      expect(computeSplitRatioFromKey("horizontal", "ArrowRight", 73)).toBe(75);
      expect(computeSplitRatioFromKey("horizontal", "Home", 60)).toBe(25);
      expect(computeSplitRatioFromKey("horizontal", "End", 40)).toBe(75);
    });

    it("ignores vertical arrows and unrelated keys on horizontal axis", () => {
      expect(computeSplitRatioFromKey("horizontal", "ArrowUp", 50)).toBeNull();
      expect(computeSplitRatioFromKey("horizontal", "ArrowDown", 50)).toBeNull();
      expect(computeSplitRatioFromKey("horizontal", "Enter", 50)).toBeNull();
      expect(computeSplitRatioFromKey("horizontal", "Tab", 50)).toBeNull();
    });

    it("steps and clamps vertical split ratios on ArrowUp, ArrowDown, Home, and End", () => {
      expect(computeSplitRatioFromKey("vertical", "ArrowUp", 50)).toBe(45);
      expect(computeSplitRatioFromKey("vertical", "ArrowUp", 26)).toBe(25);
      expect(computeSplitRatioFromKey("vertical", "ArrowDown", 50)).toBe(55);
      expect(computeSplitRatioFromKey("vertical", "ArrowDown", 74)).toBe(75);
      expect(computeSplitRatioFromKey("vertical", "Home", 60)).toBe(25);
      expect(computeSplitRatioFromKey("vertical", "End", 40)).toBe(75);
    });

    it("ignores horizontal arrows and unrelated keys on vertical axis", () => {
      expect(computeSplitRatioFromKey("vertical", "ArrowLeft", 50)).toBeNull();
      expect(computeSplitRatioFromKey("vertical", "ArrowRight", 50)).toBeNull();
      expect(computeSplitRatioFromKey("vertical", "Escape", 50)).toBeNull();
    });
  });

  describe("resolveLiveUpdateToggle", () => {
    it("pauses live updates without changing previewed content", () => {
      expect(resolveLiveUpdateToggle(true, "<p>old</p>", "<p>new</p>")).toEqual({
        liveAutoUpdate: false,
        previewedContent: "<p>old</p>",
      });
    });

    it("resumes live updates and flushes pending draft content when stale", () => {
      expect(resolveLiveUpdateToggle(false, "<p>old</p>", "<p>new</p>")).toEqual({
        liveAutoUpdate: true,
        previewedContent: "<p>new</p>",
      });
    });

    it("resumes live updates and keeps previewed content when already in sync", () => {
      expect(resolveLiveUpdateToggle(false, "<p>same</p>", "<p>same</p>")).toEqual({
        liveAutoUpdate: true,
        previewedContent: "<p>same</p>",
      });
    });
  });
});
