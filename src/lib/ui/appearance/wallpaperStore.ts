/**
 * The reader's own wallpaper: an image, or a video and its first frame.
 *
 * It does NOT live in the interface preferences: that blob is written whole to
 * localStorage on every change and its quota failure is swallowed, so a
 * megabyte data URL there would quietly stop every other preference from
 * saving. The small JPEG still frame lives in IndexedDB so settings and idle
 * windows render without touching the video file on disk.
 *
 * What is stored for images is never the picked file itself. The file is
 * decoded by the browser's image decoder and re-encoded through a canvas as a
 * bounded JPEG: metadata is gone, the size is capped, and an SVG (which is a
 * document, not a picture) is refused before it is decoded.
 *
 * In Tauri, custom videos are probed and streamed directly to Waylode's
 * app-data directory by Rust (`cmd_wallpaper_import_video`) without calling
 * `file.arrayBuffer()` in the WebView, and played via the scoped
 * `waylode-wallpaper://localhost/custom` HTTP Range protocol (`206 Partial
 * Content`) with zero video Blob URLs created. Only the small JPEG still frame
 * and metadata stay in IndexedDB; any legacy inline `video` ArrayBuffer left in
 * `gitpulse-wallpaper` from older builds is stripped on first read after
 * upgrade. Headless browser tests without Tauri IPC preserve the in-browser
 * fallback.
 */
import { readable, writable, type Readable } from "svelte/store";
import { invoke } from "../../ipc/invoke";
import { isTauri } from "../../platform";

/** Largest file accepted before decoding. Big photos are fine; this bounds the decode. */
export const MAX_WALLPAPER_SOURCE_BYTES = 40 * 1024 * 1024;
/** Longest edge after re-encoding: sharp on a 5K display once the veil is over it. */
export const MAX_WALLPAPER_EDGE = 2560;
export const WALLPAPER_QUALITY = 0.86;

/** Raster types the decoder is asked to read. SVG is deliberately absent. */
export const WALLPAPER_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif", "image/avif"] as const;
/** Video types offered to the decoder; the decoder still has the last word. */
export const WALLPAPER_VIDEO_TYPES = ["video/mp4", "video/webm", "video/quicktime"] as const;
/** Largest video kept on disk (and in browser fallback). */
export const MAX_WALLPAPER_VIDEO_BYTES = 150 * 1024 * 1024;
/** Native video decode caps enforced on import. */
export const MAX_WALLPAPER_VIDEO_FPS = 30;
export const MAX_WALLPAPER_VIDEO_DURATION_S = 60;
export const MAX_WALLPAPER_VIDEO_BITRATE_MBPS = 12;
/** Where the still is taken from: a hair past zero, so a decoded frame exists. */
const FIRST_FRAME_SEEK_S = 0.05;
/** How long that seek may take before the frame in hand is used. */
const SEEK_TIMEOUT_MS = 3_000;
/** How long a video may take to show its first frame before it is refused. */
export const VIDEO_FIRST_FRAME_TIMEOUT_MS = 15_000;
/** What the file picker offers: every image and video type above. */
export const WALLPAPER_ACCEPT = [...WALLPAPER_TYPES, ...WALLPAPER_VIDEO_TYPES].join(",");
/** Image-only accept list for the WebView picker when native video import is active. */
export const WALLPAPER_IMAGE_ACCEPT = WALLPAPER_TYPES.join(",");

/** Scoped Tauri custom protocol URL for the active single-slot custom video. */
export const SCOPED_WALLPAPER_VIDEO_URL =
  /^(?:waylode-wallpaper:\/\/localhost|http:\/\/waylode-wallpaper\.localhost)\/custom(?:\?v=[0-9A-Za-z_-]+)?$/;

export function isScopedWallpaperVideoUrl(value: unknown): value is string {
  return typeof value === "string" && SCOPED_WALLPAPER_VIDEO_URL.test(value);
}

const DB_NAME = "gitpulse-wallpaper";
const DB_VERSION = 1;
const STORE = "images";
const KEY = "custom";

