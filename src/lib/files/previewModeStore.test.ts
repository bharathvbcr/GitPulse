import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { createPreviewModeStore } from "./previewModeStore";

describe("createPreviewModeStore", () => {
  it("isolates one-shot requests and remembered modes between separate factory instances", () => {
    const htmlStore = createPreviewModeStore({
      matchesPath: (p) => Boolean(p && p.endsWith(".html")),
    });
    const svgStore = createPreviewModeStore({
      matchesPath: (p) => Boolean(p && p.endsWith(".svg")),
    });

    expect(htmlStore.requestViewMode("/repo", "index.html", "split", 1000)).toBe(true);
    expect(svgStore.requestViewMode("/repo", "index.html", "code", 1000)).toBe(false);
    expect(get(svgStore.request)).toBeNull();

    expect(svgStore.requestViewMode("/repo", "icon.svg", "code", 1000)).toBe(true);
    expect(htmlStore.matchViewMode(get(htmlStore.request), "/repo", "index.html", 1000)?.mode).toBe("split");
    expect(svgStore.matchViewMode(get(svgStore.request), "/repo", "icon.svg", 1000)?.mode).toBe("code");

    htmlStore.rememberViewMode("/repo", "index.html", "code");
    svgStore.rememberViewMode("/repo", "icon.svg", "split");
    expect(htmlStore.recalledViewMode("/repo", "index.html")).toBe("code");
    expect(svgStore.recalledViewMode("/repo", "index.html")).toBeNull();
    expect(svgStore.recalledViewMode("/repo", "icon.svg")).toBe("split");
  });

  it("evicts oldest remembered mode entries past maxRemembered (LRU)", () => {
    const store = createPreviewModeStore({
      matchesPath: () => true,
      maxRemembered: 2,
    });

    store.rememberViewMode("/repo", "a.html", "code");
    store.rememberViewMode("/repo", "b.html", "split");
    store.rememberViewMode("/repo", "a.html", "preview"); // refresh a.html
    store.rememberViewMode("/repo", "c.html", "code"); // evicts b.html

    expect(store.recalledViewMode("/repo", "a.html")).toBe("preview");
    expect(store.recalledViewMode("/repo", "b.html")).toBeNull();
    expect(store.recalledViewMode("/repo", "c.html")).toBe("code");
  });

  it("expires one-shot requests past ttlMs and clears matching requests", () => {
    const store = createPreviewModeStore({
      matchesPath: (p) => Boolean(p && p.endsWith(".html")),
      ttlMs: 500,
    });

    expect(store.requestViewMode("/repo/", "./docs/a.html", "split", 1000, "docs/fallback.html")).toBe(true);
    expect(store.matchViewMode(get(store.request), "/repo", "docs/fallback.html", 1400)?.mode).toBe("split");
    expect(store.matchViewMode(get(store.request), "/repo", "docs/a.html", 1501)).toBeNull();

    store.clearViewModeIfMatches("/repo", "docs/a.html", 1200);
    expect(get(store.request)).toBeNull();
  });
});
