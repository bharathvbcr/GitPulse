/**
 * MarkDev markdown client: render via Rust (`cmd_markdown_render`), which
 * runs MarkDev's own HTML renderer.
 *
 * The outline and the frontmatter come back with the render — one pass wrote
 * the heading ids and listed them, so an outline entry always names an id the
 * page has. Only the reading stats stay TypeScript; they are not rendering.
 */

import { invoke } from "../ipc/invoke";

export interface MarkdownHeading {
  level: number;
  /** Plain text of the heading, markup removed. */
  title: string;
  /** The rendered element's id, before {@link prepareRenderedMarkdown} prefixes it. */
  id: string;
}

/** A rendered note (`markdown::RenderedMarkdown`). */
export interface RenderedMarkdown {
  /** Sanitized body HTML; styled by `.gp-markdown`. */
  html: string;
  headings: MarkdownHeading[];
  /** The frontmatter block's `key: value` lines; not part of `html`. */
  frontmatter: FrontmatterField[];
  /** UTF-8 bytes past {@link MAX_RENDER_BYTES} that were not rendered. */
  omittedBytes: number;
}

/** Where a rendered note lives, so its relative pictures can be read. */
export interface MarkdownLocation {
  /** Absolute repository root. */
  repoPath: string;
  /** Repository-relative path of the note. */
  filePath: string;
}

export const EMPTY_RENDER: RenderedMarkdown = Object.freeze({
  html: "",
  headings: [],
  frontmatter: [],
  omittedBytes: 0,
}) as RenderedMarkdown;

export interface DocumentStats {
  wordCount: number;
  charCount: number;
  lineCount: number;
  readingTimeMinutes: number;
  headingCount: number;
  linkCount: number;
}

export interface FrontmatterField {
  key: string;
  value: string;
}

/** A sandboxed local audio or video file returned by `cmd_read_markdown_media`. */
export interface MarkdownMedia {
  base64: string;
  mime: string;
  sizeBytes: number;
}

/**
 * Ceiling on how much markdown is rendered in one pass.
 * Mirrored in Rust (`markdown::MAX_RENDER_BYTES`).
 */
export const MAX_RENDER_BYTES = 128 * 1024;

/** Maximum number of stateless (`location === null`) renders held in memory. */
export const STATELESS_RENDER_CACHE_LIMIT = 128;

const statelessRenderCache = new Map<string, RenderedMarkdown>();

function readStatelessCache(markdown: string): RenderedMarkdown | undefined {
  const cached = statelessRenderCache.get(markdown);
  if (cached === undefined) return undefined;
  // Promote to most-recently-used.
  statelessRenderCache.delete(markdown);
  statelessRenderCache.set(markdown, cached);
  return cached;
}

function writeStatelessCache(markdown: string, rendered: RenderedMarkdown): void {
  if (markdown.length > MAX_RENDER_BYTES) return;
  if (statelessRenderCache.has(markdown)) {
    statelessRenderCache.delete(markdown);
  }
  statelessRenderCache.set(markdown, rendered);
  while (statelessRenderCache.size > STATELESS_RENDER_CACHE_LIMIT) {
    const oldestKey = statelessRenderCache.keys().next().value;
    if (oldestKey === undefined) break;
    statelessRenderCache.delete(oldestKey);
  }
}

/** Clears the in-memory stateless Markdown render cache (intended for tests). */
export function clearMarkDevRenderCache(): void {
  statelessRenderCache.clear();
}

export interface CappedMarkdown {
  /** Prefix of the input within the UTF-8 byte budget. */
  text: string;
  /** UTF-8 bytes omitted past the budget; 0 when the whole string fit. */
  omittedBytes: number;
}

/**
 * Slices `markdown` to at most `maxBytes` UTF-8 bytes before crossing IPC,
 * matching Rust's `markdown::cap`: cuts after the last `\n` in range so the
 * final rendered line is whole, falling back to the exact character boundary
 * when a single line exceeds the budget. Never splits a UTF-16 surrogate pair.
 */