export interface NativeWallpaperVideoMeta {
  readonly name: string;
  readonly mime_type: string;
  readonly size_bytes: number;
  readonly width: number;
  readonly height: number;
  readonly duration_secs: number;
  readonly fps: number;
  readonly bitrate_bps: number;
  readonly revision: string;
  readonly saved_at: number;
  readonly stream_url: string;
}

export interface StoredWallpaper {
  /**
   * The still: the re-encoded image, or a video's first frame. Saved as bytes
   * (an ArrayBuffer with `blobType`), since WebKit refuses Blobs in IndexedDB
   * in a non-persistent store; a Blob here is a record from before that, and
   * still reads.
   */
  readonly blob: Blob | ArrayBuffer;
  /** The still's media type when `blob` is bytes. */
  readonly blobType?: string;
  /** The picked file's name, for the settings row. */
  readonly name: string;
  readonly width: number;
  readonly height: number;
  readonly savedAt: number;
  /**
   * Legacy inline video bytes (used only in non-Tauri browser fallback;
   * stripped from IndexedDB on first launch after upgrade in Tauri).
   */
  readonly video?: ArrayBuffer;
  /** The video's media type, so the bytes play back as what they are. */
  readonly videoType?: string;
  /** Scoped Tauri range-streaming URL for a native disk-backed video wallpaper. */
  readonly videoStreamUrl?: string;
  /** Revision token matching the active disk-backed video file. */
  readonly videoRevision?: string;
}

export type WallpaperState =
  | { readonly status: "loading" }
  | { readonly status: "none" }
  /** IndexedDB could not be opened or read; drawn as "not available", never as "none". */
  | { readonly status: "unavailable"; readonly reason: string }
  | {
      readonly status: "ready";
      readonly url: string;
      readonly name: string;
      readonly width: number;
      readonly height: number;
      /** The video's scoped protocol URL (or blob URL in browser fallback), or null for an image. */
      readonly videoUrl: string | null;
    };

export type WallpaperRefusal = { readonly ok: false; readonly reason: string };

/** Whether `file` may be decoded at all. Pure, so the rule is tested without a browser. */
export function checkWallpaperFile(file: { readonly type: string; readonly size: number; readonly name: string }):
  | { readonly ok: true; readonly kind: "image" | "video" }
  | WallpaperRefusal {
  if (file.type === "image/svg+xml" || /\.svgz?$/i.test(file.name)) {
    return { ok: false, reason: "SVG files can't be used as a wallpaper. Use a PNG, JPEG, WebP, GIF or AVIF image." };
  }
  if ((WALLPAPER_VIDEO_TYPES as readonly string[]).includes(file.type)) {
    if (file.size === 0) return { ok: false, reason: "The file is empty." };
    if (file.size > MAX_WALLPAPER_VIDEO_BYTES) {
      return {
        ok: false,
        reason: `The video is larger than ${MAX_WALLPAPER_VIDEO_BYTES / (1024 * 1024)} MB. Use a shorter or smaller copy.`,
      };
    }
    return { ok: true, kind: "video" };
  }
  if (!(WALLPAPER_TYPES as readonly string[]).includes(file.type)) {
    return {
      ok: false,
      reason: `“${file.name}” isn't an image or video this window can use. Use a PNG, JPEG, WebP, GIF or AVIF image, or an MP4, WebM or MOV video.`,
    };
  }
  if (file.size > MAX_WALLPAPER_SOURCE_BYTES) {
    return {
      ok: false,
      reason: `The image is larger than ${MAX_WALLPAPER_SOURCE_BYTES / (1024 * 1024)} MB. Use a smaller copy.`,
    };
  }
  if (file.size === 0) return { ok: false, reason: "The file is empty." };
  return { ok: true, kind: "image" };
}

/** The size the image is re-encoded at: the longest edge held to `MAX_WALLPAPER_EDGE`, never upscaled. */
export function fitWithin(width: number, height: number, edge = MAX_WALLPAPER_EDGE): { width: number; height: number } {
  const longest = Math.max(width, height);
  if (longest <= edge) return { width: Math.max(1, Math.round(width)), height: Math.max(1, Math.round(height)) };
  const scale = edge / longest;
  return { width: Math.max(1, Math.round(width * scale)), height: Math.max(1, Math.round(height * scale)) };
}

