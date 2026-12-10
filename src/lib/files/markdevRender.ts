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

/**
 * Ceiling on how much markdown is rendered in one pass.
 * Mirrored in Rust (`markdown::MAX_RENDER_BYTES`).
 */
export const MAX_RENDER_BYTES = 128 * 1024;

/** Maximum number of location-free rendered markdown bodies kept in memory. */
export const MAX_RENDER_CACHE_ENTRIES = 256;

const renderCache = new Map<string, RenderedMarkdown>();

function readCache(key: string): RenderedMarkdown | undefined {
  const hit = renderCache.get(key);
  if (hit === undefined) return undefined;
  // Promote to most-recently-used so frequently revisited messages stay warm.
  renderCache.delete(key);
  renderCache.set(key, hit);
  return hit;
}

function writeCache(key: string, value: RenderedMarkdown): void {
  if (renderCache.has(key)) {
    renderCache.delete(key);
  } else if (renderCache.size >= MAX_RENDER_CACHE_ENTRIES) {
    const oldest = renderCache.keys().next().value;
    if (oldest !== undefined) renderCache.delete(oldest);
  }
  renderCache.set(key, value);
}

/** Clears the in-memory markdown render cache (used by tests). */
export function clearMarkdownRenderCache(): void {
  renderCache.clear();
}

/**
 * Renders markdown to sanitized HTML with MarkDev's renderer.
 *
 * With a `location` the note's relative pictures are read from inside the
 * repository and embedded; without one (a commit message) nothing is read and
 * the pure text->HTML result is cached in memory to skip redundant IPC calls.
 */
export async function renderMarkDevMarkdown(
  markdown: string,
  location: MarkdownLocation | null = null,
): Promise<RenderedMarkdown> {
  if (!markdown) return EMPTY_RENDER;
  if (location === null) {
    const cached = readCache(markdown);
    if (cached !== undefined) return cached;
  }
  const rendered = await invoke<RenderedMarkdown>("cmd_markdown_render", {
    text: markdown,
    repoPath: location?.repoPath ?? null,
    filePath: location?.filePath ?? null,
  });
  if (location === null) {
    writeCache(markdown, rendered);
  }
  return rendered;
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
