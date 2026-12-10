/**
 * Bounded remote image loader that routes opt-in HTTPS image fetches through
 * Rust (`cmd_fetch_remote_image`) and wraps the returned bytes in local
 * `blob:` URLs so the webview CSP can enforce `img-src 'self' data: blob:`
 * without `https:`.
 */
import { invoke } from "../ipc/invoke";
import { isOfflineMode } from "./offlineMode";

/** Registered backend command; module-level literal for check-ipc-contract. */
export const FETCH_REMOTE_IMAGE_COMMAND = "cmd_fetch_remote_image";

export type RemoteImageKind = "avatar" | "markdown";

export interface RemoteImagePayload {
  contentType: string;
  dataBase64: string;
}

const MAX_CACHED_BLOBS = 512;
const blobUrlByKey = new Map<string, string>();
const inflightByKey = new Map<string, Promise<string>>();

function cacheKey(kind: RemoteImageKind, url: string): string {
  return `${kind}\u0000${url}`;
}

function decodeBase64(b64: string): Uint8Array {
  const binary = atob(b64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

function rememberBlobUrl(key: string, blobUrl: string): void {
  if (blobUrlByKey.has(key)) {
    blobUrlByKey.delete(key);
  }
  blobUrlByKey.set(key, blobUrl);
  while (blobUrlByKey.size > MAX_CACHED_BLOBS) {
    const oldest = blobUrlByKey.entries().next();
    if (oldest.done) break;
    const [oldKey, oldUrl] = oldest.value;
    blobUrlByKey.delete(oldKey);
    if (typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
      URL.revokeObjectURL(oldUrl);
    }
  }
}

/** Returns an already-cached `blob:` URL for `(kind, url)` or `null`. */
export function cachedRemoteImageBlobUrl(kind: RemoteImageKind, url: string): string | null {
  return blobUrlByKey.get(cacheKey(kind, url)) ?? null;
}

/**
 * Fetches `url` through Rust's bounded `cmd_fetch_remote_image` command and
 * returns a local `blob:` URL. Fails fast when offline mode is active.
 */
export async function fetchRemoteImageBlobUrl(
  url: string,
  kind: RemoteImageKind,
): Promise<string> {
  if (isOfflineMode()) {
    throw new Error(
      "Waylode is in offline mode — turn off Offline mode in Settings to load remote images.",
    );
  }

  const key = cacheKey(kind, url);
  const cached = blobUrlByKey.get(key);
  if (cached !== undefined) return cached;

  const existing = inflightByKey.get(key);
  if (existing !== undefined) return existing;

  const request = (async () => {
    const payload = await invoke<RemoteImagePayload>(FETCH_REMOTE_IMAGE_COMMAND, {
      url,
      kind,
    });
    if (
      !payload ||
      typeof payload.contentType !== "string" ||
      typeof payload.dataBase64 !== "string" ||
      !payload.contentType.startsWith("image/")
    ) {
      throw new Error("Remote image response was unreadable.");
    }
    const bytes = decodeBase64(payload.dataBase64);
    const blob = new Blob([bytes.buffer as ArrayBuffer], { type: payload.contentType });
    const blobUrl = URL.createObjectURL(blob);
    rememberBlobUrl(key, blobUrl);
    return blobUrl;
  })();

  inflightByKey.set(key, request);
  try {
    return await request;
  } finally {
    inflightByKey.delete(key);
  }
}

/** Test seam: revoke and clear all cached blob URLs. */
export function resetRemoteImagesForTests(): void {
  if (typeof URL !== "undefined" && typeof URL.revokeObjectURL === "function") {
    for (const url of blobUrlByKey.values()) {
      URL.revokeObjectURL(url);
    }
  }
  blobUrlByKey.clear();
  inflightByKey.clear();
}
