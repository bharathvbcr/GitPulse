import { describe, expect, it } from "vitest";
import {
  MAX_WALLPAPER_EDGE,
  MAX_WALLPAPER_SOURCE_BYTES,
  MAX_WALLPAPER_VIDEO_BYTES,
  WALLPAPER_ACCEPT,
  WALLPAPER_TYPES,
  WALLPAPER_VIDEO_TYPES,
  checkWallpaperFile,
  fitWithin,
  isScopedWallpaperVideoUrl,
  isStored,
  stripLegacyVideoBuffer,
} from "./wallpaperStore";

const file = (type: string, size = 1024, name = "photo.png") => ({ type, size, name });

describe("checkWallpaperFile", () => {
  it("accepts the raster types", () => {
    for (const type of ["image/png", "image/jpeg", "image/webp", "image/gif", "image/avif"]) {
      expect(checkWallpaperFile(file(type)).ok, type).toBe(true);
    }
  });

  it("refuses SVG by type and by name, since an SVG is a document rather than a picture", () => {
    expect(checkWallpaperFile(file("image/svg+xml", 10, "a.svg")).ok).toBe(false);
    expect(checkWallpaperFile(file("image/png", 10, "sneaky.svg")).ok).toBe(false);
    expect(checkWallpaperFile(file("image/png", 10, "sneaky.SVGZ")).ok).toBe(false);
  });

  it("refuses non-images, empty files and files past the cap", () => {
    expect(checkWallpaperFile(file("text/html")).ok).toBe(false);
    expect(checkWallpaperFile(file("")).ok).toBe(false);
    expect(checkWallpaperFile(file("image/png", 0)).ok).toBe(false);
    expect(checkWallpaperFile(file("image/png", MAX_WALLPAPER_SOURCE_BYTES + 1)).ok).toBe(false);
    expect(checkWallpaperFile(file("image/png", MAX_WALLPAPER_SOURCE_BYTES)).ok).toBe(true);
  });
});

describe("checkWallpaperFile for videos", () => {
  it("offers MP4, WebM and MOV to the decoder, as videos", () => {
    for (const type of WALLPAPER_VIDEO_TYPES) {
      const result = checkWallpaperFile(file(type, 1024, "loop.mp4"));
      expect(result.ok && result.kind, type).toBe("video");
    }
    const image = checkWallpaperFile(file("image/png"));
    expect(image.ok && image.kind).toBe("image");
  });

  it("holds videos to their own cap and refuses empty ones", () => {
    expect(checkWallpaperFile(file("video/mp4", MAX_WALLPAPER_VIDEO_BYTES, "a.mp4")).ok).toBe(true);
    expect(checkWallpaperFile(file("video/mp4", MAX_WALLPAPER_VIDEO_BYTES + 1, "a.mp4")).ok).toBe(false);
    expect(checkWallpaperFile(file("video/mp4", 0, "a.mp4")).ok).toBe(false);
  });

  it("names both kinds when it refuses a type", () => {
    const refused = checkWallpaperFile(file("video/x-msvideo", 10, "clip.avi"));
    expect(refused.ok).toBe(false);
    if (!refused.ok) expect(refused.reason).toContain("MP4, WebM or MOV");
  });

  it("offers every image and video type in the picker", () => {
    for (const type of [...WALLPAPER_TYPES, ...WALLPAPER_VIDEO_TYPES]) expect(WALLPAPER_ACCEPT.split(",")).toContain(type);
  });
});

describe("stored wallpaper records", () => {
  const still = new Blob(["jpeg"], { type: "image/jpeg" });

  it("reads a record saved before videos existed as an image", () => {
    expect(isStored({ blob: still, name: "old.jpg", width: 10, height: 10, savedAt: 1 })).toBe(true);
  });

  it("reads a still saved as bytes only with an image type", () => {
    const bytes = new ArrayBuffer(8);
    expect(isStored({ blob: bytes, blobType: "image/jpeg", name: "new.jpg", width: 10, height: 10, savedAt: 1 })).toBe(true);
    expect(isStored({ blob: bytes, name: "new.jpg", width: 10, height: 10, savedAt: 1 })).toBe(false);
    expect(isStored({ blob: bytes, blobType: "text/html", name: "new.jpg", width: 10, height: 10, savedAt: 1 })).toBe(false);
  });

  it("reads a video record, and refuses one whose video is not bytes of a video type", () => {
    const video = new ArrayBuffer(8);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video, videoType: "video/mp4" })).toBe(true);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video, videoType: "text/html" })).toBe(false);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video })).toBe(false);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video: "blob:x", videoType: "video/mp4" })).toBe(false);
    expect(isStored({ name: "no still", width: 10, height: 10 })).toBe(false);
  });
});

describe("fitWithin", () => {
  it("never upscales", () => {
    expect(fitWithin(800, 600)).toEqual({ width: 800, height: 600 });
  });

  it("holds the longest edge to the cap and keeps the aspect", () => {
    expect(fitWithin(6000, 4000)).toEqual({ width: MAX_WALLPAPER_EDGE, height: 1707 });
    expect(fitWithin(1000, 5120)).toEqual({ width: 500, height: MAX_WALLPAPER_EDGE });
  });

  it("never returns a zero dimension", () => {
    expect(fitWithin(100_000, 1)).toEqual({ width: MAX_WALLPAPER_EDGE, height: 1 });
  });
});

