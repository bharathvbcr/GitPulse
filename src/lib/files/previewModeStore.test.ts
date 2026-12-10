import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { createPreviewModeStore, PREVIEW_MODE_TTL_MS } from "./previewModeStore";

describe("previewModeStore", () => {
  it("isolates independent store instances", () => {
    const storeA = createPreviewModeStore({
      isSupportedFile: (p) => Boolean(p?.endsWith(".html")),
    });
    const storeB = createPreviewModeStore({
      isSupportedFile: (p) => Boolean(p?.endsWith(".svg")),
    });

    expect(storeA.request("/repo", "index.html", "split", 1000)).toBe(true);
    expect(get(storeA.requestStore)?.mode).toBe("split");
    expect(get(storeB.requestStore)).toBeNull();

    storeA.remember("/repo", "index.html", "code");
    expect(storeA.recalled("/repo", "index.html")).toBe("code");
    expect(storeB.recalled("/repo", "index.html")).toBeNull();
  });

  it("enforces monotonic nonces, TTL expiry, fallback paths, and 64-entry LRU eviction", () => {
    const store = createPreviewModeStore({
      isSupportedFile: (p) => Boolean(p?.endsWith(".html")),
    });

    expect(store.request("/repo/", "./docs\\page.html", "split", 1000, "./fallback.html")).toBe(
      true,
    );
    const first = get(store.requestStore);
    expect(first?.nonce).toBe(1);
    expect(store.match(first, "/repo", "docs/page.html", 1000 + PREVIEW_MODE_TTL_MS)).toEqual({
      mode: "split",
      nonce: 1,
    });
    expect(store.match(first, "/repo", "fallback.html", 1000)).toEqual({
      mode: "split",
      nonce: 1,
    });
    expect(store.match(first, "/repo", "docs/page.html", 1000 + PREVIEW_MODE_TTL_MS + 1)).toBeNull();

    expect(store.request("/repo", "docs/page.html", "code", 2000)).toBe(true);
    expect(get(store.requestStore)?.nonce).toBe(2);

    store.clearIfMatches("/repo", "docs/page.html", 2500);
    expect(get(store.requestStore)).toBeNull();

    for (let i = 0; i < 65; i++) {
      store.remember("/repo", `file-${i}.html`, "split");
    }
    expect(store.recalled("/repo", "file-0.html")).toBeNull();
    expect(store.recalled("/repo", "file-1.html")).toBe("split");
    expect(store.recalled("/repo", "file-64.html")).toBe("split");
  });
});
