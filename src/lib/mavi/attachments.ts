// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Pure attachment helpers shared across Mavi's store, composer, and timeline.
 */
import { relativeTo } from "./rows";
import type {
  MaviAttachmentDraft,
  MaviAttachmentInfo,
  MaviAttachmentInput,
  MaviAttachmentKind,
} from "./types";

export const MAX_MAVI_ATTACHMENTS = 12;
export const MAX_MAVI_IMAGE_BYTES = 5 * 1024 * 1024;

const INLINE_IMAGE_MIME_TYPES = new Set([
  "image/png",
  "image/jpeg",
  "image/gif",
  "image/webp",
]);

const MIME_BY_EXTENSION: Readonly<Record<string, string>> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  svg: "image/svg+xml",
  bmp: "image/bmp",
  ico: "image/x-icon",
  pdf: "application/pdf",
  json: "application/json",
  md: "text/markdown",
  markdown: "text/markdown",
  txt: "text/plain",
  log: "text/plain",
  csv: "text/csv",
  html: "text/html",
  htm: "text/html",
  css: "text/css",
  js: "text/javascript",
  mjs: "text/javascript",
  cjs: "text/javascript",
  ts: "text/typescript",
  mts: "text/typescript",
  cts: "text/typescript",
  xml: "application/xml",
  yaml: "application/yaml",
  yml: "application/yaml",
};

let fallbackIdCounter = 0;

function nextAttachmentId(): string {
  fallbackIdCounter += 1;
  try {
    if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
      return crypto.randomUUID();
    }
  } catch {
    /* fallback below */
  }
  return `att-${Date.now()}-${fallbackIdCounter}`;
}

function basenameOf(nameOrPath: string): string {
  const cleaned = nameOrPath.replace(/[\\/]+$/, "");
  const slash = Math.max(cleaned.lastIndexOf("/"), cleaned.lastIndexOf("\\"));
  return slash >= 0 ? cleaned.slice(slash + 1) : cleaned;
}

/** Infers a MIME type from a filename or path extension, or null when unknown. */
export function inferMimeType(nameOrPath: string): string | null {
  const base = basenameOf(nameOrPath);
  const dot = base.lastIndexOf(".");
  if (dot <= 0 || dot === base.length - 1) return null;
  const ext = base.slice(dot + 1).toLowerCase();
  return MIME_BY_EXTENSION[ext] ?? null;
}

/** Classifies an attachment as an inlineable image, directory, or file. */
export function inferAttachmentKind(
  nameOrPath: string,
  mimeType?: string | null,
): MaviAttachmentKind {
  const resolved = (mimeType?.trim() || inferMimeType(nameOrPath) || "").toLowerCase();
  if (resolved === "inode/directory") return "directory";
  if (nameOrPath.length > 1 && (nameOrPath.endsWith("/") || nameOrPath.endsWith("\\"))) {
    return "directory";
  }
  if (INLINE_IMAGE_MIME_TYPES.has(resolved)) return "image";
  return "file";
}

/** Converts host `MaviAttachmentInfo` into an editable composer draft. */
export function attachmentDraftFromInfo(
  info: MaviAttachmentInfo,
  root: string | null,
): MaviAttachmentDraft {
  const relativePath = info.path && root ? relativeTo(info.path, root) : null;
  return {
    id: nextAttachmentId(),
    path: info.path,
    relativePath,
    name: info.name,
    kind: info.kind,
    mimeType: info.mimeType,
    sizeBytes: info.sizeBytes,
    ...(info.previewDataUrl !== undefined ? { previewDataUrl: info.previewDataUrl } : {}),
    ...(info.warning !== undefined ? { warning: info.warning } : {}),
  };
}

/**
 * Merges incoming attachment drafts into existing ones, deduplicating by
 * non-null `path` and enforcing `maxCount`. Returns the merged list and the
 * count of items dropped due to the cap.
 */
