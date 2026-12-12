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
 * `MAX_WALLPAPER_VIDEO_BYTES`, and accepted only once this window has decoded
 * its first frame: the decoder decides, not the MIME type, since WKWebView and
 * Chrome play different codecs. That frame is re-encoded like any image and
 * stored as the still, so a video wallpaper draws through the same image path
 * whenever it is not allowed to move. It plays from an object URL
 * (`media-src 'self' blob:`), muted, only when wallpaperMotion.ts says so.
 */
import { derived, readable, writable, type Readable } from "svelte/store";
import {
  isAllowedSpdxLicense,
  isDiurnalPhase,
  isPackBackdropRef,
  type DiurnalPhase,
  type ThemeProvenance,
} from "./themeSchema";

/** Largest file accepted before decoding. Big photos are fine; this bounds the decode. */
export const MAX_WALLPAPER_SOURCE_BYTES = 40 * 1024 * 1024;
/** Longest edge after re-encoding: sharp on a 5K display once the veil is over it. */
export const MAX_WALLPAPER_EDGE = 2560;
export const WALLPAPER_QUALITY = 0.86;

/** Raster types the decoder is asked to read. SVG is deliberately absent. */
export const WALLPAPER_TYPES = ["image/png", "image/jpeg", "image/webp", "image/gif", "image/avif"] as const;
/** Video types offered to the decoder; the decoder still has the last word. */
export const WALLPAPER_VIDEO_TYPES = ["video/mp4", "video/webm", "video/quicktime"] as const;
/** Largest video kept. It is stored as picked, so this bounds the IndexedDB entry. */
export const MAX_WALLPAPER_VIDEO_BYTES = 150 * 1024 * 1024;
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
const STORE = "images";
const PACK_STORE = "packs";
const KEY = "custom";

/** Media types accepted for downloaded on-demand atmosphere pack stills. */
export const PACK_ASSET_TYPES = ["image/avif", "image/webp"] as const;
const SHA256_PATTERN = /^[a-f0-9]{64}$/i;

export interface StoredPackAsset {
  readonly assetId: string;
  readonly packId: string;
  readonly packName: string;
  readonly phase: DiurnalPhase;
  readonly blob: ArrayBuffer;
  readonly blobType: string;
  readonly byteSize: number;
  readonly width: number;
  readonly height: number;
  readonly sha256: string;
  readonly provenance: ThemeProvenance;
  readonly savedAt: number;
}

export interface CachedPackAsset {
  readonly assetId: string;
  readonly packId: string;
  readonly packName: string;
  readonly phase: DiurnalPhase;
  readonly url: string;
  readonly mimeType: string;
  readonly byteSize: number;
  readonly width: number;
  readonly height: number;
  readonly sha256: string;
  readonly provenance: ThemeProvenance;
  readonly savedAt: number;
}

export interface CachedPackSummary {
  readonly packId: string;
  readonly packName: string;
  readonly totalBytes: number;
  readonly assetCount: number;
  readonly provenance: ThemeProvenance;
  readonly verified: boolean;
  readonly assets: readonly CachedPackAsset[];
}