async function reencode(file: Blob): Promise<{ blob: Blob; width: number; height: number }> {
  const bitmap = await createImageBitmap(file);
  try {
    const size = fitWithin(bitmap.width, bitmap.height);
    const canvas = document.createElement("canvas");
    canvas.width = size.width;
    canvas.height = size.height;
    const context = canvas.getContext("2d");
    if (!context) throw new Error("This window couldn't draw the image.");
    context.drawImage(bitmap, 0, 0, size.width, size.height);
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/jpeg", WALLPAPER_QUALITY));
    if (!blob) throw new Error("This window couldn't encode the image.");
    return { blob, width: size.width, height: size.height };
  } finally {
    bitmap.close();
  }
}

/**
 * Decodes a video far enough to draw its first frame, and re-encodes that frame
 * as the still. Accepts either a scoped native stream URL (no Blob URL created)
 * or a Blob (headless browser fallback).
 */
async function firstFrameFromSource(
  source: string | Blob,
): Promise<{ blob: Blob; width: number; height: number }> {
  const createdBlobUrl = typeof source === "string" ? null : URL.createObjectURL(source);
  const url = typeof source === "string" ? source : createdBlobUrl!;
  const video = document.createElement("video");
  video.muted = true;
  video.playsInline = true;
  video.preload = "auto";
  try {
    await new Promise<void>((resolve, reject) => {
      const timer = setTimeout(
        () => reject(new Error(`it showed no picture within ${VIDEO_FIRST_FRAME_TIMEOUT_MS / 1000} seconds`)),
        VIDEO_FIRST_FRAME_TIMEOUT_MS,
      );
      video.addEventListener("loadeddata", () => (clearTimeout(timer), resolve()), { once: true });
      video.addEventListener(
        "error",
        () => {
          clearTimeout(timer);
          const detail = video.error ? ` (${video.error.code}${video.error.message ? `: ${video.error.message}` : ""})` : "";
          reject(new Error(`this window can't decode it${detail}`));
        },
        { once: true },
      );
      video.src = url;
    });
    if (video.videoWidth === 0 || video.videoHeight === 0) throw new Error("it has no picture");
    if (Math.max(video.videoWidth, video.videoHeight) > MAX_WALLPAPER_EDGE) {
      throw new Error(
        `resolution ${video.videoWidth}×${video.videoHeight} exceeds the ${MAX_WALLPAPER_EDGE}px maximum edge`,
      );
    }
    if (Number.isFinite(video.duration) && video.duration > MAX_WALLPAPER_VIDEO_DURATION_S) {
      throw new Error(
        `duration (${video.duration.toFixed(1)}s) exceeds the ${MAX_WALLPAPER_VIDEO_DURATION_S}-second maximum`,
      );
    }
    // WebKit can report data loaded before any frame is decoded, and draws
    // black from it. A small seek and its `seeked` mean a decoded frame; a seek
    // that never lands within the bound draws whatever there is.
    await new Promise<void>((resolve) => {
      const timer = setTimeout(resolve, SEEK_TIMEOUT_MS);
      video.addEventListener("seeked", () => (clearTimeout(timer), resolve()), { once: true });
      video.currentTime = FIRST_FRAME_SEEK_S;
    });
    const size = fitWithin(video.videoWidth, video.videoHeight);
    const canvas = document.createElement("canvas");
    canvas.width = size.width;
    canvas.height = size.height;
    const context = canvas.getContext("2d");
    if (!context) throw new Error("this window couldn't draw its first frame");
    context.drawImage(video, 0, 0, size.width, size.height);
    const blob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, "image/jpeg", WALLPAPER_QUALITY));
    if (!blob) throw new Error("this window couldn't encode its first frame");
    return { blob, width: size.width, height: size.height };
  } finally {
    // Release the decoder before the URL.
    video.removeAttribute("src");
    video.load();
    if (createdBlobUrl !== null) URL.revokeObjectURL(createdBlobUrl);
  }
}