export function mergeAttachments(
  existing: readonly MaviAttachmentDraft[],
  incoming: readonly MaviAttachmentDraft[],
  maxCount = MAX_MAVI_ATTACHMENTS,
): { items: MaviAttachmentDraft[]; dropped: number } {
  const limit = Math.max(0, maxCount);
  const seenPaths = new Set<string>();
  const items: MaviAttachmentDraft[] = [];
  let dropped = 0;

  for (const draft of existing) {
    if (draft.path) {
      if (seenPaths.has(draft.path)) continue;
      seenPaths.add(draft.path);
    }
    if (items.length < limit) {
      items.push(draft);
    } else {
      dropped += 1;
    }
  }

  for (const draft of incoming) {
    if (draft.path) {
      if (seenPaths.has(draft.path)) continue;
      seenPaths.add(draft.path);
    }
    if (items.length < limit) {
      items.push(draft);
    } else {
      dropped += 1;
    }
  }

  return { items, dropped };
}

/**
 * Deduplicates incoming local paths against `existing` attachments and within
 * `incomingPaths`, capping inspection to remaining capacity so the caller can
 * accurately report how many unique additions were skipped.
 */
export function planPathAttachments(
  existing: readonly MaviAttachmentDraft[],
  incomingPaths: readonly string[],
  maxCount = MAX_MAVI_ATTACHMENTS,
): { toInspect: string[]; skipped: number } {
  const limit = Math.max(0, maxCount);
  const seen = new Set<string>();
  for (const draft of existing) {
    if (draft.path) seen.add(draft.path);
  }
  const uniqueNew: string[] = [];
  for (const raw of incomingPaths) {
    if (!raw || seen.has(raw)) continue;
    seen.add(raw);
    uniqueNew.push(raw);
  }
  const capacity = Math.max(0, limit - existing.length);
  const toInspect = uniqueNew.slice(0, capacity);
  return {
    toInspect,
    skipped: uniqueNew.length - toInspect.length,
  };
}

/**
 * Converts UI drafts into IPC inputs. Omits `dataBase64` whenever `path` is
 * present so local disk images are read directly by the Rust backend.
 */
export function toAttachmentInputs(
  drafts: readonly MaviAttachmentDraft[],
): MaviAttachmentInput[] {
  return drafts.map((draft) => ({
    path: draft.path,
    name: draft.name,
    kind: draft.kind,
    mimeType: draft.mimeType,
    ...(!draft.path && draft.dataBase64 ? { dataBase64: draft.dataBase64 } : {}),
    sizeBytes: draft.sizeBytes,
  }));
}

/** Formats attachments as plain-text path references for Antigravity / plain prompts. */
export function formatAttachmentsForPlainPrompt(
  text: string,
  drafts: readonly MaviAttachmentDraft[],
  root: string | null,
): string {
  const trimmed = text.trim();
  if (drafts.length === 0) return trimmed;

  const lines = drafts.map((draft) => {
    const label =
      (draft.path && root ? relativeTo(draft.path, root) : null) ??
      draft.relativePath ??
      draft.path ??
      draft.name;
    if (draft.kind === "directory") {
      const clean = label.replace(/[\\/]+$/, "");
      return `- ${clean}/ (directory)`;
    }
    if (draft.kind === "image") {
      return draft.path
        ? `- ${label} (image)`
        : `- ${label} (image, clipboard/in-memory — no disk path)`;
    }
    return `- ${label} (file)`;
  });

  const block = `Attached files:\n${lines.join("\n")}`;
  return trimmed ? `${trimmed}\n\n${block}` : block;
}

/** Produces a short fallback thread title when a first message has only attachments. */
export function fallbackTitleForAttachments(
  drafts: readonly MaviAttachmentDraft[] | undefined,
): string {
  if (!drafts?.length) return "";
  if (drafts.length === 1) return `Attached ${drafts[0]!.name}`;
  return `Attached ${drafts.length} files`;
}

function bytesToBase64(bytes: Uint8Array): string {
  let binary = "";
  const chunkSize = 0x8000;
  for (let i = 0; i < bytes.length; i += chunkSize) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunkSize));
  }
  return btoa(binary);
}

