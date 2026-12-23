// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Saving, loading and removing the wallpaper, over hand-made IndexedDB, canvas and video fakes. */

import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

type Handler = (() => void) | null;

function fakeIndexedDb() {
  const records = new Map<string, unknown>();
  const control = {
    records,
    created: [] as string[],
    closed: 0,
    /** Operations that abort, by name. */
    refuse: new Set<"put" | "delete" | "get">(),
    /** Accept every write, then abort at the commit. */
    failCommit: false,
    open: "ok" as "ok" | "blocked" | "error",
  };
  let hasStore = false;
  const db = {
    objectStoreNames: { contains: () => hasStore },
    createObjectStore(name: string) {
      hasStore = true;
      control.created.push(name);
    },
    close: () => void (control.closed += 1),
    transaction() {
      const transaction = {
        error: null as unknown,
        oncomplete: null as Handler,
        onerror: null as Handler,
        onabort: null as Handler,
        objectStore: () => ({
          get: (key: string) => operation("get", () => records.get(key)),
          put: (value: unknown, key: string) => operation("put", () => void records.set(key, value)),
          delete: (key: string) => operation("delete", () => void records.delete(key)),
        }),
      };
      function operation(kind: "get" | "put" | "delete", run: () => unknown) {
        const request = { result: undefined as unknown, error: null as unknown, onsuccess: null as Handler };
        queueMicrotask(() => {
          if (control.refuse.has(kind)) {
            request.error = Object.assign(new Error("disk is full"), { name: "QuotaExceededError" });
            transaction.onabort?.();
            return;
          }
          if (control.failCommit) {
            request.onsuccess?.();
            transaction.error = Object.assign(new Error("disk is full"), { name: "QuotaExceededError" });
            transaction.onabort?.();
            return;
          }
          request.result = run();
          request.onsuccess?.();
          transaction.oncomplete?.();
        });
        return request;
      }
      return transaction;
    },
  };
  const indexedDB = {
    open() {
      const request = {
        result: db,
        error: null as unknown,
        onupgradeneeded: null as Handler,
        onsuccess: null as Handler,
        onerror: null as Handler,
        onblocked: null as Handler,
      };
      queueMicrotask(() => {
        if (control.open === "blocked") return request.onblocked?.();
        if (control.open === "error") return request.onerror?.();
        request.onupgradeneeded?.();
        request.onsuccess?.();
      });
      return request;
    },
  };
  return { control, indexedDB };
}

/** What the next decoded picture or video does. */
const media = {
  bitmap: { width: 4000, height: 2000, close: vi.fn() },
  context: true,
  encodes: true,
  encodedBytesFail: false,
  video: { width: 1920, height: 1080, outcome: "loads" as "loads" | "errors" | "silent", seeks: true },
  drawn: [] as unknown[][],
  encodeArgs: [] as unknown[][],
  videos: [] as FakeVideo[],
};

class FakeVideo extends EventTarget {
  muted = false;
  playsInline = false;
  preload = "";
  error: { code: number; message: string } | null = null;
  videoWidth = media.video.width;
  videoHeight = media.video.height;
  released = false;
  loads = 0;
  set src(_url: string) {
    const outcome = media.video.outcome;
    if (outcome === "silent") return;
    queueMicrotask(() => {
      if (outcome === "errors") this.error = { code: 4, message: "no such codec" };
      this.dispatchEvent(new Event(outcome === "errors" ? "error" : "loadeddata"));
    });
  }
  set currentTime(_seconds: number) {
    if (media.video.seeks) queueMicrotask(() => this.dispatchEvent(new Event("seeked")));
  }
  removeAttribute() {
    this.released = true;
  }
  load() {
    this.loads += 1;
  }
}

const canvas = () => ({
  width: 0,
  height: 0,
  getContext: () => (media.context ? { drawImage: (...args: unknown[]) => void media.drawn.push(args) } : null),
  toBlob(done: (blob: Blob | null) => void, type: string, quality: number) {
    media.encodeArgs.push([type, quality]);
    if (!media.encodes) return done(null);
    const blob = new Blob(["still"], { type: "image/jpeg" });
    if (media.encodedBytesFail) blob.arrayBuffer = () => Promise.reject(new Error("blob gone"));
    done(blob);
  },
});

let db: ReturnType<typeof fakeIndexedDb>;
let made: string[] = [];
let revoked: string[] = [];