export interface PackAssetInput {
  readonly assetId: string;
  readonly packId: string;
  readonly packName: string;
  readonly phase: DiurnalPhase;
  readonly bytes: Uint8Array;
  readonly mimeType: string;
  readonly width: number;
  readonly height: number;
  readonly sha256: string;
  readonly provenance: ThemeProvenance;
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
   * The video's bytes, when the wallpaper is one; `blob` is then its first
   * frame. Bytes, like the still. Absent on every record saved before videos
   * existed, which load as images.
   */
  readonly video?: ArrayBuffer;
  /** The video's media type, so the bytes play back as what they are. */
  readonly videoType?: string;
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
      /** The video's object URL, or null for an image. `url` is the still either way. */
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
 * as the still. Rejects when this window cannot decode the video at all, or
 * cannot within `VIDEO_FIRST_FRAME_TIMEOUT_MS`.
 */
async function firstFrame(file: Blob): Promise<{ blob: Blob; width: number; height: number }> {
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
    if (video.videoWidth === 0 || video.videoHeight === 0) throw new Error("it has no picture");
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
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(STORE)) request.result.createObjectStore(STORE);
      if (!request.result.objectStoreNames.contains(PACK_STORE)) {
        request.result.createObjectStore(PACK_STORE, { keyPath: "assetId" });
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

/** Whether an IndexedDB value is a wallpaper record, old (image only) or new. */
export function isStored(value: unknown): value is StoredWallpaper {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  return (
    (record.blob instanceof Blob ||
      (record.blob instanceof ArrayBuffer && typeof record.blobType === "string" && record.blobType.startsWith("image/"))) &&
    typeof record.name === "string" &&
    typeof record.width === "number" &&
    typeof record.height === "number" &&
    (record.video === undefined ||
      (record.video instanceof ArrayBuffer && typeof record.videoType === "string" && record.videoType.startsWith("video/")))
  );
}

// --- the store ---------------------------------------------------------------

const state = writable<WallpaperState>({ status: "loading" });
let currentUrl: string | null = null;
let currentVideoUrl: string | null = null;

function publish(stored: StoredWallpaper | null): void {
  if (currentUrl !== null) URL.revokeObjectURL(currentUrl);
  if (currentVideoUrl !== null) URL.revokeObjectURL(currentVideoUrl);
  currentUrl = null;
  currentVideoUrl = null;
  if (stored === null) {
    state.set({ status: "none" });
    return;
  }
  currentUrl = URL.createObjectURL(
    stored.blob instanceof Blob ? stored.blob : new Blob([stored.blob], { type: stored.blobType }),
  );
  currentVideoUrl = stored.video ? URL.createObjectURL(new Blob([stored.video], { type: stored.videoType })) : null;
  state.set({
    status: "ready",
    url: currentUrl,
    name: stored.name,
    width: stored.width,
    height: stored.height,
    videoUrl: currentVideoUrl,
  });
}

function message(error: unknown): string {
  return error instanceof Error && error.message !== "" ? error.message : String(error);
}

let loaded: Promise<void> | null = null;

/** Reads the stored image once per page. Safe to call again; it returns the same load. */
export function loadWallpaper(): Promise<void> {
  if (loaded) return loaded;
  if (typeof window === "undefined" || typeof indexedDB === "undefined") {
    state.set({ status: "unavailable", reason: "This window has no IndexedDB." });
    loaded = Promise.resolve();
    return loaded;
  }
  loaded = withStore<unknown>("readonly", (store) => store.get(KEY))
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
 * Re-encodes and stores `file`, then publishes it. Resolves with a refusal the
 * settings row can show; it only throws for a defect, never for a bad file.
 */
export async function saveWallpaper(file: File): Promise<{ readonly ok: true } | WallpaperRefusal> {
  const allowed = checkWallpaperFile(file);
  if (!allowed.ok) return allowed;
  let encoded: { blob: Blob; width: number; height: number };
  try {
    encoded = allowed.kind === "video" ? await firstFrame(file) : await reencode(file);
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
  publish(stored);
  return { ok: true };
}

/** Forgets the stored image. */
export async function clearWallpaper(): Promise<{ readonly ok: true } | WallpaperRefusal> {
  try {
    await withStore("readwrite", (store) => store.delete(KEY));
  } catch (error) {
    return { ok: false, reason: `Couldn't remove the wallpaper: ${message(error)}` };
  }
  publish(null);
  return { ok: true };
}

// --- verified on-demand atmosphere pack cache --------------------------------

async function withPackStore<T>(
  mode: IDBTransactionMode,
  run: (store: IDBObjectStore) => IDBRequest<T>,
): Promise<T> {
  const db = await openDb();
  try {
    return await new Promise<T>((resolve, reject) => {
      const transaction = db.transaction(PACK_STORE, mode);
      const request = run(transaction.objectStore(PACK_STORE));
      let value: T;
      request.onsuccess = () => {
        value = request.result;
      };
      const cause = (fallback: string) => {
        const error = request.error ?? transaction.error;
        return error ? new Error(`${fallback} (${error.name}${error.message ? `: ${error.message}` : ""})`) : new Error(fallback);
      };
      transaction.oncomplete = () => resolve(value);
      transaction.onerror = () => reject(cause("IndexedDB refused the pack cache change."));
      transaction.onabort = () => reject(cause("IndexedDB aborted the pack cache change."));
    });
  } finally {
    db.close();
  }
}

/** Computes lowercase SHA-256 hex for `bytes` using Web Crypto. */
export async function computeSha256Hex(bytes: Uint8Array): Promise<string> {
  if (typeof globalThis.crypto?.subtle?.digest !== "function") {
    throw new Error("Web Crypto SHA-256 is unavailable in this environment.");
  }
  const copy = new Uint8Array(bytes.byteLength);
  copy.set(bytes);
  const digest = await globalThis.crypto.subtle.digest("SHA-256", copy);
  return Array.from(new Uint8Array(digest))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
}

/**
 * Verifies a pack asset's SPDX license, HTTPS provenance URL, allow-listed asset ID,
 * media type (AVIF/WebP), and SHA-256 checksum before it may enter `wallpaperStore`.
 */
export async function verifyPackAssetIntegrity(
  input: PackAssetInput,
): Promise<{ readonly ok: true; readonly sha256: string } | WallpaperRefusal> {
  if (!isPackBackdropRef(input.assetId)) {
    return { ok: false, reason: `Invalid pack asset reference “${input.assetId}”.` };
  }
  if (!isDiurnalPhase(input.phase)) {
    return { ok: false, reason: `Unknown diurnal phase “${String(input.phase)}”.` };
  }
  if (!(PACK_ASSET_TYPES as readonly string[]).includes(input.mimeType)) {
    return {
      ok: false,
      reason: `Unsupported pack media type “${input.mimeType}”. Only AVIF and WebP stills are allowed.`,
    };
  }
  if (input.bytes.byteLength === 0 || input.bytes.byteLength > MAX_WALLPAPER_SOURCE_BYTES) {
    return { ok: false, reason: "Pack asset byte size is out of bounds." };
  }
  if (!isAllowedSpdxLicense(input.provenance.license)) {
    return { ok: false, reason: `License “${String(input.provenance.license)}” is not on the SPDX allow-list.` };
  }
  if (!input.provenance.author || input.provenance.author.trim() === "") {
    return { ok: false, reason: "Pack asset provenance is missing an author." };
  }
  try {
    const parsed = new URL(input.provenance.sourceUrl);
    if (parsed.protocol !== "https:") {
      return { ok: false, reason: "Pack asset provenance sourceUrl must use https://." };
    }
  } catch {
    return { ok: false, reason: "Pack asset provenance sourceUrl is not a valid URL." };
  }
  if (!SHA256_PATTERN.test(input.sha256)) {
    return { ok: false, reason: "Pack asset is missing a valid 64-character SHA-256 digest." };
  }
  const actual = await computeSha256Hex(input.bytes);
  if (actual !== input.sha256.toLowerCase()) {
    return {
      ok: false,
      reason: `SHA-256 verification failed for ${input.assetId} (expected ${input.sha256.slice(0, 12)}…, got ${actual.slice(0, 12)}…).`,
    };
  }
  return { ok: true, sha256: actual };
}

function isStoredPackAsset(value: unknown): value is StoredPackAsset {
  if (typeof value !== "object" || value === null) return false;
  const r = value as Record<string, unknown>;
  return (
    isPackBackdropRef(r.assetId) &&
    typeof r.packId === "string" &&
    typeof r.packName === "string" &&
    isDiurnalPhase(r.phase) &&
    r.blob instanceof ArrayBuffer &&
    typeof r.blobType === "string" &&
    (PACK_ASSET_TYPES as readonly string[]).includes(r.blobType) &&
    typeof r.byteSize === "number" &&
    typeof r.sha256 === "string" &&
    SHA256_PATTERN.test(r.sha256) &&
    typeof r.provenance === "object" &&
    r.provenance !== null &&
    isAllowedSpdxLicense((r.provenance as Record<string, unknown>).license)
  );
}

const packAssetsState = writable<readonly CachedPackAsset[]>([]);
const packUrls = new Map<string, string>();
let packsLoaded: Promise<void> | null = null;

function publishPackAssets(records: readonly StoredPackAsset[]): void {
  for (const url of packUrls.values()) URL.revokeObjectURL(url);
  packUrls.clear();
  const next: CachedPackAsset[] = [];
  for (const rec of records) {
    const url = URL.createObjectURL(new Blob([rec.blob], { type: rec.blobType }));
    packUrls.set(rec.assetId, url);
    next.push({
      assetId: rec.assetId,
      packId: rec.packId,
      packName: rec.packName,
      phase: rec.phase,
      url,
      mimeType: rec.blobType,
      byteSize: rec.byteSize,
      width: rec.width,
      height: rec.height,
      sha256: rec.sha256,
      provenance: rec.provenance,
      savedAt: rec.savedAt,
    });
  }
  packAssetsState.set(next);
}

/** Loads all cached atmosphere pack assets from IndexedDB once per session. */
export function loadCachedPacks(): Promise<void> {
  if (packsLoaded) return packsLoaded;
  if (typeof window === "undefined" || typeof indexedDB === "undefined") {
    packsLoaded = Promise.resolve();
    return packsLoaded;
  }
  packsLoaded = withPackStore<unknown[]>("readonly", (store) => store.getAll())
    .then((rows) => {
      const valid = Array.isArray(rows) ? rows.filter(isStoredPackAsset) : [];
      publishPackAssets(valid);
    })
    .catch(() => {
      // Offline / unavailable IndexedDB degrades cleanly to procedural fallbacks.
      packAssetsState.set([]);
    });
  return packsLoaded;
}

/** Reactive list of all cached, verified atmosphere pack assets. */
export const cachedPackAssets: Readable<readonly CachedPackAsset[]> = readable<readonly CachedPackAsset[]>(
  [],
  (set) => {
    const stop = packAssetsState.subscribe(set);
    void loadCachedPacks();
    return stop;
  },
);

/** Map from `pack:<id>/<phase>` backdropRef to minted `blob:` URL. */
export const packBackdropUrls: Readable<Readonly<Record<string, string>>> = derived(
  cachedPackAssets,
  ($assets) => {
    const map: Record<string, string> = {};
    for (const asset of $assets) map[asset.assetId] = asset.url;
    return map;
  },
);

/** Grouped per-pack summaries for storage and attribution UI. */
export const cachedPackSummaries: Readable<readonly CachedPackSummary[]> = derived(
  cachedPackAssets,
  ($assets) => {
    const byPack = new Map<string, CachedPackAsset[]>();
    for (const asset of $assets) {
      const list = byPack.get(asset.packId) ?? [];
      list.push(asset);
      byPack.set(asset.packId, list);
    }
    const summaries: CachedPackSummary[] = [];
    for (const [packId, assets] of byPack) {
      const first = assets[0];
      if (!first) continue;
      summaries.push({
        packId,
        packName: first.packName,
        totalBytes: assets.reduce((sum, item) => sum + item.byteSize, 0),
        assetCount: assets.length,
        provenance: first.provenance,
        verified: assets.every((item) => SHA256_PATTERN.test(item.sha256) && isAllowedSpdxLicense(item.provenance.license)),
        assets,
      });
    }
    return summaries;
  },
);

/**
 * Verifies SHA-256 and SPDX provenance for every asset in a pack, then stores
 * them in IndexedDB and mints `blob:` URLs for offline rendering.
 */
export async function savePackAssets(
  inputs: readonly PackAssetInput[],
): Promise<{ readonly ok: true; readonly count: number } | WallpaperRefusal> {
  if (inputs.length === 0) return { ok: false, reason: "No pack assets provided." };
  const records: StoredPackAsset[] = [];
  const now = Date.now();
  for (const input of inputs) {
    const checked = await verifyPackAssetIntegrity(input);
    if (!checked.ok) return checked;
    const buffer = input.bytes.buffer.slice(
      input.bytes.byteOffset,
      input.bytes.byteOffset + input.bytes.byteLength,
    ) as ArrayBuffer;
    records.push({
      assetId: input.assetId,
      packId: input.packId,
      packName: input.packName,
      phase: input.phase,
      blob: buffer,
      blobType: input.mimeType,
      byteSize: input.bytes.byteLength,
      width: input.width,
      height: input.height,
      sha256: checked.sha256,
      provenance: { ...input.provenance, sha256: checked.sha256 },
      savedAt: now,
    });
  }

  if (typeof indexedDB !== "undefined") {
    try {
      const db = await openDb();
      try {
        await new Promise<void>((resolve, reject) => {
          const tx = db.transaction(PACK_STORE, "readwrite");
          const store = tx.objectStore(PACK_STORE);
          for (const rec of records) store.put(rec);
          tx.oncomplete = () => resolve();
          tx.onerror = () => reject(tx.error ?? new Error("IndexedDB failed to store pack assets."));
          tx.onabort = () => reject(tx.error ?? new Error("IndexedDB aborted pack asset storage."));
        });
      } finally {
        db.close();
      }
      const all = await withPackStore<unknown[]>("readonly", (store) => store.getAll());
      publishPackAssets(Array.isArray(all) ? all.filter(isStoredPackAsset) : records);
    } catch (error) {
      return { ok: false, reason: `Couldn't cache pack assets: ${message(error)}` };
    }
  } else {
    publishPackAssets(records);
  }
  return { ok: true, count: records.length };
}

/** Removes all cached assets for a single atmosphere pack. */
export async function removePackAssets(packId: string): Promise<{ readonly ok: true } | WallpaperRefusal> {
  if (typeof indexedDB === "undefined") {
    packAssetsState.update((items) => items.filter((item) => item.packId !== packId));
    return { ok: true };
  }
  try {
    const existing = await withPackStore<unknown[]>("readonly", (store) => store.getAll());
    const valid = Array.isArray(existing) ? existing.filter(isStoredPackAsset) : [];
    const toDelete = valid.filter((item) => item.packId === packId).map((item) => item.assetId);
    const remaining = valid.filter((item) => item.packId !== packId);
    if (toDelete.length > 0) {
      const db = await openDb();
      try {
        await new Promise<void>((resolve, reject) => {
          const tx = db.transaction(PACK_STORE, "readwrite");
          const store = tx.objectStore(PACK_STORE);
          for (const id of toDelete) store.delete(id);
          tx.oncomplete = () => resolve();
          tx.onerror = () => reject(tx.error ?? new Error("IndexedDB failed to delete pack assets."));
          tx.onabort = () => reject(tx.error ?? new Error("IndexedDB aborted pack deletion."));
        });
      } finally {
        db.close();
      }
    }
    publishPackAssets(remaining);
    return { ok: true };
  } catch (error) {
    return { ok: false, reason: `Couldn't remove cached pack: ${message(error)}` };
  }
}

/** Clears every cached atmosphere pack from IndexedDB and revokes all pack object URLs. */
export async function clearAllPackAssets(): Promise<{ readonly ok: true } | WallpaperRefusal> {
  if (typeof indexedDB === "undefined") {
    publishPackAssets([]);
    return { ok: true };
  }
  try {
    await withPackStore("readwrite", (store) => store.clear());
    publishPackAssets([]);
    return { ok: true };
  } catch (error) {
    return { ok: false, reason: `Couldn't clear cached packs: ${message(error)}` };
  }
}

/** Formats byte counts cleanly for storage badges (e.g. `2.4 MB`, `180 KB`). */
export function formatPackBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 KB";
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}