function readViaFileReader(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === "string") resolve(reader.result);
      else reject(new Error("Unexpected FileReader result."));
    };
    reader.onerror = () => reject(reader.error ?? new Error("Failed to read file."));
    reader.readAsDataURL(file);
  });
}

/**
 * Reads dropped or pasted browser `File` objects into `MaviAttachmentDraft`s.
 * Inline-supported images <= 5 MiB are encoded as `previewDataUrl` + raw `dataBase64`;
 * oversized images and non-image files become metadata-only drafts.
 */
export async function readBrowserFiles(
  files: FileList | readonly File[],
): Promise<MaviAttachmentDraft[]> {
  const list = Array.from(files);
  const out: MaviAttachmentDraft[] = [];

  for (const file of list) {
    const name = file.name || "attachment";
    const rawMime = file.type?.trim().toLowerCase() || null;
    const mimeType = rawMime || inferMimeType(name);
    const kind = inferAttachmentKind(name, mimeType);
    const sizeBytes = Number.isFinite(file.size) ? file.size : null;

    if (kind === "image" && mimeType && INLINE_IMAGE_MIME_TYPES.has(mimeType)) {
      if (sizeBytes !== null && sizeBytes > MAX_MAVI_IMAGE_BYTES) {
        out.push({
          id: nextAttachmentId(),
          path: null,
          relativePath: null,
          name,
          kind,
          mimeType,
          sizeBytes,
          warning: `Image exceeds ${formatBytes(MAX_MAVI_IMAGE_BYTES)} inline limit (${formatBytes(sizeBytes)}).`,
        });
        continue;
      }

      try {
        let dataBase64: string;
        if (typeof file.arrayBuffer === "function") {
          const buf = new Uint8Array(await file.arrayBuffer());
          dataBase64 = bytesToBase64(buf);
        } else if (typeof FileReader !== "undefined") {
          const dataUrl = await readViaFileReader(file);
          const comma = dataUrl.indexOf(",");
          dataBase64 = comma >= 0 ? dataUrl.slice(comma + 1) : "";
        } else {
          throw new Error("No file reader available.");
        }

        const previewDataUrl = `data:${mimeType};base64,${dataBase64}`;
        out.push({
          id: nextAttachmentId(),
          path: null,
          relativePath: null,
          name,
          kind,
          mimeType,
          sizeBytes,
          previewDataUrl,
          dataBase64,
        });
      } catch {
        out.push({
          id: nextAttachmentId(),
          path: null,
          relativePath: null,
          name,
          kind,
          mimeType,
          sizeBytes,
          warning: "Couldn't read image data.",
        });
      }
      continue;
    }

    out.push({
      id: nextAttachmentId(),
      path: null,
      relativePath: null,
      name,
      kind,
      mimeType,
      sizeBytes,
    });
  }

  return out;
}

function isImageFile(file: File): boolean {
  const mime = (file.type?.trim() || inferMimeType(file.name) || "").toLowerCase();
  return mime.startsWith("image/");
}

/** Extracts pasted image files from a clipboard `DataTransfer` payload. */
export function extractClipboardImageFiles(
  clipboardData: DataTransfer | null | undefined,
): File[] {
  if (!clipboardData) return [];

  const fromItems: File[] = [];
  if (clipboardData.items && clipboardData.items.length > 0) {
    for (const item of Array.from(clipboardData.items)) {
      if (item.kind !== "file") continue;
      const file = item.getAsFile();
      if (file && (item.type.toLowerCase().startsWith("image/") || isImageFile(file))) {
        fromItems.push(file);
      }
    }
  }
  if (fromItems.length > 0) return fromItems;

  if (clipboardData.files && clipboardData.files.length > 0) {
    return Array.from(clipboardData.files).filter(isImageFile);
  }
  return [];
}

/** Formats a byte count into a compact human-readable label. */
export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) {
    return "";
  }
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(bytes < 10 * 1024 ? 1 : 0)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GiB`;
}
