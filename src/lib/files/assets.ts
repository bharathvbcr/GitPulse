// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The asset viewer's side of `src-tauri/src/asset`: what a binary file is, and
 * its content when this WebView can show it.
 */
import { invoke } from "../ipc/invoke";

/** Rust `asset::AssetKind`. */
export type AssetKind =
  | "audio"
  | "video"
  | "image"
  | "texture"
  | "model"
  | "game"
  | "font"
  | "archive"
  | "document"
  | "program"
  | "data"
  | "unknown";

/** Rust `asset::AssetPreview`: how the content can be shown. */
export type AssetPreview = "none" | "audio" | "video" | "image" | "texture" | "model" | "font";

export interface AssetFact {
  label: string;
  value: string;
}

export interface AssetEntry {
  name: string;
  size_bytes: number | null;
}

/** The files inside an archive or a game package. */
export interface AssetListing {
  entries: AssetEntry[];
  /** Null when the count stopped before the end. */
  total: number | null;
  /** `entries` is not all of them. */
  truncated: boolean;
}

export interface AssetInspection {
  kind: AssetKind;
  format: string;
  mime: string;
  size_bytes: number;
  preview: AssetPreview;
  facts: AssetFact[];
  listing: AssetListing | null;
}

/** Where a file is: a repository, or a folder being browsed. */
export interface AssetPlace {
  root: string;
  path: string;
  folder: boolean;
}

/** `asset_read::MAX_ASSET_BYTES`: past this the backend refuses a preview. */
export const MAX_PREVIEW_BYTES = 64 * 1024 * 1024;

/** Past this a preview waits for a click, so browsing past a video costs nothing. */
export const AUTO_PREVIEW_BYTES = 16 * 1024 * 1024;

export type PreviewPlan = "none" | "auto" | "ask" | "too_large";

export function previewPlan(asset: Pick<AssetInspection, "preview" | "size_bytes">): PreviewPlan {
  if (asset.preview === "none") return "none";
  if (asset.size_bytes > MAX_PREVIEW_BYTES) return "too_large";
  return asset.size_bytes > AUTO_PREVIEW_BYTES ? "ask" : "auto";
}

const args = (place: AssetPlace) => ({
  rootPath: place.root,
  filePath: place.path,
  folder: place.folder,
});

export function inspectAsset(place: AssetPlace): Promise<AssetInspection> {
  return invoke<AssetInspection>("cmd_inspect_asset", args(place));
}

/** Aborting `signal` drops a preview that has not been started. */
export function readAssetBytes(place: AssetPlace, signal?: AbortSignal): Promise<ArrayBuffer> {
  return invoke<ArrayBuffer>("cmd_read_asset_bytes", args(place), { signal });
}

export interface DecodedTexture {
  width: number;
  height: number;
  rgba: Uint8ClampedArray<ArrayBuffer>;
}

/** Reads `read_asset_texture`'s layout; throws when the sizes disagree. */
export function decodeTexturePayload(buffer: ArrayBuffer): DecodedTexture {
  if (buffer.byteLength < 8) throw new Error("Couldn't read this texture.");
  const header = new DataView(buffer);
  const width = header.getUint32(0, true);
  const height = header.getUint32(4, true);
  if (width === 0 || height === 0 || buffer.byteLength !== 8 + width * height * 4) {
    throw new Error("Couldn't read this texture.");
  }
  return { width, height, rgba: new Uint8ClampedArray(buffer, 8) };
}

export async function readAssetTexture(place: AssetPlace, signal?: AbortSignal): Promise<DecodedTexture> {
  return decodeTexturePayload(await invoke<ArrayBuffer>("cmd_read_asset_texture", args(place), { signal }));
}

/** A model as separate triangles: every three vertices are one. */
export interface DecodedModel {
  zUp: boolean;
  /** x, y, z per vertex. */
  positions: Float32Array<ArrayBuffer>;
  /** x, y, z and padding per vertex, as signed fractions of 127. */
  normals: Int8Array<ArrayBuffer>;
  /** RGBA per vertex. */
  colors: Uint8Array<ArrayBuffer>;
}

/** Reads `read_asset_model`'s layout; throws when the sizes disagree. */
export function decodeModelPayload(buffer: ArrayBuffer): DecodedModel {
  const header = buffer.byteLength >= 8 ? new DataView(buffer) : null;
  const vertices = header?.getUint32(0, true) ?? 0;
  if (!header || vertices === 0 || vertices % 3 !== 0 || buffer.byteLength !== 8 + vertices * 20) {
    throw new Error("Couldn't read this model.");
  }
  return {
    zUp: header.getUint32(4, true) === 1,
    positions: new Float32Array(buffer, 8, vertices * 3),
    normals: new Int8Array(buffer, 8 + vertices * 12, vertices * 4),
    colors: new Uint8Array(buffer, 8 + vertices * 16, vertices * 4),
  };
}

export async function readAssetModel(place: AssetPlace, signal?: AbortSignal): Promise<DecodedModel> {
  return decodeModelPayload(await invoke<ArrayBuffer>("cmd_read_asset_model", args(place), { signal }));
}

/** "First 500 of 12,345 files" when the listing was cut, else "3 files". */
export function listingSummary({ entries, total, truncated }: AssetListing): string {
  const count = (n: number) => n.toLocaleString("en-US");
  const shown = entries.length;
  if (!truncated) return `${count(total ?? shown)} ${(total ?? shown) === 1 ? "file" : "files"}`;
  return total !== null && total > shown
    ? `First ${count(shown)} of ${count(total)} files`
    : `First ${count(shown)} ${shown === 1 ? "file" : "files"}; there are more`;
}