// --- IndexedDB ---------------------------------------------------------------

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    if (typeof indexedDB === "undefined") {
      reject(new Error("This window has no IndexedDB."));
      return;
    }
    const request = indexedDB.open(DB_NAME, DB_VERSION);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(STORE)) request.result.createObjectStore(STORE);
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => {
      const error = request.error;
      if (error?.name === "VersionError") {
        reject(
          new Error(
            "Custom wallpaper was saved by a newer version of Waylode and was left untouched.",
          ),
        );
        return;
      }
      reject(error ?? new Error("IndexedDB refused to open."));
    };
    request.onblocked = () => reject(new Error("IndexedDB is held open by another window."));
  });
}

async function withStore<T>(
  mode: IDBTransactionMode,
  run: (store: IDBObjectStore) => IDBRequest<T>,
): Promise<T> {
  const db = await openDb();
  try {
    return await new Promise<T>((resolve, reject) => {
      const transaction = db.transaction(STORE, mode);
      const request = run(transaction.objectStore(STORE));
      let value: T;
      request.onsuccess = () => {
        value = request.result;
      };
      // The request's own error names the cause (a quota, a value this store
      // cannot hold); the transaction's is often null by the time it aborts.
      const cause = (fallback: string) => {
        const error = request.error ?? transaction.error;
        return error ? new Error(`${fallback} (${error.name}${error.message ? `: ${error.message}` : ""})`) : new Error(fallback);
      };
      transaction.oncomplete = () => resolve(value);
      transaction.onerror = () => reject(cause("IndexedDB refused the change."));
      transaction.onabort = () => reject(cause("IndexedDB aborted the change."));
    });
  } finally {
    db.close();
  }
}

/** Whether an IndexedDB value is a wallpaper record (image, native video, or legacy video). */
export function isStored(value: unknown): value is StoredWallpaper {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  const validStill =
    record.blob instanceof Blob ||
    (record.blob instanceof ArrayBuffer && typeof record.blobType === "string" && record.blobType.startsWith("image/"));
  const validLegacyVideo =
    record.video === undefined ||
    (record.video instanceof ArrayBuffer && typeof record.videoType === "string" && record.videoType.startsWith("video/"));
  const validStreamVideo =
    record.videoStreamUrl === undefined ||
    (isScopedWallpaperVideoUrl(record.videoStreamUrl) &&
      typeof record.videoType === "string" &&
      record.videoType.startsWith("video/"));
  return (
    validStill &&
    typeof record.name === "string" &&
    typeof record.width === "number" &&
    typeof record.height === "number" &&
    validLegacyVideo &&
    validStreamVideo
  );
}

/** Strips legacy inline `video` ArrayBuffer bytes so old IndexedDB buffers do not remain orphaned. */
export function stripLegacyVideoBuffer(stored: StoredWallpaper): StoredWallpaper {
  const stripped: StoredWallpaper = {
    blob: stored.blob,
    ...(stored.blobType !== undefined ? { blobType: stored.blobType } : {}),
    name: stored.name,
    width: stored.width,
    height: stored.height,
    savedAt: stored.savedAt,
    ...(stored.videoStreamUrl !== undefined
      ? {
          videoStreamUrl: stored.videoStreamUrl,
          videoType: stored.videoType,
          ...(stored.videoRevision !== undefined ? { videoRevision: stored.videoRevision } : {}),
        }
      : {}),
  };
  return stripped;
}

// --- the store ---------------------------------------------------------------

const state = writable<WallpaperState>({ status: "loading" });
let currentUrl: string | null = null;
let currentVideoBlobUrl: string | null = null;

