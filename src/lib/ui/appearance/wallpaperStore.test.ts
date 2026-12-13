import { describe, expect, it, vi } from "vitest";
import {
  MAX_WALLPAPER_EDGE,
  MAX_WALLPAPER_SOURCE_BYTES,
  MAX_WALLPAPER_VIDEO_BITRATE_BPS,
  MAX_WALLPAPER_VIDEO_BYTES,
  MAX_WALLPAPER_VIDEO_DURATION_S,
  WALLPAPER_ACCEPT,
  WALLPAPER_TYPES,
  WALLPAPER_VIDEO_TYPES,
  checkWallpaperFile,
  checkWallpaperVideoMetadata,
  fitWithin,
  isStored,
  isStoredVideo,
} from "./wallpaperStore";

const file = (type: string, size = 1024, name = "photo.png") => ({ type, size, name });

/** Minimal in-memory IndexedDB fake supporting v1->v2 upgrades and store-level transaction tracking. */
function createFakeIndexedDb(initial?: { version: number; stores: Record<string, Map<string, unknown>> }) {
  let dbVersion = initial?.version ?? 0;
  const stores = new Map<string, Map<string, unknown>>();
  if (initial) {
    for (const [name, map] of Object.entries(initial.stores)) {
      stores.set(name, new Map(map));
    }
  }
  const transactions: { stores: string[]; mode: IDBTransactionMode }[] = [];

  const makeObjectStore = (name: string) => ({
    get(key: string) {
      const req: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null };
      queueMicrotask(() => {
        req.result = stores.get(name)?.get(key);
        if (typeof req.onsuccess === "function") (req.onsuccess as () => void)();
      });
      return req;
    },
    put(value: unknown, key: string) {
      const req: Record<string, unknown> = { result: key, error: null, onsuccess: null, onerror: null };
      stores.get(name)?.set(key, value);
      queueMicrotask(() => {
        if (typeof req.onsuccess === "function") (req.onsuccess as () => void)();
      });
      return req;
    },
    delete(key: string) {
      const req: Record<string, unknown> = { result: undefined, error: null, onsuccess: null, onerror: null };
      stores.get(name)?.delete(key);
      queueMicrotask(() => {
        if (typeof req.onsuccess === "function") (req.onsuccess as () => void)();
      });
      return req;
    },
  });

  const makeDb = () => ({
    objectStoreNames: {
      contains: (name: string) => stores.has(name),
    },
    createObjectStore: (name: string) => {
      if (!stores.has(name)) stores.set(name, new Map());
      return makeObjectStore(name);
    },
    transaction: (storeNames: string | string[], mode: IDBTransactionMode) => {
      const list = Array.isArray(storeNames) ? storeNames : [storeNames];
      transactions.push({ stores: list, mode });
      const tx: Record<string, unknown> = {
        error: null,
        oncomplete: null,
        onerror: null,
        onabort: null,
        objectStore: (name: string) => {
          if (!list.includes(name) || !stores.has(name)) {
            throw new Error(`Store ${name} not in transaction`);
          }
          return makeObjectStore(name);
        },
      };
      queueMicrotask(() => {
        queueMicrotask(() => {
          if (typeof tx.oncomplete === "function") (tx.oncomplete as () => void)();
        });
      });
      return tx;
    },
    close: () => {},
  });

  const indexedDB = {
    open: (_name: string, requestedVersion: number) => {
      const db = makeDb();
      const req: Record<string, unknown> = {
        result: db,
        error: null,
        transaction: null,
        onerror: null,
        onsuccess: null,
        onupgradeneeded: null,
        onblocked: null,
      };
      queueMicrotask(() => {
        if (dbVersion > requestedVersion) {
          req.error = Object.assign(
            new Error(`The requested version (${requestedVersion}) is less than the existing version (${dbVersion}).`),
            { name: "VersionError" },
          );
          if (typeof req.onerror === "function") (req.onerror as () => void)();
          return;
        }
        if (dbVersion < requestedVersion) {
          const oldVersion = dbVersion;
          dbVersion = requestedVersion;
          req.transaction = {
            objectStore: (name: string) => makeObjectStore(name),
          };
          if (typeof req.onupgradeneeded === "function") {
            (req.onupgradeneeded as (ev: { oldVersion: number; newVersion: number }) => void)({
              oldVersion,
              newVersion: requestedVersion,
            });
          }
          // Flush migration microtasks before firing onsuccess.
          queueMicrotask(() => {
            queueMicrotask(() => {
              if (typeof req.onsuccess === "function") (req.onsuccess as () => void)();
            });
          });
          return;
        }
        if (typeof req.onsuccess === "function") (req.onsuccess as () => void)();
      });
      return req;
    },
  };

  return { indexedDB, stores, transactions, getVersion: () => dbVersion };
}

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

  it("holds videos to the 50 MiB cap and refuses empty ones", () => {
    expect(MAX_WALLPAPER_VIDEO_BYTES).toBe(50 * 1024 * 1024);
    expect(checkWallpaperFile(file("video/mp4", MAX_WALLPAPER_VIDEO_BYTES, "a.mp4")).ok).toBe(true);
    const over = checkWallpaperFile(file("video/mp4", MAX_WALLPAPER_VIDEO_BYTES + 1, "a.mp4"));
    expect(over.ok).toBe(false);
    if (!over.ok) expect(over.reason).toContain("50 MB");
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

describe("checkWallpaperVideoMetadata", () => {
  const valid = { width: 1920, height: 1080, duration: 20, bytes: 10 * 1024 * 1024 };

  it("accepts a video within resolution, duration, size, and bitrate caps", () => {
    const result = checkWallpaperVideoMetadata(valid);
    expect(result.ok).toBe(true);
    if (result.ok) {
      expect(result.averageBitrateBps).toBe((valid.bytes * 8) / valid.duration);
    }
  });

  it("refuses 4K (3840x2160) and portrait videos exceeding MAX_WALLPAPER_EDGE", () => {
    const fourK = checkWallpaperVideoMetadata({ ...valid, width: 3840, height: 2160 });
    expect(fourK.ok).toBe(false);
    if (!fourK.ok) {
      expect(fourK.reason).toContain("3840×2160");
      expect(fourK.reason).toContain(`${MAX_WALLPAPER_EDGE}px`);
    }
    const tall = checkWallpaperVideoMetadata({ ...valid, width: 1440, height: 2561 });
    expect(tall.ok).toBe(false);
  });

  it("refuses videos over 50 MiB", () => {
    const huge = checkWallpaperVideoMetadata({ ...valid, bytes: MAX_WALLPAPER_VIDEO_BYTES + 1, duration: 60 });
    expect(huge.ok).toBe(false);
    if (!huge.ok) expect(huge.reason).toContain("50 MB");
  });

  it("refuses videos over 60 seconds or with unreadable duration", () => {
    const tooLong = checkWallpaperVideoMetadata({ ...valid, duration: MAX_WALLPAPER_VIDEO_DURATION_S + 1 });
    expect(tooLong.ok).toBe(false);
    if (!tooLong.ok) expect(tooLong.reason).toContain(`${MAX_WALLPAPER_VIDEO_DURATION_S}-second`);

    expect(checkWallpaperVideoMetadata({ ...valid, duration: 0 }).ok).toBe(false);
    expect(checkWallpaperVideoMetadata({ ...valid, duration: Number.NaN }).ok).toBe(false);
    expect(checkWallpaperVideoMetadata({ ...valid, duration: Number.POSITIVE_INFINITY }).ok).toBe(false);
  });

  it("refuses videos exceeding 12 Mbps average bitrate", () => {
    // 20 MB over 10 s = 16.78 Mbps > 12 Mbps
    const highBitrate = checkWallpaperVideoMetadata({ ...valid, bytes: 20 * 1024 * 1024, duration: 10 });
    expect(highBitrate.ok).toBe(false);
    if (!highBitrate.ok) {
      expect(highBitrate.reason).toContain(`${MAX_WALLPAPER_VIDEO_BITRATE_BPS / 1_000_000} Mbps`);
    }
    // Exactly 12 Mbps is accepted: 15_000_000 bytes over 10 s = 12_000_000 bps
    expect(checkWallpaperVideoMetadata({ ...valid, bytes: 15_000_000, duration: 10 }).ok).toBe(true);
  });

  it("refuses videos with zero dimensions or empty bytes", () => {
    expect(checkWallpaperVideoMetadata({ ...valid, width: 0 }).ok).toBe(false);
    expect(checkWallpaperVideoMetadata({ ...valid, height: 0 }).ok).toBe(false);
    expect(checkWallpaperVideoMetadata({ ...valid, bytes: 0 }).ok).toBe(false);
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

  it("reads a legacy v1 video record, and refuses one whose video is not bytes of a video type", () => {
    const video = new ArrayBuffer(8);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video, videoType: "video/mp4" })).toBe(true);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video, videoType: "text/html" })).toBe(false);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video })).toBe(false);
    expect(isStored({ blob: still, name: "loop.mp4", width: 10, height: 10, savedAt: 1, video: "blob:x", videoType: "video/mp4" })).toBe(false);
    expect(isStored({ name: "no still", width: 10, height: 10 })).toBe(false);
  });

  it("reads a v2 metadata-only video record and validates stored video bytes", () => {
    const bytes = new ArrayBuffer(8);
    expect(
      isStored({
        blob: bytes,
        blobType: "image/jpeg",
        name: "loop.mp4",
        width: 1920,
        height: 1080,
        savedAt: 1,
        hasVideo: true,
        videoWidth: 1920,
        videoHeight: 1080,
        videoDuration: 15,
        videoBytes: 4096,
        videoType: "video/mp4",
      }),
    ).toBe(true);
    expect(isStored({ blob: bytes, blobType: "image/jpeg", name: "loop.mp4", width: 10, height: 10, savedAt: 1, hasVideo: true })).toBe(false);
    expect(isStoredVideo({ video: new ArrayBuffer(16), videoType: "video/mp4", savedAt: 1 })).toBe(true);
    expect(isStoredVideo({ video: new ArrayBuffer(16), videoType: "text/html", savedAt: 1 })).toBe(false);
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

describe("IndexedDB v2 split storage, migration, and lazy video lease", () => {
  it("migrates a v1 record with inline video bytes into the videos store and preserves still + metadata", async () => {
    const { get } = await import("svelte/store");
    const restoreWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
    const restoreIdb = Object.getOwnPropertyDescriptor(globalThis, "indexedDB");
    const createdBlobs: Blob[] = [];
    const revokedUrls: string[] = [];
    let urlSeq = 0;
    const createSpy = vi.spyOn(URL, "createObjectURL").mockImplementation((blob: Blob | MediaSource) => {
      createdBlobs.push(blob as Blob);
      urlSeq += 1;
      return `blob:test-${urlSeq}`;
    });
    const revokeSpy = vi.spyOn(URL, "revokeObjectURL").mockImplementation((url: string) => {
      revokedUrls.push(url);
    });

    const stillBytes = new ArrayBuffer(12);
    const videoBytes = new ArrayBuffer(256);
    const fakeIdb = createFakeIndexedDb({
      version: 1,
      stores: {
        images: new Map([
          [
            "custom",
            {
              blob: stillBytes,
              blobType: "image/jpeg",
              name: "legacy.mp4",
              width: 1920,
              height: 1080,
              savedAt: 12345,
              video: videoBytes,
              videoType: "video/mp4",
            },
          ],
        ]),
      },
    });

    try {
      Object.defineProperty(globalThis, "window", { value: {}, configurable: true, writable: true });
      Object.defineProperty(globalThis, "indexedDB", { value: fakeIdb.indexedDB, configurable: true, writable: true });
      vi.resetModules();
      const mod = await import("./wallpaperStore");

      await mod.loadWallpaper();

      // Database upgraded to version 2 and migrated the video bytes out of `images`.
      expect(fakeIdb.getVersion()).toBe(2);
      const migratedImage = fakeIdb.stores.get("images")?.get("custom") as Record<string, unknown>;
      const migratedVideo = fakeIdb.stores.get("videos")?.get("custom") as Record<string, unknown>;
      expect(migratedImage.video).toBeUndefined();
      expect(migratedImage.hasVideo).toBe(true);
      expect(migratedImage.videoBytes).toBe(256);
      expect(migratedImage.videoType).toBe("video/mp4");
      expect(migratedVideo.video).toBe(videoBytes);
      expect(migratedVideo.videoType).toBe("video/mp4");

      // Loading wallpaper read ONLY the `images` store and minted only the still URL (zero video Blob URLs).
      expect(fakeIdb.transactions).toEqual([{ stores: ["images"], mode: "readonly" }]);
      expect(createdBlobs).toHaveLength(1);
      expect(createdBlobs[0].type).toBe("image/jpeg");

      const state = get(mod.customWallpaper);
      expect(state.status).toBe("ready");
      if (state.status === "ready") {
        expect(state.url).toBe("blob:test-1");
        expect(state.hasVideo).toBe(true);
        expect(state.name).toBe("legacy.mp4");
      }

      // Acquiring a video lease reads `videos` on demand and mints one video Blob URL.
      const leased = await mod.acquireWallpaperVideoUrl({ profile: { tier: "roomy" }, pressure: "normal" });
      expect(leased).toBe("blob:test-2");
      expect(fakeIdb.transactions).toEqual([
        { stores: ["images"], mode: "readonly" },
        { stores: ["videos"], mode: "readonly" },
      ]);
      expect(createdBlobs).toHaveLength(2);
      expect(createdBlobs[1].type).toBe("video/mp4");

      // Releasing the lease revokes the video URL synchronously on the same tick.
      mod.releaseWallpaperVideoUrl(leased);
      expect(revokedUrls).toEqual(["blob:test-2"]);

      // Compact host under elevated pressure rejects the video lease without touching IndexedDB.
      const txCountBefore = fakeIdb.transactions.length;
      const denied = await mod.acquireWallpaperVideoUrl({ profile: { tier: "compact" }, pressure: "warn" });
      expect(denied).toBeNull();
      expect(fakeIdb.transactions.length).toBe(txCountBefore);
    } finally {
      createSpy.mockRestore();
      revokeSpy.mockRestore();
      if (restoreWindow) Object.defineProperty(globalThis, "window", restoreWindow);
      else Reflect.deleteProperty(globalThis, "window");
      if (restoreIdb) Object.defineProperty(globalThis, "indexedDB", restoreIdb);
      else Reflect.deleteProperty(globalThis, "indexedDB");
      vi.resetModules();
    }
  });
});

describe("IndexedDB downgrade safety", () => {
  it("reports a downgrade-safe message on VersionError without deleting the database", async () => {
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
              error: Object.assign(new Error("The requested version (2) is less than the existing version (3)."), {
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
