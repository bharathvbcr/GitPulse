import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { createPreviewViewModeStore } from "./previewViewModeStore";

type Mode = "preview" | "split" | "code";

describe("createPreviewViewModeStore", () => {
  it("isolates pending requests, nonces, and remembered caches across instances", () => {
    const svgStore = createPreviewViewModeStore<Mode>({
      matchesPath: (p) => p.endsWith(".svg"),
      maxPathLength: 256,
      ttlMs: 10_000,
    });
    const htmlStore = createPreviewViewModeStore<Mode>({
      matchesPath: (p) => p.endsWith(".html"),
      maxPathLength: 256,
      ttlMs: 10_000,
    });

    expect(svgStore.request("/repo", "icon.svg", "preview", 1000)).toBe(true);
    expect(htmlStore.request("/repo", "index.html", "split", 1000)).toBe(true);

    const svgReq = get(svgStore.requestStore);
    const htmlReq = get(htmlStore.requestStore);
    expect(svgReq?.path).toBe("icon.svg");
    expect(svgReq?.nonce).toBe(1);
    expect(htmlReq?.path).toBe("index.html");
    expect(htmlReq?.nonce).toBe(1);

    // Clearing one store does not affect the other.
    svgStore.clear();
    expect(get(svgStore.requestStore)).toBeNull();
    expect(get(htmlStore.requestStore)?.path).toBe("index.html");

    // Remembered LRU caches are isolated per instance.
    svgStore.remember("/repo", "shared/file", "code");
    htmlStore.remember("/repo", "shared/file", "preview");
    expect(svgStore.recalled("/repo", "shared/file")).toBe("code");
    expect(htmlStore.recalled("/repo", "shared/file")).toBe("preview");

    svgStore.clearRemembered();
    expect(svgStore.recalled("/repo", "shared/file")).toBeNull();
    expect(htmlStore.recalled("/repo", "shared/file")).toBe("preview");
  });

  it("normalizes repo and relative paths, validates constraints, and matches fallback paths", () => {
    const store = createPreviewViewModeStore<Mode>({
      matchesPath: (p) => p.endsWith(".svg"),
      maxPathLength: 24,
      ttlMs: 5_000,
    });

    // Rejects non-matching paths, empty paths, and paths over maxPathLength.
    expect(store.request("/repo", "", "preview", 1000)).toBe(false);
    expect(store.request("/repo", "readme.md", "preview", 1000)).toBe(false);
    expect(store.request("/repo", "a".repeat(21) + ".svg", "preview", 1000)).toBe(false);
    expect(get(store.requestStore)).toBeNull();

    // Accepts normalized path and fallbackPath; ignores non-matching or duplicate fallback.
    expect(
      store.request(" /repo/app/// ", ".\\icons\\logo.svg", "split", 1000, "./logo.svg"),
    ).toBe(true);

    const req = get(store.requestStore);
    expect(req).toEqual({
      repo: "/repo/app",
      path: "icons/logo.svg",
      fallbackPath: "logo.svg",
      mode: "split",
      at: 1000,
      nonce: 1,
    });

    expect(store.peekMatch(req, "/repo/app/", "./icons/logo.svg", 2000)).toBe(true);
    expect(store.peekMatch(req, "/repo/app", "logo.svg", 2000)).toBe(true);
    expect(store.peekMatch(req, "/other/repo", "icons/logo.svg", 2000)).toBe(false);
    expect(store.peekMatch(req, null, "icons/logo.svg", 2000)).toBe(true);

    expect(store.match(req, "/repo/app", "icons/logo.svg", 2000)).toEqual({
      mode: "split",
      nonce: 1,
    });

    // Duplicate or invalid fallbackPath is omitted.
    expect(store.request("/repo", "icons/logo.svg", "code", 2500, "./icons/logo.svg")).toBe(true);
    expect(get(store.requestStore)?.fallbackPath).toBeUndefined();
    expect(get(store.requestStore)?.nonce).toBe(2);

    expect(store.request("/repo", "icons/logo.svg", "preview", 2600, "not-svg.txt")).toBe(true);
    expect(get(store.requestStore)?.fallbackPath).toBeUndefined();
    expect(get(store.requestStore)?.nonce).toBe(3);
  });

  it("enforces TTL expiry across peekMatch, match, and clearIfMatches", () => {
    const store = createPreviewViewModeStore<Mode>({
      matchesPath: (p) => p.endsWith(".html"),
      maxPathLength: 256,
      ttlMs: 1_000,
    });

    expect(store.request("/repo", "docs/index.html", "preview", 5_000)).toBe(true);
    const req = get(store.requestStore);

    // At exact TTL boundary (5000 + 1000 = 6000), still valid.
    expect(store.peekMatch(req, "/repo", "docs/index.html", 6_000)).toBe(true);
    expect(store.match(req, "/repo", "docs/index.html", 6_000)).toEqual({
      mode: "preview",
      nonce: 1,
    });

    // Past TTL (6001), expired.
    expect(store.peekMatch(req, "/repo", "docs/index.html", 6_001)).toBe(false);
    expect(store.match(req, "/repo", "docs/index.html", 6_001)).toBeNull();

    // Non-matching path before TTL does not clear the request.
    store.clearIfMatches("/repo", "docs/other.html", 5_500);
    expect(get(store.requestStore)).not.toBeNull();

    // Past TTL, clearIfMatches clears even for a non-matching path.
    store.clearIfMatches("/repo", "docs/other.html", 6_001);
    expect(get(store.requestStore)).toBeNull();

    // Matching path before TTL clears the request.
    expect(store.request("/repo", "docs/index.html", "code", 7_000)).toBe(true);
    store.clearIfMatches("/repo/", "./docs/index.html", 7_200);
    expect(get(store.requestStore)).toBeNull();
  });

  it("evicts least-recently-remembered entries when exceeding maxRememberedModes", () => {
    const store = createPreviewViewModeStore<Mode>({
      matchesPath: () => true,
      maxPathLength: 256,
      ttlMs: 1_000,
      maxRememberedModes: 2,
    });

    store.remember("/repo", "a.svg", "preview");
    store.remember("/repo", "b.svg", "split");
    // Refresh "a.svg" so "b.svg" becomes the oldest entry.
    store.remember("/repo/", "./a.svg", "code");
    store.remember("/repo", "c.svg", "preview");

    expect(store.recalled("/repo", "a.svg")).toBe("code");
    expect(store.recalled("/repo", "b.svg")).toBeNull();
    expect(store.recalled("/repo", "c.svg")).toBe("preview");
    expect(store.recalled("/repo", "")).toBeNull();
  });
});