function publish(stored: StoredWallpaper | null): void {
  if (currentUrl !== null) URL.revokeObjectURL(currentUrl);
  if (currentVideoBlobUrl !== null) URL.revokeObjectURL(currentVideoBlobUrl);
  currentUrl = null;
  currentVideoBlobUrl = null;
  if (stored === null) {
    state.set({ status: "none" });
    return;
  }
  currentUrl = URL.createObjectURL(
    stored.blob instanceof Blob ? stored.blob : new Blob([stored.blob], { type: stored.blobType }),
  );
  let videoUrl: string | null = null;
  if (isScopedWallpaperVideoUrl(stored.videoStreamUrl)) {
    videoUrl = stored.videoStreamUrl;
  } else if (!isTauri() && stored.video instanceof ArrayBuffer) {
    // Headless browser fallback only: never pin video Blob URLs in Tauri.
    currentVideoBlobUrl = URL.createObjectURL(new Blob([stored.video], { type: stored.videoType }));
    videoUrl = currentVideoBlobUrl;
  }
  state.set({
    status: "ready",
    url: currentUrl,
    name: stored.name,
    width: stored.width,
    height: stored.height,
    videoUrl,
  });
}

function message(error: unknown): string {
  return error instanceof Error && error.message !== "" ? error.message : String(error);
}

let loaded: Promise<void> | null = null;

/** Reads the stored still frame and metadata once per page. Safe to call again; returns the same load. */
export function loadWallpaper(): Promise<void> {
  if (loaded) return loaded;
  if (typeof window === "undefined" || typeof indexedDB === "undefined") {
    state.set({ status: "unavailable", reason: "This window has no IndexedDB." });
    loaded = Promise.resolve();
    return loaded;
  }
  loaded = withStore<unknown>("readonly", (store) => store.get(KEY))
    .then(async (value) => {
      if (!isStored(value)) {
        publish(null);
        return;
      }
      // On first launch after upgrade in Tauri, clear any orphaned legacy
      // inline video ArrayBuffer from IndexedDB while keeping the still frame.
      if (isTauri() && value.video !== undefined) {
        const cleaned = stripLegacyVideoBuffer(value);
        try {
          await withStore("readwrite", (store) => store.put(cleaned, KEY));
        } catch {
          // Non-fatal: publish the cleaned record without pinning a video Blob URL.
        }
        publish(cleaned);
        return;
      }
      publish(value);
    })
    .catch((error: unknown) => state.set({ status: "unavailable", reason: message(error) }));
  return loaded;
}

/** The custom wallpaper as it stands. Starts the load on first subscription. */
export const customWallpaper: Readable<WallpaperState> = readable<WallpaperState>({ status: "loading" }, (set) => {
  const stop = state.subscribe(set);
  void loadWallpaper();
  return stop;
});

/** Inspects native disk-backed video wallpaper metadata without reading the video payload. */
export async function inspectNativeWallpaperVideo(): Promise<NativeWallpaperVideoMeta | null> {
  if (!isTauri()) return null;
  try {
    return await invoke<NativeWallpaperVideoMeta | null>("cmd_wallpaper_inspect_video");
  } catch {
    return null;
  }
}

/**
 * Picks (or imports from `sourcePath`) a custom video wallpaper natively on
 * disk via Tauri, probes its limits in Rust, extracts a small JPEG still frame
 * via the scoped range protocol, and stores only the still + metadata in
 * IndexedDB. Never calls `file.arrayBuffer()` in the WebView.
 */
