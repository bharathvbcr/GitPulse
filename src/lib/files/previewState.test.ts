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
  it("resolves preview layout thresholds and unmeasured widths", () => {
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
    expect(resolvePreviewLayout(PREVIEW_SPLIT_HORIZONTAL_MIN_WIDTH)).toEqual({
      mode: "wide",
      splitDirection: "horizontal",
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

  it("resolves split direction preferences against width breakpoints", () => {
    expect(resolveSplitDirection(800, "vertical")).toEqual({
      direction: "vertical",
      canToggle: true,
    });
    expect(resolveSplitDirection(800, "horizontal")).toEqual({
      direction: "horizontal",
      canToggle: true,
    });
    expect(resolveSplitDirection(500, "horizontal")).toEqual({
      direction: "vertical",
      canToggle: false,
    });
  });

  it("normalizes repo keys and formats byte counts", () => {
    expect(normalizeRepoKey(null)).toBeNull();
    expect(normalizeRepoKey("   ")).toBeNull();
    expect(normalizeRepoKey(" /repo/app/// ")).toBe("/repo/app");
    expect(normalizeRepoKey("C:\\repo\\app\\\\")).toBe("C:\\repo\\app");

    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(1023)).toBe("1023 B");
    expect(formatBytes(1024)).toBe("1.0 KiB");
    expect(formatBytes(1536)).toBe("1.5 KiB");
  });

  it("creates isolated preview view-mode stores with TTL, nonces, fallback paths, and LRU eviction", () => {
    const htmlStore = createPreviewViewModeStore({
      isValidFile: (p) => p.endsWith(".html"),
      maxPathLength: 64,
      ttlMs: 1000,
      maxRemembered: 2,
    });
    const svgStore = createPreviewViewModeStore({
      isValidFile: (p) => p.endsWith(".svg"),
      maxPathLength: 64,
      ttlMs: 1000,
      maxRemembered: 2,
    });

    expect(htmlStore.requestViewMode("/repo", "index.svg", "split", 100)).toBe(false);
    expect(htmlStore.requestViewMode("/repo/", "./docs/index.html", "split", 100, "index.html")).toBe(
      true,
    );
    expect(svgStore.requestViewMode("/repo", "logo.svg", "code", 100)).toBe(true);

    const htmlReq = get(htmlStore.request);
    const svgReq = get(svgStore.request);
    expect(htmlReq?.mode).toBe("split");
    expect(svgReq?.mode).toBe("code");
    expect(htmlStore.matchViewMode(htmlReq, "/repo", "docs/index.html", 500)).toEqual({
      mode: "split",
      nonce: 1,
    });
    expect(htmlStore.matchViewMode(htmlReq, "/repo", "index.html", 500)).toEqual({
      mode: "split",
      nonce: 1,
    });
    expect(htmlStore.matchViewMode(htmlReq, "/other", "docs/index.html", 500)).toBeNull();
    expect(htmlStore.matchViewMode(htmlReq, "/repo", "docs/index.html", 1200)).toBeNull();

    // Clearing htmlStore does not affect svgStore
    htmlStore.clearViewModeIfMatches("/repo", "docs/index.html", 500);
    expect(get(htmlStore.request)).toBeNull();
    expect(get(svgStore.request)?.mode).toBe("code");

    // LRU eviction at maxRemembered = 2
    htmlStore.rememberViewMode("/repo", "a.html", "code");
    htmlStore.rememberViewMode("/repo", "b.html", "split");
    htmlStore.rememberViewMode("/repo", "a.html", "preview"); // refresh a.html
    htmlStore.rememberViewMode("/repo", "c.html", "code"); // evicts b.html
    expect(htmlStore.recalledViewMode("/repo", "a.html")).toBe("preview");
    expect(htmlStore.recalledViewMode("/repo", "b.html")).toBeNull();
    expect(htmlStore.recalledViewMode("/repo", "c.html")).toBe("code");
    expect(svgStore.recalledViewMode("/repo", "a.html")).toBeNull();
  });
});
