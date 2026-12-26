// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Which viewer a file gets, and whether a text format opens in its preview or
 * its source. Kept free of component imports: `MediaViewer` reads it eagerly.
 */

/** Text formats: the source editor stays one click away. */
export type TextPreviewFormat = "table" | "json" | "notebook";
/** Binary formats: the hex view stays one click away. */
export type BinaryPreviewFormat = "archive" | "audio" | "video" | "font" | "pdf";
export type PreviewMode = "preview" | "source";

const TEXT_FORMATS: Readonly<Record<string, TextPreviewFormat>> = {
  csv: "table",
  tsv: "table",
  tab: "table",
  psv: "table",
  json: "json",
  jsonc: "json",
  ndjson: "json",
  jsonl: "json",
  geojson: "json",
  webmanifest: "json",
  "code-workspace": "json",
  ipynb: "notebook",
};

/** The zip containers the reader lists (`ZIP_EXTENSIONS` in Rust), under one MIME type. */
const ZIPS =
  "zip jar war ear aar apk ipa vsix xpi nupkg whl docx docm xlsx xlsm pptx pptm odt ods odp epub wmod";

const BINARY_FORMATS: Readonly<Record<string, readonly [BinaryPreviewFormat, string]>> = {
  ...Object.fromEntries(ZIPS.split(" ").map((ext) => [ext, ["archive", "application/zip"] as const])),
  tar: ["archive", "application/x-tar"],
  tgz: ["archive", "application/gzip"],
  crate: ["archive", "application/gzip"],
  "tar.gz": ["archive", "application/gzip"],
  mp3: ["audio", "audio/mpeg"],
  wav: ["audio", "audio/wav"],
  ogg: ["audio", "audio/ogg"],
  oga: ["audio", "audio/ogg"],
  opus: ["audio", "audio/ogg"],
  flac: ["audio", "audio/flac"],
  m4a: ["audio", "audio/mp4"],
  aac: ["audio", "audio/aac"],
  mp4: ["video", "video/mp4"],
  m4v: ["video", "video/mp4"],
  mov: ["video", "video/quicktime"],
  webm: ["video", "video/webm"],
  ogv: ["video", "video/ogg"],
  ttf: ["font", "font/ttf"],
  otf: ["font", "font/otf"],
  woff: ["font", "font/woff"],
  woff2: ["font", "font/woff2"],
  pdf: ["pdf", "application/pdf"],
};

/** The lower-case extension, `tar.gz` included. A dotfile (`.json`) has none. */
export function previewExtension(path: string): string {
  const name = path.slice(Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1).toLowerCase();
  if (name.endsWith(".tar.gz") && name.length > 7) return "tar.gz";
  const dot = name.lastIndexOf(".");
  return dot > 0 ? name.slice(dot + 1) : "";
}

function own<T>(table: Readonly<Record<string, T>>, key: string): T | null {
  return Object.prototype.hasOwnProperty.call(table, key) ? table[key] : null;
}

export function textPreviewFormat(path: string): TextPreviewFormat | null {
  return own(TEXT_FORMATS, previewExtension(path));
}

export function binaryPreviewFormat(path: string): BinaryPreviewFormat | null {
  return own(BINARY_FORMATS, previewExtension(path))?.[0] ?? null;
}

/** The MIME type a media element or font face needs; the blob's own type is generic. */
export function binaryPreviewMime(path: string): string {
  return own(BINARY_FORMATS, previewExtension(path))?.[1] ?? "application/octet-stream";
}

/** One value per line, rather than one document. */
export function isJsonLines(path: string): boolean {
  const ext = previewExtension(path);
  return ext === "ndjson" || ext === "jsonl";
}

export const PREVIEW_MODE_STORAGE_KEY = "gitpulse.explorer.previewModes";

/**
 * JSON is mostly configuration people open to edit, so it starts in the editor;
 * a table or a notebook is unreadable as source, so those start in the preview.
 */
export const DEFAULT_PREVIEW_MODES: Readonly<Record<TextPreviewFormat, PreviewMode>> = {
  table: "preview",
  json: "source",
  notebook: "preview",
};

type StorageLike = Pick<Storage, "getItem" | "setItem">;

function defaultStorage(): StorageLike | null {
  try {
    return typeof localStorage === "undefined" ? null : localStorage;
  } catch {
    return null;
  }
}

/** What this run chose, so the choice holds when storage is refused. */
const chosen = new Map<TextPreviewFormat, PreviewMode>();

function readModes(storage: Pick<StorageLike, "getItem"> | null): Record<string, unknown> {
  if (!storage) return {};
  try {
    const parsed: unknown = JSON.parse(storage.getItem(PREVIEW_MODE_STORAGE_KEY) ?? "null");
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

export function recalledPreviewMode(
  format: TextPreviewFormat,
  storage: Pick<StorageLike, "getItem"> | null = defaultStorage(),
): PreviewMode {
  const inMemory = chosen.get(format);
  if (inMemory) return inMemory;
  const stored = readModes(storage)[format];
  return stored === "preview" || stored === "source" ? stored : DEFAULT_PREVIEW_MODES[format];
}

export function rememberPreviewMode(
  format: TextPreviewFormat,
  mode: PreviewMode,
  storage: StorageLike | null = defaultStorage(),
): void {
  chosen.set(format, mode);
  if (!storage) return;
  try {
    storage.setItem(PREVIEW_MODE_STORAGE_KEY, JSON.stringify({ ...readModes(storage), [format]: mode }));
  } catch {
    /* quota or private mode: the in-memory choice stands */
  }
}

/** For tests. */
export function clearRememberedPreviewModes(): void {
  chosen.clear();
}