beforeEach(() => {
  vi.resetModules();
  db = fakeIndexedDb();
  made = [];
  revoked = [];
  Object.assign(media, { context: true, encodes: true, encodedBytesFail: false, drawn: [], encodeArgs: [], videos: [] });
  media.bitmap.close.mockClear();
  media.video = { width: 1920, height: 1080, outcome: "loads", seeks: true };
  vi.stubGlobal("window", {});
  vi.stubGlobal("indexedDB", db.indexedDB);
  vi.stubGlobal("createImageBitmap", vi.fn(async () => media.bitmap));
  vi.stubGlobal("document", {
    createElement(tag: string) {
      if (tag !== "video") return canvas();
      const video = new FakeVideo();
      media.videos.push(video);
      return video;
    },
  });
  vi.spyOn(URL, "createObjectURL").mockImplementation(() => {
    made.push(`blob:${made.length + 1}`);
    return made.at(-1)!;
  });
  vi.spyOn(URL, "revokeObjectURL").mockImplementation((url) => void revoked.push(url));
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const load = () => import("./wallpaperStore");
const picture = (name = "photo.png") => new File(["pixels"], name, { type: "image/png" });
const clip = (name = "loop.mp4") => new File(["frames"], name, { type: "video/mp4" });
const current = async () => {
  const store = await load();
  return get(store.customWallpaper);
};
const refusal = (result: { ok: boolean; reason?: string }) => (result.ok ? "" : result.reason!);

describe("saving an image", () => {
  it("stores a bounded JPEG, not the picked file, and shows it", async () => {
    const store = await load();
    await expect(store.saveWallpaper(picture(`${"n".repeat(200)}.png`))).resolves.toEqual({ ok: true });
    const record = db.control.records.get("custom") as Record<string, unknown>;
    expect(record).toMatchObject({ blobType: "image/jpeg", width: 2560, height: 1280 });
    expect(new TextDecoder().decode(record.blob as ArrayBuffer)).toBe("still");
    expect((record.name as string).length).toBe(120);
    expect(record.video).toBeUndefined();
    expect(media.drawn).toEqual([[media.bitmap, 0, 0, 2560, 1280]]);
    expect(media.encodeArgs).toEqual([["image/jpeg", store.WALLPAPER_QUALITY]]);
    expect(media.bitmap.close).toHaveBeenCalledTimes(1);
    expect(db.control.created).toEqual(["images"]);
    expect(db.control.closed).toBeGreaterThan(0);
    expect(get(store.customWallpaper)).toMatchObject({ status: "ready", width: 2560, videoUrl: null });
  });

  it("frees the previous picture's URL when replaced, and when removed", async () => {
    const store = await load();
    await store.loadWallpaper();
    await store.saveWallpaper(picture());
    const first = (get(store.customWallpaper) as { url: string }).url;
    await store.saveWallpaper(picture());
    expect(revoked).toContain(first);
    const second = (get(store.customWallpaper) as { url: string }).url;
    await expect(store.clearWallpaper()).resolves.toEqual({ ok: true });
    expect(revoked).toContain(second);
    expect(db.control.records.size).toBe(0);
    expect(get(store.customWallpaper)).toEqual({ status: "none" });
  });

  it("refuses a file the rules reject without decoding it", async () => {
    const store = await load();
    const result = await store.saveWallpaper(new File(["<svg/>"], "a.svg", { type: "image/svg+xml" }));
    expect(refusal(result)).toContain("SVG");
    expect(createImageBitmap).not.toHaveBeenCalled();
    expect(db.control.records.size).toBe(0);
  });

  it.each([
    ["no drawing context", () => (media.context = false), "couldn't draw the image"],
    ["a canvas that will not encode", () => (media.encodes = false), "couldn't encode the image"],
  ])("refuses, and frees the bitmap, with %s", async (_name, breakIt, expected) => {
    breakIt();
    const store = await load();
    expect(refusal(await store.saveWallpaper(picture()))).toContain(expected);
    expect(media.bitmap.close).toHaveBeenCalledTimes(1);
    expect(db.control.records.size).toBe(0);
  });

  it("refuses when the encoded bytes cannot be read", async () => {
    media.encodedBytesFail = true;
    const store = await load();
    expect(refusal(await store.saveWallpaper(picture()))).toBe("Couldn't read the encoded picture: blob gone");
  });

  it("reports a refused write or removal with its cause, and keeps what was shown", async () => {
    const store = await load();
    await store.loadWallpaper();
    await store.saveWallpaper(picture());
    const before = get(store.customWallpaper);
    db.control.refuse.add("put");
    expect(refusal(await store.saveWallpaper(picture()))).toBe(
      "Couldn't save the wallpaper: IndexedDB aborted the change. (QuotaExceededError: disk is full)",
    );
    db.control.refuse.add("delete");
    expect(refusal(await store.clearWallpaper())).toContain("Couldn't remove the wallpaper: IndexedDB aborted");
    expect(get(store.customWallpaper)).toEqual(before);
    expect(revoked).toEqual([]);
  });
});

describe("a write that fails at the commit", () => {
  it("is refused with its cause, although the request itself succeeded", async () => {
    const store = await load();
    await store.loadWallpaper();
    db.control.failCommit = true;
    expect(refusal(await store.saveWallpaper(picture()))).toBe(
      "Couldn't save the wallpaper: IndexedDB aborted the change. (QuotaExceededError: disk is full)",
    );
    expect(get(store.customWallpaper)).toEqual({ status: "none" });
  });
});

describe("saving a video", () => {
  it("stores the video as picked beside its first frame, and releases the decoder", async () => {
    const store = await load();
    await store.loadWallpaper();
    await expect(store.saveWallpaper(clip())).resolves.toEqual({ ok: true });
    const record = db.control.records.get("custom") as Record<string, unknown>;
    expect(record).toMatchObject({ videoType: "video/mp4", width: 1920, height: 1080 });
    expect(new TextDecoder().decode(record.video as ArrayBuffer)).toBe("frames");
    const [video] = media.videos;
    expect(video).toMatchObject({ muted: true, playsInline: true, released: true, loads: 1 });
    expect(revoked).toContain(made[0]);
    const state = get(store.customWallpaper) as { url: string; videoUrl: string };
    expect(state.videoUrl).not.toBe(state.url);
    await store.clearWallpaper();
    expect(revoked).toEqual(expect.arrayContaining([state.url, state.videoUrl]));
  });

  it.each([
    ["it cannot decode", () => (media.video.outcome = "errors"), "can't decode it (4: no such codec)"],
    ["it has no picture", () => (media.video.width = 0), "it has no picture"],
    ["no drawing context", () => (media.context = false), "couldn't draw its first frame"],
    ["a canvas that will not encode", () => (media.encodes = false), "couldn't encode its first frame"],
  ])("refuses the video when %s", async (_name, breakIt, expected) => {
    breakIt();
    const store = await load();
    const reason = refusal(await store.saveWallpaper(clip()));
    expect(reason).toContain("as a video wallpaper");
    expect(reason).toContain(expected);
    expect(media.videos[0]!.released).toBe(true);
    expect(db.control.records.size).toBe(0);
  });

  it("gives up on a video that never shows a picture, at the bound", async () => {
    vi.useFakeTimers();
    media.video.outcome = "silent";
    const store = await load();
    let settled: { ok: boolean; reason?: string } | undefined;
    void store.saveWallpaper(clip()).then((result) => (settled = result));
    await vi.advanceTimersByTimeAsync(store.VIDEO_FIRST_FRAME_TIMEOUT_MS - 1);
    expect(settled).toBeUndefined();
    await vi.advanceTimersByTimeAsync(1);
    expect(refusal(settled!)).toContain("no picture within 15 seconds");
    expect(media.videos[0]!.released).toBe(true);
  });

  it("uses the frame in hand when the seek never lands", async () => {
    vi.useFakeTimers();
    media.video.seeks = false;
    const store = await load();
    let settled: { ok: boolean } | undefined;
    void store.saveWallpaper(clip()).then((result) => (settled = result));
    await vi.advanceTimersByTimeAsync(2_999);
    expect(media.drawn).toEqual([]);
    await vi.advanceTimersByTimeAsync(1);
    expect(settled).toEqual({ ok: true });
  });

  it("refuses when the picked video's bytes cannot be read", async () => {
    const store = await load();
    const file = clip();
    file.arrayBuffer = () => Promise.reject(new Error("file moved"));
    expect(refusal(await store.saveWallpaper(file))).toBe("Couldn't read “loop.mp4”: file moved");
    expect(db.control.records.size).toBe(0);
  });
});

describe("loading", () => {
  const record = { blob: new ArrayBuffer(4), blobType: "image/jpeg", name: "kept.jpg", width: 8, height: 4, savedAt: 1 };

  it("publishes the stored record on first subscription, reading once", async () => {
    db.control.records.set("custom", record);
    const store = await load();
    const seen: string[] = [];
    const stop = store.customWallpaper.subscribe((state) => seen.push(state.status));
    await store.loadWallpaper();
    expect(store.loadWallpaper()).toBe(store.loadWallpaper());
    expect(seen).toEqual(["loading", "ready"]);
    expect(await current()).toMatchObject({ name: "kept.jpg" });
    expect(made).toHaveLength(1);
    stop();
  });

  it("treats a record it cannot read as no wallpaper", async () => {
    db.control.records.set("custom", { name: "half" });
    const store = await load();
    await store.loadWallpaper();
    expect(await current()).toEqual({ status: "none" });
  });

  it.each([
    ["is held open elsewhere", "blocked", "held open by another window"],
    ["refuses to open without saying why", "error", "refused to open"],
  ] as const)("is unavailable, not empty, when the database %s", async (_name, open, reason) => {
    db.control.open = open;
    const store = await load();
    await store.loadWallpaper();
    expect(await current()).toEqual({ status: "unavailable", reason: expect.stringContaining(reason) });
  });

  it("is unavailable where there is no IndexedDB", async () => {
    vi.stubGlobal("indexedDB", undefined);
    const store = await load();
    await store.loadWallpaper();
    expect(await current()).toEqual({ status: "unavailable", reason: "This window has no IndexedDB." });
    expect(refusal(await store.clearWallpaper())).toContain("This window has no IndexedDB.");
  });
});