export function capMarkdownForRender(
  markdown: string,
  maxBytes: number = MAX_RENDER_BYTES,
): CappedMarkdown {
  if (!markdown) return { text: "", omittedBytes: 0 };
  const budget = Math.max(0, maxBytes);
  // Every UTF-16 code unit encodes to at most 3 UTF-8 bytes (a surrogate pair
  // is 2 code units → 4 bytes), so strings below budget/3 always fit without scanning.
  if (markdown.length * 3 <= budget) {
    return { text: markdown, omittedBytes: 0 };
  }

  let totalBytes = 0;
  let cutIndex = 0;
  let cutBytes = 0;
  let lastNewlineEnd = 0;
  let lastNewlineBytes = 0;

  for (let i = 0; i < markdown.length; ) {
    const code = markdown.charCodeAt(i);
    let unitCount = 1;
    let byteLen: number;

    if (code <= 0x7f) {
      byteLen = 1;
    } else if (code <= 0x7ff) {
      byteLen = 2;
    } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < markdown.length) {
      const next = markdown.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        unitCount = 2;
        byteLen = 4;
      } else {
        // Unpaired surrogate encodes as U+FFFD (3 UTF-8 bytes).
        byteLen = 3;
      }
    } else {
      byteLen = 3;
    }

    totalBytes += byteLen;
    i += unitCount;

    if (totalBytes <= budget) {
      cutIndex = i;
      cutBytes = totalBytes;
      if (code === 0x0a) {
        lastNewlineEnd = i;
        lastNewlineBytes = totalBytes;
      }
    }
  }

  if (totalBytes <= budget) {
    return { text: markdown, omittedBytes: 0 };
  }

  const sliceEnd = lastNewlineEnd > 0 ? lastNewlineEnd : cutIndex;
  const sliceBytes = lastNewlineEnd > 0 ? lastNewlineBytes : cutBytes;
  return {
    text: markdown.slice(0, sliceEnd),
    omittedBytes: totalBytes - sliceBytes,
  };
}

/**
 * Renders markdown to sanitized HTML with MarkDev's renderer.
 *
 * With a `location` the note's relative pictures are read from inside the
 * repository and embedded; without one (a commit message, PR body, or Mavi
 * reply) nothing is read and the result is memoized in a bounded LRU cache so
 * tab switches, collapsed thinking blocks, and message lists avoid duplicate IPC.
 */
export async function renderMarkDevMarkdown(
  markdown: string,
  location: MarkdownLocation | null = null,
): Promise<RenderedMarkdown> {
  if (!markdown) return EMPTY_RENDER;
  if (location === null) {
    const cached = readStatelessCache(markdown);
    if (cached !== undefined) return cached;
  }
  const capped = capMarkdownForRender(markdown);
  if (!capped.text) {
    return { ...EMPTY_RENDER, omittedBytes: capped.omittedBytes };
  }
  const result = await invoke<RenderedMarkdown>("cmd_markdown_render", {
    text: capped.text,
    repoPath: location?.repoPath ?? null,
    filePath: location?.filePath ?? null,
  });
  const rendered =
    capped.omittedBytes === 0
      ? result
      : { ...result, omittedBytes: result.omittedBytes + capped.omittedBytes };
  if (location === null) {
    writeStatelessCache(markdown, rendered);
  }
  return rendered;
}

/**
 * Reads a verified local audio or video file confined to a trusted repository
 * or registered browsed folder via `cmd_read_markdown_media`.
 */
export async function readMarkdownMedia(repoPath: string, filePath: string): Promise<MarkdownMedia> {
  return invoke<MarkdownMedia>("cmd_read_markdown_media", {
    repoPath,
    filePath,
  });
}

/** Decodes a base64 media payload into a `blob:` URL owned by the caller. */
export function decodeBase64ToBlobUrl(media: Pick<MarkdownMedia, "base64" | "mime">): string {
  const binary = atob(media.base64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return URL.createObjectURL(new Blob([bytes], { type: media.mime }));
}

/** Calculates reading metrics and structural stats for a Markdown document. */
export function calculateDocumentStats(text: string): DocumentStats {
  if (!text) {
    return {
      wordCount: 0,
      charCount: 0,
      lineCount: 0,
      readingTimeMinutes: 0,
      headingCount: 0,
      linkCount: 0,
    };
  }

  const lines = text.split(/\r?\n/);
  const withoutCode = text.replace(/```[\s\S]*?```/g, " ");
  const words = withoutCode
    .replace(/[#>*_\-\[\]\(\)`]/g, " ")
    .split(/\s+/)
    .filter(Boolean);

  const headingCount = (withoutCode.match(/^#{1,6}\s+\S+/gm) || []).length;
  // Bounded quantifiers: an unmatched `[` must not scan to end-of-string from
  // every position (was quadratic — measured 1235ms → 0ms on adversarial input).
  const mdLinks = withoutCode.match(/\[[^\]\n]{0,200}\]\([^)\n]{0,500}\)/g) || [];
  const wikiLinks = withoutCode.match(/\[\[[^\]\n]{0,200}\]\]/g) || [];

  return {
    wordCount: words.length,
    charCount: text.length,
    lineCount: lines.length,
    readingTimeMinutes: Math.max(1, Math.ceil(words.length / 200)),
    headingCount,
    linkCount: mdLinks.length + wikiLinks.length,
  };
}
