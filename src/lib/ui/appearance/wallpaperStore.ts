/**
 * The reader's own wallpaper: an image, or a video and its first frame.
 *
 * It does NOT live in the interface preferences: that blob is written whole to
 * localStorage on every change and its quota failure is swallowed, so a
 * megabyte data URL there would quietly stop every other preference from
 * saving. The image lives in IndexedDB as a Blob, and the window draws it
 * through an object URL (`img-src blob:` is already in the CSP), so no new
 * native command and no file path is involved.
 *
 * What is stored is never the picked file itself. The file is decoded by the
 * browser's image decoder and re-encoded through a canvas as a bounded JPEG:
 * metadata is gone, the size is capped, and an SVG (which is a document, not a
 * picture) is refused before it is decoded.
 *
 * A video is kept as picked (a browser cannot re-encode one), bounded by
 * `MAX_WALLPAPER_VIDEO_BYTES`, `MAX_WALLPAPER_EDGE`, `MAX_WALLPAPER_VIDEO_DURATION_S`,
 * and `MAX_WALLPAPER_VIDEO_BITRATE_BPS`, and accepted only once this window has
 * decoded its first frame: the decoder decides, not the MIME type, since
 * WKWebView and Chrome play different codecs. That frame is re-encoded like any
 * image and stored in the `images` object store along with lightweight video
 * metadata; raw video bytes live in a separate `videos` object store and are
 * only read and leased into an object URL (`media-src 'self' blob:`) while
 * wallpaperMotion.ts actively permits playback.
 */
import { readable, writable, type Readable } from "svelte/store";
import { allowWallpaperVideoLease } from "../../resourceBudgets";

/** Largest file accepted before decoding. Big photos are fine; this bounds the decode. */
export const MAX_WALLPAPER_SOURCE_BYTES = 40 * 1024 * 1024;
/** Longest edge after re-encoding (images) or before ingest (videos). */
export const MAX_WALLPAPER_EDGE = 2560;
export const WALLPAPER_QUALITY = 0.86;

/** Raster types the decoder is asked to read. SVG is deliberately absent. */
export const WALLPAPER_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif", "image/avif"] as const;
/** Video types offered to the decoder; the decoder still has the last word. */
export const WALLPAPER_VIDEO_TYPES = ["video/mp4", "video/webm", "video/quicktime"] as const;
/** Largest video kept (50 MiB). It is stored as picked, so this bounds the IndexedDB entry and RAM lease. */
export const MAX_WALLPAPER_VIDEO_BYTES = 50 * 1024 * 1024;
/** Longest video duration accepted, in seconds. */
export const MAX_WALLPAPER_VIDEO_DURATION_S = 60;
/** Highest average video bitrate accepted, in bits per second (12 Mbps). */
export const MAX_WALLPAPER_VIDEO_BITRATE_BPS = 12_000_000;
/** Where the still is taken from: a hair past zero, so a decoded frame exists. */
const FIRST_FRAME_SEEK_S = 0.05;
/** How long that seek may take before the frame in hand is used. */
const SEEK_TIMEOUT_MS = 3_000;
/** How long a video may take to show its first frame before it is refused. */
export const VIDEO_FIRST_FRAME_TIMEOUT_MS = 15_000;
/** What the file picker offers: every image and video type above. */
export const WALLPAPER_ACCEPT = [...WALLPAPER_TYPES, ...WALLPAPER_VIDEO_TYPES].join(",");

const DB_NAME = "gitpulse-wallpaper";
const DB_VERSION = 2;
const IMAGES_STORE = "images";
const VIDEOS_STORE = "videos";
const KEY = "custom";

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
  /** Whether raw video bytes are stored in the `videos` object store. */
  readonly hasVideo?: boolean;
  /** Original video width in pixels (metadata only). */
  readonly videoWidth?: number;
  /** Original video height in pixels (metadata only). */
  readonly videoHeight?: number;
  /** Video duration in seconds (metadata only). */
  readonly videoDuration?: number;
  /** Raw video byte length (metadata only). */
  readonly videoBytes?: number;
  /** The video's media type, so the bytes play back as what they are. */
  readonly videoType?: string;
  /**
   * Legacy v1 field: inline video bytes stored on the `images` record.
   * Migrated into the `videos` store during the v1 -> v2 IndexedDB upgrade.
   */
  readonly video?: ArrayBuffer;
}