export async function pickAndSaveNativeVideoWallpaper(
  sourcePath?: string,
): Promise<{ readonly ok: true; readonly cancelled?: boolean } | WallpaperRefusal> {
  if (!isTauri()) {
    return { ok: false, reason: "Native disk video import is only available in the Waylode desktop app." };
  }
  let meta: NativeWallpaperVideoMeta | null;
  try {
    meta = await invoke<NativeWallpaperVideoMeta | null>("cmd_wallpaper_import_video", {
      sourcePath: sourcePath ?? null,
    });
  } catch (error) {
    return { ok: false, reason: message(error) };
  }
  if (meta === null) {
    return { ok: true, cancelled: true };
  }
  if (!isScopedWallpaperVideoUrl(meta.stream_url)) {
    await invoke("cmd_wallpaper_delete_video").catch(() => {});
    return { ok: false, reason: "Waylode returned an unexpected wallpaper stream URL." };
  }

  let encoded: { blob: Blob; width: number; height: number };
  try {
    encoded = await firstFrameFromSource(meta.stream_url);
  } catch (error) {
    await invoke("cmd_wallpaper_delete_video").catch(() => {});
    return {
      ok: false,
      reason: `Couldn't use “${meta.name}” as a video wallpaper: ${message(error)}.`,
    };
  }

  let still: ArrayBuffer;
  try {
    still = await encoded.blob.arrayBuffer();
  } catch (error) {
    await invoke("cmd_wallpaper_delete_video").catch(() => {});
    return { ok: false, reason: `Couldn't read the encoded still frame: ${message(error)}` };
  }

  const stored: StoredWallpaper = {
    blob: still,
    blobType: encoded.blob.type || "image/jpeg",
    name: meta.name.slice(0, 120),
    width: encoded.width,
    height: encoded.height,
    savedAt: meta.saved_at || Date.now(),
    videoStreamUrl: meta.stream_url,
    videoType: meta.mime_type,
    videoRevision: meta.revision,
  };

  try {
    await withStore("readwrite", (store) => store.put(stored, KEY));
  } catch (error) {
    await invoke("cmd_wallpaper_delete_video").catch(() => {});
    return { ok: false, reason: `Couldn't save the wallpaper: ${message(error)}` };
  }
  publish(stored);
  return { ok: true };
}

/**
 * Re-encodes and stores an image `file` (or a video in non-Tauri browser
 * fallback), then publishes it. Resolves with a refusal the settings row can
 * show; it only throws for a defect, never for a bad file.
 */
export async function saveWallpaper(file: File): Promise<{ readonly ok: true } | WallpaperRefusal> {
  const allowed = checkWallpaperFile(file);
  if (!allowed.ok) return allowed;
  if (allowed.kind === "video" && isTauri()) {
    return {
      ok: false,
      reason: "Use “Choose video…” to import a custom video wallpaper directly on disk.",
    };
  }
  let encoded: { blob: Blob; width: number; height: number };
  try {
    encoded = allowed.kind === "video" ? await firstFrameFromSource(file) : await reencode(file);
  } catch (error) {
    return {
      ok: false,
      reason:
        allowed.kind === "video"
          ? `Couldn't use “${file.name}” as a video wallpaper: ${message(error)}.`
          : `Couldn't read “${file.name}” as an image: ${message(error)}`,
    };
  }
  let still: ArrayBuffer;
  try {
    still = await encoded.blob.arrayBuffer();
  } catch (error) {
    return { ok: false, reason: `Couldn't read the encoded picture: ${message(error)}` };
  }
  let stored: StoredWallpaper = {
    blob: still,
    blobType: encoded.blob.type || "image/jpeg",
    name: file.name.slice(0, 120),
    width: encoded.width,
    height: encoded.height,
    savedAt: Date.now(),
  };
  if (allowed.kind === "video") {
    // Non-Tauri browser fallback only.
    try {
      stored = { ...stored, video: await file.arrayBuffer(), videoType: file.type };
    } catch (error) {
      return { ok: false, reason: `Couldn't read “${file.name}”: ${message(error)}` };
    }
  }
  try {
    await withStore("readwrite", (store) => store.put(stored, KEY));
  } catch (error) {
    return { ok: false, reason: `Couldn't save the wallpaper: ${message(error)}` };
  }
  // Replacing a native video with a still image removes the old video file from app-data.
  if (allowed.kind === "image" && isTauri()) {
    await invoke("cmd_wallpaper_delete_video").catch(() => {});
  }
  publish(stored);
  return { ok: true };
}

/** Forgets the stored image and deletes any native disk-backed video wallpaper. */
export async function clearWallpaper(): Promise<{ readonly ok: true } | WallpaperRefusal> {
  try {
    await withStore("readwrite", (store) => store.delete(KEY));
  } catch (error) {
    return { ok: false, reason: `Couldn't remove the wallpaper: ${message(error)}` };
  }
  if (isTauri()) {
    try {
      await invoke("cmd_wallpaper_delete_video");
    } catch (error) {
      return { ok: false, reason: `Couldn't remove the wallpaper video: ${message(error)}` };
    }
  }
  publish(null);
  return { ok: true };
}