describe("IndexedDB downgrade safety", () => {
  it("reports a downgrade-safe message on VersionError without deleting the database", async () => {
    const { vi } = await import("vitest");
    const { get } = await import("svelte/store");
    const restoreWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    const restoreIdb = Object.getOwnPropertyDescriptor(globalThis, "indexedDB");
    const deleteCalled = vi.fn();
    try {
      Object.defineProperty(globalThis, "window", {
        value: {},
        configurable: true,
        writable: true,
      });
      Object.defineProperty(globalThis, "indexedDB", {
        value: {
          deleteDatabase: deleteCalled,
          open: () => {
            const req: Record<string, unknown> = {
              error: Object.assign(new Error("The requested version (1) is less than the existing version (2)."), {
                name: "VersionError",
              }),
              onerror: null,
              onsuccess: null,
              onupgradeneeded: null,
              onblocked: null,
            };
            queueMicrotask(() => {
              if (typeof req.onerror === "function") (req.onerror as () => void)();
            });
            return req;
          },
        },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const mod = await import("./wallpaperStore");
      await mod.loadWallpaper();
      const state = get(mod.customWallpaper);
      expect(state.status).toBe("unavailable");
      if (state.status === "unavailable") {
        expect(state.reason).toContain("newer version of Waylode");
      }
      expect(deleteCalled).not.toHaveBeenCalled();
    } finally {
      if (restoreWindow) Object.defineProperty(globalThis, "window", restoreWindow);
      else Reflect.deleteProperty(globalThis, "window");
      if (restoreIdb) Object.defineProperty(globalThis, "indexedDB", restoreIdb);
      else Reflect.deleteProperty(globalThis, "indexedDB");
      vi.resetModules();
    }
  });
});

describe("native disk wallpaper protocol and legacy migration", () => {
  const still = new Blob(["jpeg"], { type: "image/jpeg" });

  it("validates only the scoped single-slot wallpaper protocol URL", () => {
    expect(isScopedWallpaperVideoUrl("waylode-wallpaper://localhost/custom")).toBe(true);
    expect(isScopedWallpaperVideoUrl("waylode-wallpaper://localhost/custom?v=1700-4096")).toBe(true);
    expect(isScopedWallpaperVideoUrl("http://waylode-wallpaper.localhost/custom?v=abc_1")).toBe(true);
    expect(isScopedWallpaperVideoUrl("waylode-wallpaper://localhost/../etc/passwd")).toBe(false);
    expect(isScopedWallpaperVideoUrl("waylode-wallpaper://localhost/other")).toBe(false);
    expect(isScopedWallpaperVideoUrl("https://evil.example/custom")).toBe(false);
    expect(isScopedWallpaperVideoUrl("blob:video")).toBe(false);
  });

  it("accepts disk-backed video records in isStored and strips legacy video buffers cleanly", () => {
    expect(
      isStored({
        blob: still,
        name: "clip.mp4",
        width: 1920,
        height: 1080,
        savedAt: 1,
        videoStreamUrl: "waylode-wallpaper://localhost/custom?v=1-2",
        videoType: "video/mp4",
        videoRevision: "1-2",
      }),
    ).toBe(true);

    expect(
      isStored({
        blob: still,
        name: "clip.mp4",
        width: 1920,
        height: 1080,
        savedAt: 1,
        videoStreamUrl: "waylode-wallpaper://localhost/other",
        videoType: "video/mp4",
      }),
    ).toBe(false);

    const legacy = {
      blob: new ArrayBuffer(16),
      blobType: "image/jpeg",
      name: "old.mp4",
      width: 1280,
      height: 720,
      savedAt: 42,
      video: new ArrayBuffer(1024),
      videoType: "video/mp4",
    };
    const cleaned = stripLegacyVideoBuffer(legacy);
    expect(cleaned.video).toBeUndefined();
    expect(cleaned.videoType).toBeUndefined();
    expect(cleaned.blob).toBe(legacy.blob);
    expect(cleaned.name).toBe("old.mp4");
  });

  it("refuses WebView File video save in Tauri without calling file.arrayBuffer()", async () => {
    const { vi } = await import("vitest");
    const restoreWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    try {
      Object.defineProperty(globalThis, "window", {
        value: { __TAURI_INTERNALS__: {} },
        configurable: true,
        writable: true,
      });
      vi.resetModules();
      const mod = await import("./wallpaperStore");
      const arrayBuffer = vi.fn(() => Promise.resolve(new ArrayBuffer(8)));
      const fakeFile = {
        name: "huge.mp4",
        type: "video/mp4",
        size: 1024 * 1024,
        arrayBuffer,
      } as unknown as File;
      const res = await mod.saveWallpaper(fakeFile);
      expect(res.ok).toBe(false);
      expect(arrayBuffer).not.toHaveBeenCalled();
    } finally {
      if (restoreWindow) Object.defineProperty(globalThis, "window", restoreWindow);
      else Reflect.deleteProperty(globalThis, "window");
      vi.resetModules();
    }
  });
});
