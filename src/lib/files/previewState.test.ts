import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import {
  createPreviewViewModeStore,
  formatBytes,
  normalizeRepoKey,
  PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH,
  PREVIEW_TOOLBAR_INLINE_MIN_WIDTH,
  resolvePreviewLayout,
  resolveSplitDirection,
} from "./previewState";

describe("previewState", () => {
  it("resolves layout breakpoints identically at unmeasured, compact, and wide widths", () => {
    expect(resolvePreviewLayout(0)).toEqual({
      mode: "unmeasured",
      splitDirection: "horizontal",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(Number.NaN)).toEqual({
      mode: "unmeasured",
      splitDirection: "horizontal",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(PREVIEW_TOOLBAR_INLINE_MIN_WIDTH - 1)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "stacked",
    });
    expect(resolvePreviewLayout(PREVIEW_TOOLBAR_INLINE_MIN_WIDTH)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH - 1)).toEqual({
      mode: "compact",
      splitDirection: "vertical",
      toolbar: "inline",
    });
    expect(resolvePreviewLayout(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH)).toEqual({
      mode: "wide",
      splitDirection: "horizontal",
      toolbar: "inline",
    });
  });

  it("resolves split direction and toggle availability", () => {
    expect(resolveSplitDirection(500, "horizontal")).toEqual({
      direction: "vertical",
      canToggle: false,
    });
    expect(resolveSplitDirection(700, "vertical")).toEqual({
      direction: "vertical",
      canToggle: true,
    });
    expect(resolveSplitDirection(700, "horizontal")).toEqual({
      direction: "horizontal",
      canToggle: true,
    });
  });

  it("normalizes repo keys and formats byte counts", () => {
    expect(normalizeRepoKey(null)).toBeNull();
    expect(normalizeRepoKey("   ")).toBeNull();
    expect(normalizeRepoKey(" /repo/path/// ")).toBe("/repo/path");
    expect(normalizeRepoKey("C:\\repo\\")).toBe("C:\\repo");

    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1024)).toBe("1.0 KiB");
    expect(formatBytes(1536)).toBe("1.5 KiB");
  });

  it("creates isolated view-mode stores with TTL, fallback paths, and LRU memory", () => {
    const htmlStore = createPreviewViewModeStore({
      isMatchingFile: (p) => p.endsWith(".html"),
      ttlMs: 1000,
      maxRemembered: 2,
    });
    const svgStore = createPreviewViewModeStore({
      isMatchingFile: (p) => p.endsWith(".svg"),
      ttlMs: 1000,
      maxRemembered: 2,
    });

    expect(htmlStore.requestViewMode("/repo", "icon.svg", "split", 100)).toBe(false);
    expect(htmlStore.requestViewMode("/repo/", "./docs/index.html", "split", 100, "index.html")).toBe(true);
    expect(get(svgStore.requestStore)).toBeNull();

    const req = get(htmlStore.requestStore);
    expect(req).not.toBeNull();
    expect(htmlStore.matchViewMode(req, "/repo", "docs/index.html", 500)).toEqual({
      mode: "split",
      nonce: req!.nonce,
    });
    expect(htmlStore.matchViewMode(req, "/repo", "index.html", 500)).toEqual({
      mode: "split",
      nonce: req!.nonce,
    });
    // Expired
    expect(htmlStore.matchViewMode(req, "/repo", "docs/index.html", 1200)).toBeNull();

    // Clear only if matching
    htmlStore.clearViewModeIfMatches("/other", "docs/index.html", 500);
    expect(get(htmlStore.requestStore)).not.toBeNull();
    htmlStore.clearViewModeIfMatches("/repo", "docs/index.html", 500);
    expect(get(htmlStore.requestStore)).toBeNull();

    // LRU remembered modes (capacity 2)
    htmlStore.rememberViewMode("/repo", "a.html", "code");
    htmlStore.rememberViewMode("/repo", "b.html", "split");
    htmlStore.rememberViewMode("/repo", "c.html", "preview");
    expect(htmlStore.recalledViewMode("/repo", "a.html")).toBeNull();
    expect(htmlStore.recalledViewMode("/repo", "b.html")).toBe("split");
    expect(htmlStore.recalledViewMode("/repo", "c.html")).toBe("preview");

    htmlStore.clearRememberedViewModes();
    expect(htmlStore.recalledViewMode("/repo", "b.html")).toBeNull();
  });
});