export interface StoredWallpaperVideo {
  readonly video: ArrayBuffer;
  readonly videoType: string;
  readonly savedAt: number;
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
      /** True when a custom video is stored in the `videos` object store. */
      readonly hasVideo: boolean;
      readonly videoWidth?: number;
      readonly videoHeight?: number;
      readonly videoDuration?: number;
      readonly videoBytes?: number;
      readonly videoType?: string;
    };

export type WallpaperRefusal = { readonly ok: false; readonly reason: string };

export interface VideoMetadata {
  readonly width: number;
  readonly height: number;
  readonly duration: number;
  readonly bytes: number;
}

export interface VideoLeaseOptions {
  readonly profile?: { readonly tier: "compact" | "standard" | "roomy" } | null;
  readonly pressure?: "normal" | "warn" | "critical" | "unavailable";
}

class WallpaperValidationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "WallpaperValidationError";
  }
}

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

/**
 * Validates decoded video metadata against the ingest caps (size, resolution,
 * duration, and average bitrate). Pure, so every refusal is tested without a browser.
 */
export function checkWallpaperVideoMetadata(
  meta: VideoMetadata,
): { readonly ok: true; readonly averageBitrateBps: number } | WallpaperRefusal {
  if (!Number.isFinite(meta.bytes) || meta.bytes <= 0) {
    return { ok: false, reason: "The video file is empty." };
  }
  if (meta.bytes > MAX_WALLPAPER_VIDEO_BYTES) {
    return {
      ok: false,
      reason: `The video is larger than ${MAX_WALLPAPER_VIDEO_BYTES / (1024 * 1024)} MB. Use a shorter or smaller copy.`,
    };
  }
  if (!Number.isFinite(meta.width) || !Number.isFinite(meta.height) || meta.width <= 0 || meta.height <= 0) {
    return { ok: false, reason: "The video has no picture." };
  }
  const longestEdge = Math.max(meta.width, meta.height);
  if (longestEdge > MAX_WALLPAPER_EDGE) {
    return {
      ok: false,
      reason: `The video is ${Math.round(meta.width)}×${Math.round(meta.height)}, which exceeds the ${MAX_WALLPAPER_EDGE}px longest-edge limit. Downscale it to ${MAX_WALLPAPER_EDGE}px or smaller.`,
    };
  }
  if (!Number.isFinite(meta.duration) || meta.duration <= 0) {
    return {
      ok: false,
      reason: `The video's duration couldn't be read. Use a clip up to ${MAX_WALLPAPER_VIDEO_DURATION_S} seconds long.`,
    };
  }
  if (meta.duration > MAX_WALLPAPER_VIDEO_DURATION_S) {
    return {
      ok: false,
      reason: `The video is ${Math.round(meta.duration)} seconds long, which exceeds the ${MAX_WALLPAPER_VIDEO_DURATION_S}-second limit. Trim it to ${MAX_WALLPAPER_VIDEO_DURATION_S} seconds or shorter.`,
    };
  }
  const averageBitrateBps = (meta.bytes * 8) / meta.duration;
  if (averageBitrateBps > MAX_WALLPAPER_VIDEO_BITRATE_BPS) {
    const mbps = (averageBitrateBps / 1_000_000).toFixed(1);
    const capMbps = MAX_WALLPAPER_VIDEO_BITRATE_BPS / 1_000_000;
    return {
      ok: false,
      reason: `The video's average bitrate is ${mbps} Mbps, which exceeds the ${capMbps} Mbps limit. Re-encode it at ${capMbps} Mbps or lower.`,
    };
  }
  return { ok: true, averageBitrateBps };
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

interface FirstFrameResult {
  readonly blob: Blob;
  readonly width: number;
  readonly height: number;
  readonly videoWidth: number;
  readonly videoHeight: number;
  readonly videoDuration: number;
}

/**
 * Decodes a video far enough to validate its metadata and draw its first frame,
 * then re-encodes that frame as the still. Rejects when the video exceeds the
 * decode caps, when this window cannot decode it at all, or when it cannot
 * decode within `VIDEO_FIRST_FRAME_TIMEOUT_MS`.
 */
async function firstFrame(file: Blob): Promise<FirstFrameResult> {
  const url = URL.createObjectURL(file);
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
    const checked = checkWallpaperVideoMetadata({
      width: video.videoWidth,
      height: video.videoHeight,
      duration: video.duration,
      bytes: file.size,
    });
    if (!checked.ok) throw new WallpaperValidationError(checked.reason);
    // WebKit can report data loaded before any frame is decoded, and draws
    // black from it. A small seek and its `seeked` mean a decoded frame; a seek
    // that never lands within the bound draws whatever there is.
    const seekTarget = Math.min(FIRST_FRAME_SEEK_S, video.duration / 2);
    await new Promise<void>((resolve) => {
      const timer = setTimeout(resolve, SEEK_TIMEOUT_MS);
      video.addEventListener("seeked", () => (clearTimeout(timer), resolve()), { once: true });
      video.currentTime = seekTarget;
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
    return {
      blob,
      width: size.width,
      height: size.height,
      videoWidth: video.videoWidth,
      videoHeight: video.videoHeight,
      videoDuration: video.duration,
    };
  } finally {
    // Release the decoder before the URL.
    video.removeAttribute("src");
    video.load();
    URL.revokeObjectURL(url);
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
    request.onupgradeneeded = (event) => {
      const db = request.result;
      const tx = request.transaction;
      const imagesStore = db.objectStoreNames.contains(IMAGES_STORE)
        ? (tx?.objectStore(IMAGES_STORE) ?? null)
        : db.createObjectStore(IMAGES_STORE);
      const videosStore = db.objectStoreNames.contains(VIDEOS_STORE)
        ? (tx?.objectStore(VIDEOS_STORE) ?? null)
        : db.createObjectStore(VIDEOS_STORE);

      // Migrate v1 inline video bytes out of `images` and into `videos`.
      const oldVersion = event?.oldVersion ?? 0;
      if (oldVersion > 0 && oldVersion < 2 && imagesStore && videosStore) {
        const getReq = imagesStore.get(KEY);
        getReq.onsuccess = () => {
          const existing = getReq.result;
          if (!isStored(existing)) return;
          if (
            existing.video instanceof ArrayBuffer &&
            typeof existing.videoType === "string" &&
            existing.videoType.startsWith("video/")
          ) {
            const videoRecord: StoredWallpaperVideo = {
              video: existing.video,
              videoType: existing.videoType,
              savedAt: existing.savedAt,
            };
            videosStore.put(videoRecord, KEY);
            const { video: rawVideo, ...rest } = existing;
            const migrated: StoredWallpaper = {
              ...rest,
              hasVideo: true,
              videoWidth: existing.videoWidth ?? existing.width,
              videoHeight: existing.videoHeight ?? existing.height,
              videoBytes: existing.videoBytes ?? rawVideo.byteLength,
              videoType: existing.videoType,
            };
            imagesStore.put(migrated, KEY);
          }
        };
      }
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

async function withStores<T>(
  stores: readonly string[],
  mode: IDBTransactionMode,
  run: (transaction: IDBTransaction) => IDBRequest<T> | void,
): Promise<T> {
  const db = await openDb();
  try {
    return await new Promise<T>((resolve, reject) => {
      const transaction = db.transaction(stores.length === 1 ? stores[0] : [...stores], mode);
      const request = run(transaction);
      let value = undefined as T;
      if (request) {
        request.onsuccess = () => {
          value = request.result;
        };
      }
      // The request's own error names the cause (a quota, a value this store
      // cannot hold); the transaction's is often null by the time it aborts.
      const cause = (fallback: string) => {
        const error = request?.error ?? transaction.error;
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

/** Whether an IndexedDB `videos` value holds raw video bytes and a video MIME type. */
export function isStoredVideo(value: unknown): value is StoredWallpaperVideo {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  return (
    record.video instanceof ArrayBuffer &&
    typeof record.videoType === "string" &&
    record.videoType.startsWith("video/")
  );
}

/** Whether an IndexedDB `images` value is a wallpaper record, v1 or v2. */
export function isStored(value: unknown): value is StoredWallpaper {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  const validStill =
    record.blob instanceof Blob ||
    (record.blob instanceof ArrayBuffer && typeof record.blobType === "string" && record.blobType.startsWith("image/"));
  if (!validStill) return false;
  if (typeof record.name !== "string" || typeof record.width !== "number" || typeof record.height !== "number") {
    return false;
  }
  if (record.video !== undefined) {
    if (!(record.video instanceof ArrayBuffer && typeof record.videoType === "string" && record.videoType.startsWith("video/"))) {
      return false;
    }
  }
  if (record.hasVideo !== undefined) {
    if (typeof record.hasVideo !== "boolean") return false;
    if (record.hasVideo && !(typeof record.videoType === "string" && record.videoType.startsWith("video/"))) {
      return false;
    }
  }
  for (const field of ["videoWidth", "videoHeight", "videoDuration", "videoBytes"] as const) {
    if (record[field] !== undefined && typeof record[field] !== "number") return false;
  }
  return true;
}

// --- the store ---------------------------------------------------------------

const state = writable<WallpaperState>({ status: "loading" });
let currentUrl: string | null = null;
let leasedVideoUrl: string | null = null;
let videoLeaseCount = 0;
let videoLeaseEpoch = 0;
let inflightVideoLease: Promise<string | null> | null = null;

function revokeActiveVideoLease(): void {
  videoLeaseEpoch += 1;
  videoLeaseCount = 0;
  inflightVideoLease = null;
  if (leasedVideoUrl !== null) {
    const toRevoke = leasedVideoUrl;
    leasedVideoUrl = null;
    URL.revokeObjectURL(toRevoke);
  }
}

function publish(stored: StoredWallpaper | null): void {
  if (currentUrl !== null) URL.revokeObjectURL(currentUrl);
  currentUrl = null;
  revokeActiveVideoLease();
  if (stored === null) {
    state.set({ status: "none" });
    return;
  }
  currentUrl = URL.createObjectURL(
    stored.blob instanceof Blob ? stored.blob : new Blob([stored.blob], { type: stored.blobType }),
  );
  const hasVideo = Boolean(stored.hasVideo || stored.video);
  state.set({
    status: "ready",
    url: currentUrl,
    name: stored.name,
    width: stored.width,
    height: stored.height,
    hasVideo,
    ...(stored.videoWidth !== undefined ? { videoWidth: stored.videoWidth } : {}),
    ...(stored.videoHeight !== undefined ? { videoHeight: stored.videoHeight } : {}),
    ...(stored.videoDuration !== undefined ? { videoDuration: stored.videoDuration } : {}),
    ...(stored.videoBytes !== undefined ? { videoBytes: stored.videoBytes } : {}),
    ...(stored.videoType !== undefined ? { videoType: stored.videoType } : {}),
  });
}

function message(error: unknown): string {
  return error instanceof Error && error.message !== "" ? error.message : String(error);
}

let loaded: Promise<void> | null = null;

/** Reads the stored image metadata once per page (never the `videos` store). Safe to call again; returns the same load. */
export function loadWallpaper(): Promise<void> {
  if (loaded) return loaded;
  if (typeof window === "undefined" || typeof indexedDB === "undefined") {
    state.set({ status: "unavailable", reason: "This window has no IndexedDB." });
    loaded = Promise.resolve();
    return loaded;
  }
  loaded = withStores<unknown>([IMAGES_STORE], "readonly", (tx) => tx.objectStore(IMAGES_STORE).get(KEY))
    .then((value) => publish(isStored(value) ? value : null))
    .catch((error: unknown) => state.set({ status: "unavailable", reason: message(error) }));
  return loaded;
}

/** The custom wallpaper as it stands. Starts the load on first subscription. */
export const customWallpaper: Readable<WallpaperState> = readable<WallpaperState>({ status: "loading" }, (set) => {
  const stop = state.subscribe(set);
  void loadWallpaper();
  return stop;
});

/**
 * Leases an object URL for the stored custom video, reading raw bytes from the
 * `videos` IndexedDB store only on demand. Returns null when no video is stored,
 * IndexedDB is unavailable, or the host's resource budget rejects video playback.
 * Every non-null URL returned must be paired with `releaseWallpaperVideoUrl`.
 */
export async function acquireWallpaperVideoUrl(options?: VideoLeaseOptions): Promise<string | null> {
  if (options?.pressure !== undefined && !allowWallpaperVideoLease(options.profile ?? null, options.pressure)) {
    return null;
  }
  if (typeof window === "undefined" || typeof indexedDB === "undefined") {
    return null;
  }
  if (leasedVideoUrl !== null) {
    videoLeaseCount += 1;
    return leasedVideoUrl;
  }
  const epoch = videoLeaseEpoch;
  if (!inflightVideoLease) {
    inflightVideoLease = withStores<unknown>([VIDEOS_STORE], "readonly", (tx) => tx.objectStore(VIDEOS_STORE).get(KEY))
      .then((value) => {
        if (epoch !== videoLeaseEpoch) return null;
        if (!isStoredVideo(value)) return null;
        const url = URL.createObjectURL(new Blob([value.video], { type: value.videoType }));
        if (epoch !== videoLeaseEpoch) {
          URL.revokeObjectURL(url);
          return null;
        }
        leasedVideoUrl = url;
        return url;
      })
      .catch(() => null)
      .finally(() => {
        if (epoch === videoLeaseEpoch) inflightVideoLease = null;
      });
  }
  const url = await inflightVideoLease;
  if (url === null || epoch !== videoLeaseEpoch) return null;
  videoLeaseCount += 1;
  return url;
}

/**
 * Releases a video URL lease acquired via `acquireWallpaperVideoUrl`.
 * Revokes the underlying Blob URL synchronously on the same tick once the last
 * active lease is released.
 */
export function releaseWallpaperVideoUrl(url?: string | null): void {
  if (url !== undefined && url !== null && leasedVideoUrl !== null && url !== leasedVideoUrl) {
    return;
  }
  if (videoLeaseCount > 0) {
    videoLeaseCount -= 1;
  }
  if (videoLeaseCount === 0 && leasedVideoUrl !== null) {
    const toRevoke = leasedVideoUrl;
    leasedVideoUrl = null;
    URL.revokeObjectURL(toRevoke);
  }
}

/**
 * Re-encodes and stores `file`, then publishes it. Resolves with a refusal the
 * settings row can show; it only throws for a defect, never for a bad file.
 */
export async function saveWallpaper(file: File): Promise<{ readonly ok: true } | WallpaperRefusal> {
  const allowed = checkWallpaperFile(file);
  if (!allowed.ok) return allowed;
  let encoded: { blob: Blob; width: number; height: number } | FirstFrameResult;
  try {
    encoded = allowed.kind === "video" ? await firstFrame(file) : await reencode(file);
  } catch (error) {
    if (error instanceof WallpaperValidationError) {
      return { ok: false, reason: error.message };
    }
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
  const savedAt = Date.now();
  let stored: StoredWallpaper = {
    blob: still,
    blobType: encoded.blob.type || "image/jpeg",
    name: file.name.slice(0, 120),
    width: encoded.width,
    height: encoded.height,
    savedAt,
    hasVideo: false,
  };
  let videoRecord: StoredWallpaperVideo | null = null;
  if (allowed.kind === "video") {
    const videoMeta = encoded as FirstFrameResult;
    try {
      const videoBytes = await file.arrayBuffer();
      videoRecord = {
        video: videoBytes,
        videoType: file.type,
        savedAt,
      };
      stored = {
        ...stored,
        hasVideo: true,
        videoWidth: videoMeta.videoWidth,
        videoHeight: videoMeta.videoHeight,
        videoDuration: videoMeta.videoDuration,
        videoBytes: file.size,
        videoType: file.type,
      };
    } catch (error) {
      return { ok: false, reason: `Couldn't read “${file.name}”: ${message(error)}` };
    }
  }
  try {
    await withStores([IMAGES_STORE, VIDEOS_STORE], "readwrite", (tx) => {
      tx.objectStore(IMAGES_STORE).put(stored, KEY);
      if (videoRecord) tx.objectStore(VIDEOS_STORE).put(videoRecord, KEY);
      else tx.objectStore(VIDEOS_STORE).delete(KEY);
    });
  } catch (error) {
    return { ok: false, reason: `Couldn't save the wallpaper: ${message(error)}` };
  }
  publish(stored);
  return { ok: true };
}

/** Forgets the stored image and any stored video bytes. */
export async function clearWallpaper(): Promise<{ readonly ok: true } | WallpaperRefusal> {
  try {
    await withStores([IMAGES_STORE, VIDEOS_STORE], "readwrite", (tx) => {
      tx.objectStore(IMAGES_STORE).delete(KEY);
      tx.objectStore(VIDEOS_STORE).delete(KEY);
    });
  } catch (error) {
    return { ok: false, reason: `Couldn't remove the wallpaper: ${message(error)}` };
  }
  publish(null);
  return { ok: true };
}
