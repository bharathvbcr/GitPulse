/**
 * Synchronous client-side Markdown parser and allowlist HTML sanitizer.
 *
 * Designed for zero-latency rendering of streaming assistant replies, live
 * split-pane previews, commit messages, PR descriptions, and agent prose
 * without Rust IPC round-trips. Output structure matches `.gp-markdown` /
 * `.gp-markdown-compact` in `src/app.css` and Rust `markdev-html`, and every
 * returned HTML string passes through {@link sanitizeMarkdownHtml} before
 * reaching `MarkdownContent.svelte`.
 */

/** Ceiling on how much markdown is rendered in one pass (matches Rust `markdown::MAX_RENDER_BYTES`). */
const MAX_RENDER_BYTES = 128 * 1024;

export interface ClientMarkdownOptions {
  /**
   * When true, gracefully auto-closes unfinished streaming blocks (fenced code
   * blocks, inline code spans, trailing emphasis/strong/strikethrough, and
   * incomplete links) so every animation frame renders cleanly without flicker.
   */
  streaming?: boolean;
}

type Alignment = "left" | "center" | "right" | null;

const MAX_NESTING_DEPTH = 16;

const ALLOWED_TAGS = new Set([
  "h1",
  "h2",
  "h3",
  "h4",
  "h5",
  "h6",
  "p",
  "br",
  "hr",
  "blockquote",
  "pre",
  "code",
  "ul",
  "ol",
  "li",
  "dl",
  "dt",
  "dd",
  "table",
  "thead",
  "tbody",
  "tr",
  "th",
  "td",
  "strong",
  "em",
  "del",
  "mark",
  "a",
  "img",
  "input",
  "div",
  "span",
  "sup",
]);

const VOID_TAGS = new Set(["br", "hr", "img", "input"]);

const GLOBAL_ALLOWED_ATTRS = new Set(["class", "id"]);

const TAG_ALLOWED_ATTRS: Record<string, Set<string>> = {
  a: new Set(["href", "title", "aria-label"]),
  img: new Set(["src", "alt", "title", "loading", "data-withheld-src"]),
  input: new Set(["type", "disabled", "checked"]),
  ol: new Set(["start"]),
  th: new Set(["style"]),
  td: new Set(["style"]),
  div: new Set(["data-callout", "data-callout-type"]),
};

const CALLOUT_LABELS: Record<string, string> = {
  note: "Note",
  tip: "Tip",
  success: "Success",
  important: "Important",
  example: "Example",
  warning: "Warning",
  question: "Question",
  caution: "Caution",
  danger: "Danger",
  failure: "Failure",
  bug: "Bug",
};

function escapeHtml(text: string): string {
  return text
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;");
}

function escapeAttr(text: string): string {
  return escapeHtml(text).replace(/'/g, "&#39;");
}

/**
 * Caps input at {@link MAX_RENDER_BYTES} on a newline boundary when possible,
 * matching Rust `markdown::cap`.
 */
function capSource(source: string): string {
  if (source.length <= MAX_RENDER_BYTES) return source;
  const slice = source.slice(0, MAX_RENDER_BYTES);
  const lastNewline = slice.lastIndexOf("\n");
  return lastNewline >= 0 ? slice.slice(0, lastNewline + 1) : slice;
}

/**
 * Sanitizes a link destination. Allows `http:`, `https:`, `mailto:`, fragment
 * `#...`, and relative paths; refuses active schemes (`javascript:`,
 * `vbscript:`, `data:`, etc.) by returning `#` (matching `markdev-html`).
 */
function sanitizeLinkUrl(raw: string): string {
  const trimmed = raw.trim();
  if (!trimmed) return "#";
  if (trimmed.startsWith("#")) return trimmed;
  // Strip ASCII control characters and whitespace when checking scheme.
  const normalized = trimmed.replace(/[\u0000-\u0020]+/g, "").toLowerCase();
  if (/^[a-z][a-z0-9+.-]*:/.test(normalized)) {
    if (
      normalized.startsWith("http:") ||
      normalized.startsWith("https:") ||
      normalized.startsWith("mailto:")
    ) {
      return trimmed;
    }
    return "#";
  }
  return trimmed;
}

/**
 * Classifies an image destination to match `markdev-html` + `markdownLinks.ts`:
 * - `https://...` -> withheld (`src="#" data-withheld-src="..."`)
 * - unsafe schemes (`javascript:`, `vbscript:`, non-image `data:`) -> refused (`src="#"`)
 * - relative paths / `http:` -> kept in `src` so `prepareRenderedMarkdown` replaces with `.gp-md-missing-picture`.
 */
function classifyImageUrl(raw: string): { src: string; withheldSrc: string | null } {
  const trimmed = raw.trim();
  if (!trimmed) return { src: "#", withheldSrc: null };
  const normalized = trimmed.replace(/[\u0000-\u0020]+/g, "").toLowerCase();
  if (normalized.startsWith("https://")) {
    return { src: "#", withheldSrc: trimmed };
  }
  if (/^[a-z][a-z0-9+.-]*:/.test(normalized)) {
    if (normalized.startsWith("http://") || normalized.startsWith("data:image/")) {
      return { src: trimmed, withheldSrc: null };
    }
    return { src: "#", withheldSrc: null };
  }
  return { src: trimmed, withheldSrc: null };
}

/**
 * Computes a GitHub/MarkDev-compatible heading slug from raw heading text.
 */
function slugifyHeading(raw: string, seen: Map<string, number>): string {
  // Strip basic inline markdown syntax before slugging.
  const plain = raw
    .replace(/`([^`]*)`/g, "$1")
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/[*_~=`]/g, "")
    .trim()
    .toLowerCase();
  let base = plain
    .replace(/[^a-z0-9\s-]/g, "")
    .replace(/\s+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^-|-$/g, "");
  if (!base) base = "section";
  const count = seen.get(base) ?? 0;
  seen.set(base, count + 1);
  return count === 0 ? base : `${base}-${count}`;
}

/**
 * Auto-closes incomplete streaming Markdown constructs so partial tokens
 * render smoothly on every frame without raw fence or marker flicker.
 */
function prepareStreamingSource(source: string): string {
  const lines = source.split("\n");
  let openFence: { char: string; len: number } | null = null;

  for (const line of lines) {
    const trimmed = line.replace(/^\s{0,3}/, "");
    if (!openFence) {
      const m = /^(`{3,}|~{3,})/.exec(trimmed);
      if (m) {
        const fence = m[1];
        const rest = trimmed.slice(fence.length);
        // Backtick info strings cannot contain backticks.
        if (fence[0] !== "`" || !rest.includes("`")) {
          openFence = { char: fence[0], len: fence.length };
        }
      }
    } else {
      const closeRe = new RegExp(`^${openFence.char}{${openFence.len},}\\s*$`);
      if (closeRe.test(trimmed)) {
        openFence = null;
      }
    }
  }

  let result = source;
  if (openFence) {
    const suffix = result.endsWith("\n") ? "" : "\n";
    result = `${result}${suffix}${openFence.char.repeat(openFence.len)}`;
    return result;
  }

  // Handle unclosed inline code or emphasis on the trailing line/paragraph.
  const lastBlank = result.lastIndexOf("\n\n");
  const tailStart = lastBlank >= 0 ? lastBlank + 2 : 0;
  const tail = result.slice(tailStart);

  // Count unmatched backtick runs in tail.
  let openTickLen = 0;
  let i = 0;
  while (i < tail.length) {
    if (tail[i] === "\\" && openTickLen === 0) {
      i += 2;
      continue;
    }
    if (tail[i] === "`") {
      let len = 0;
      while (i + len < tail.length && tail[i + len] === "`") len += 1;
      if (openTickLen === 0) {
        openTickLen = len;
      } else if (len === openTickLen) {
        openTickLen = 0;
      }
      i += len;
      continue;
    }
    i += 1;
  }

  if (openTickLen > 0) {
    return `${result}${"`".repeat(openTickLen)}`;
  }

  // Auto-close a single trailing unclosed **, ~~, ==, or * marker when followed
  // by non-whitespace content (avoid closing list bullets or bare markers).
  const inlineClosers: Array<{ marker: string; re: RegExp }> = [
    { marker: "**", re: /(?:^|[\s(])\*\*([^\s*][^*\n]*)$/ },
    { marker: "~~", re: /(?:^|[\s(])~~([^\s~][^~\n]*)$/ },
    { marker: "==", re: /(?:^|[\s(])==([^\s=][^=\n]*)$/ },
  ];
  for (const { marker, re } of inlineClosers) {
    // Count occurrences of marker outside backticks in tail.
    const count = countUnescapedToken(tail, marker);
    if (count % 2 === 1 && re.test(tail)) {
      result = `${result}${marker}`;
      break;
    }
  }

  return result;
}

function countUnescapedToken(text: string, token: string): number {
  let count = 0;
  let inCode = false;
  for (let i = 0; i < text.length; i += 1) {
    if (text[i] === "\\" && !inCode) {
      i += 1;
      continue;
    }
    if (text[i] === "`") {
      inCode = !inCode;
      continue;
    }
    if (!inCode && text.startsWith(token, i)) {
      count += 1;
      i += token.length - 1;
    }
  }
  return count;
}

// ---------------------------------------------------------------------------
// Inline parser (linear-time single-pass scanner, no catastrophic regexes)
// ---------------------------------------------------------------------------

function renderInline(text: string, streaming: boolean): string {
  let out = "";
  let i = 0;
  const len = text.length;

  while (i < len) {
    const ch = text[i];

    // Hard line break: `\` followed by `\n` or two+ spaces followed by `\n`.
    if (ch === "\\" && i + 1 < len) {
      const next = text[i + 1];
      if (next === "\n") {
        out += "<br />\n";
        i += 2;
        continue;
      }
      if (/[\\`*_{}[\]()#+\-.!~=|<>]/.test(next)) {
        out += escapeHtml(next);
        i += 2;
        continue;
      }
    }

    if (ch === " " && i + 2 < len && text[i + 1] === " ") {
      let spaces = 2;
      while (i + spaces < len && text[i + spaces] === " ") spaces += 1;
      if (i + spaces < len && text[i + spaces] === "\n") {
        out += "<br />\n";
        i += spaces + 1;
        continue;
      }
    }

    // Inline code span: one or more backticks.
    if (ch === "`") {
      let ticks = 1;
      while (i + ticks < len && text[i + ticks] === "`") ticks += 1;
      const closeIdx = findClosingBackticks(text, i + ticks, ticks);
      if (closeIdx !== -1) {
        let code = text.slice(i + ticks, closeIdx);
        if (code.length >= 2 && code.startsWith(" ") && code.endsWith(" ") && /[^ ]/.test(code)) {
          code = code.slice(1, -1);
        }
        out += `<code>${escapeHtml(code)}</code>`;
        i = closeIdx + ticks;
        continue;
      }
      out += "`".repeat(ticks);
      i += ticks;
      continue;
    }

    // Image: ![alt](url)
    if (ch === "!" && i + 1 < len && text[i + 1] === "[") {
      const parsed = parseLinkOrImage(text, i + 1);
      if (parsed) {
        const { src, withheldSrc } = classifyImageUrl(parsed.url);
        const titleAttr = parsed.title ? ` title="${escapeAttr(parsed.title)}"` : "";
        const withheldAttr = withheldSrc ? ` data-withheld-src="${escapeAttr(withheldSrc)}"` : "";
        out += `<img src="${escapeAttr(src)}"${withheldAttr} alt="${escapeAttr(parsed.label)}"${titleAttr} loading="lazy" />`;
        i = parsed.end;
        continue;
      }
    }

    // Link: [label](url "title")
    if (ch === "[") {
      const parsed = parseLinkOrImage(text, i);
      if (parsed) {
        const href = sanitizeLinkUrl(parsed.url);
        const titleAttr = parsed.title ? ` title="${escapeAttr(parsed.title)}"` : "";
        const inner = renderInline(parsed.label, streaming);
        out += `<a href="${escapeAttr(href)}"${titleAttr}>${inner}</a>`;
        i = parsed.end;
        continue;
      }
      // Incomplete streaming link at tail: `[label](https://...` without closing `)`.
      if (streaming) {
        const partial = /^\[([^\]\n]{1,200})\]\(([^)\n]*)$/.exec(text.slice(i));
        if (partial) {
          out += renderInline(partial[1], false);
          i = len;
          continue;
        }
      }
    }

    // Autolink: <https://...> or <mailto:...>
    if (ch === "<") {
      const close = text.indexOf(">", i + 1);
      if (close !== -1 && close - i <= 512) {
        const inside = text.slice(i + 1, close);
        if (/^https?:\/\/[^\s<>]+$/i.test(inside)) {
          const safe = escapeAttr(inside);
          out += `<a href="${safe}">${escapeHtml(inside)}</a>`;
          i = close + 1;
          continue;
        }
        if (/^mailto:[^\s<>]+$/i.test(inside)) {
          const safe = escapeAttr(inside);
          out += `<a href="${safe}">${escapeHtml(inside.slice(7))}</a>`;
          i = close + 1;
          continue;
        }
      }
      // Raw HTML is always escaped as text.
      out += "&lt;";
      i += 1;
      continue;
    }

    // Bare https:// or http:// URL autolink.
    if (
      (ch === "h" || ch === "H") &&
      (i === 0 || /[\s([{-]/.test(text[i - 1])) &&
      /^https?:\/\//i.test(text.slice(i, i + 8))
    ) {
      const m = /^https?:\/\/[^\s<>"'`]+/i.exec(text.slice(i, i + 512));
      if (m) {
        let url = m[0];
        // Trim trailing sentence punctuation not balanced with parens.
        while (/[.,;:!?]$/.test(url)) url = url.slice(0, -1);
        while (url.endsWith(")") && countChar(url, ")") > countChar(url, "(")) {
          url = url.slice(0, -1);
        }
        if (url.length > 8) {
          const safe = escapeAttr(url);
          out += `<a href="${safe}">${escapeHtml(url)}</a>`;
          i += url.length;
          continue;
        }
      }
    }

    // Bold + Italic: ***text*** or ___text___
    if ((ch === "*" || ch === "_") && text[i + 1] === ch && text[i + 2] === ch) {
      if (ch === "_" && i > 0 && /\w/.test(text[i - 1])) {
        out += ch;
        i += 1;
        continue;
      }
      const marker = ch.repeat(3);
      const close = findClosingDelimiter(text, i + 3, marker, ch === "_");
      if (close !== -1 && close > i + 3) {
        out += `<em><strong>${renderInline(text.slice(i + 3, close), streaming)}</strong></em>`;
        i = close + 3;
        continue;
      }
    }

    // Bold: **text** or __text__
    if ((ch === "*" || ch === "_") && text[i + 1] === ch) {
      if (ch === "_" && i > 0 && /\w/.test(text[i - 1])) {
        out += ch;
        i += 1;
        continue;
      }
      const marker = ch.repeat(2);
      const close = findClosingDelimiter(text, i + 2, marker, ch === "_");
      if (close !== -1 && close > i + 2) {
        out += `<strong>${renderInline(text.slice(i + 2, close), streaming)}</strong>`;
        i = close + 2;
        continue;
      }
    }

    // Strikethrough: ~~text~~
    if (ch === "~" && text[i + 1] === "~") {
      const close = findClosingDelimiter(text, i + 2, "~~", false);
      if (close !== -1 && close > i + 2) {
        out += `<del>${renderInline(text.slice(i + 2, close), streaming)}</del>`;
        i = close + 2;
        continue;
      }
    }

    // Highlight: ==text==
    if (ch === "=" && text[i + 1] === "=") {
      const close = findClosingDelimiter(text, i + 2, "==", false);
      if (close !== -1 && close > i + 2) {
        out += `<mark>${renderInline(text.slice(i + 2, close), streaming)}</mark>`;
        i = close + 2;
        continue;
      }
    }

    // Italic: *text* or _text_
    if (ch === "*" || ch === "_") {
      if (ch === "_" && i > 0 && /\w/.test(text[i - 1])) {
        out += ch;
        i += 1;
        continue;
      }
      if (i + 1 < len && !/\s/.test(text[i + 1])) {
        const close = findClosingSingleDelimiter(text, i + 1, ch);
        if (close !== -1 && close > i + 1) {
          out += `<em>${renderInline(text.slice(i + 1, close), streaming)}</em>`;
          i = close + 1;
          continue;
        }
      }
    }

    if (ch === "&") out += "&amp;";
    else if (ch === ">") out += "&gt;";
    else if (ch === '"') out += "&quot;";
    else out += ch;
    i += 1;
  }

  return out;
}

function countChar(s: string, ch: string): number {
  let n = 0;
  for (let i = 0; i < s.length; i += 1) if (s[i] === ch) n += 1;
  return n;
}

function findClosingBackticks(text: string, start: number, count: number): number {
  let i = start;
  while (i < text.length) {
    if (text[i] === "`") {
      let run = 1;
      while (i + run < text.length && text[i + run] === "`") run += 1;
      if (run === count) return i;
      i += run;
      continue;
    }
    i += 1;
  }
  return -1;
}

function findClosingDelimiter(
  text: string,
  start: number,
  marker: string,
  wordBoundary: boolean,
): number {
  let i = start;
  const maxScan = Math.min(text.length, start + 4096);
  while (i < maxScan) {
    if (text[i] === "\\") {
      i += 2;
      continue;
    }
    if (text[i] === "`") {
      let ticks = 1;
      while (i + ticks < text.length && text[i + ticks] === "`") ticks += 1;
      const close = findClosingBackticks(text, i + ticks, ticks);
      i = close === -1 ? i + ticks : close + ticks;
      continue;
    }
    if (text.startsWith(marker, i)) {
      const prev = text[i - 1];
      const next = text[i + marker.length];
      const boundaryOk = !wordBoundary || !next || !/\w/.test(next);
      if (prev && !/\s/.test(prev) && boundaryOk) return i;
    }
    i += 1;
  }
  return -1;
}

function findClosingSingleDelimiter(text: string, start: number, ch: string): number {
  let i = start;
  const maxScan = Math.min(text.length, start + 2048);
  while (i < maxScan) {
    if (text[i] === "\\") {
      i += 2;
      continue;
    }
    if (text[i] === "`") {
      let ticks = 1;
      while (i + ticks < text.length && text[i + ticks] === "`") ticks += 1;
      const close = findClosingBackticks(text, i + ticks, ticks);
      i = close === -1 ? i + ticks : close + ticks;
      continue;
    }
    if (text[i] === ch) {
      // Skip double markers so `*a **b** c*` finds the outer `*`.
      if (text[i + 1] === ch) {
        i += 2;
        continue;
      }
      const prev = text[i - 1];
      const next = text[i + 1];
      const boundaryOk = ch !== "_" || !next || !/\w/.test(next);
      if (prev && !/\s/.test(prev) && boundaryOk) return i;
    }
    i += 1;
  }
  return -1;
}

function parseLinkOrImage(
  text: string,
  openBracket: number,
): { label: string; url: string; title: string; end: number } | null {
  let depth = 1;
  let i = openBracket + 1;
  const maxLabel = Math.min(text.length, openBracket + 1024);
  while (i < maxLabel && depth > 0) {
    if (text[i] === "\\") {
      i += 2;
      continue;
    }
    if (text[i] === "`") {
      let ticks = 1;
      while (i + ticks < text.length && text[i + ticks] === "`") ticks += 1;
      const close = findClosingBackticks(text, i + ticks, ticks);
      i = close === -1 ? i + ticks : close + ticks;
      continue;
    }
    if (text[i] === "[") depth += 1;
    else if (text[i] === "]") depth -= 1;
    if (depth === 0) break;
    i += 1;
  }
  if (depth !== 0 || text[i + 1] !== "(") return null;

  const label = text.slice(openBracket + 1, i);
  let j = i + 2;
  while (j < text.length && (text[j] === " " || text[j] === "\t")) j += 1;

  // Parse destination (either <...> or balanced parens).
  let url = "";
  const maxUrl = Math.min(text.length, j + 2048);
  if (text[j] === "<") {
    const closeAngle = text.indexOf(">", j + 1);
    if (closeAngle === -1 || closeAngle > maxUrl) return null;
    url = text.slice(j + 1, closeAngle);
    j = closeAngle + 1;
  } else {
    let parenDepth = 0;
    const urlStart = j;
    while (j < maxUrl) {
      const c = text[j];
      if (c === "\\" && j + 1 < text.length) {
        j += 2;
        continue;
      }
      if (c === "(") parenDepth += 1;
      else if (c === ")") {
        if (parenDepth === 0) break;
        parenDepth -= 1;
      } else if (c === " " || c === "\t" || c === "\n") {
        break;
      }
      j += 1;
    }
    url = text.slice(urlStart, j);
  }

  while (j < text.length && (text[j] === " " || text[j] === "\t")) j += 1;

  // Optional title in "..." or '...'
  let title = "";
  if (text[j] === '"' || text[j] === "'") {
    const quote = text[j];
    const titleStart = j + 1;
    j += 1;
    while (j < text.length && text[j] !== quote && text[j] !== "\n") {
      if (text[j] === "\\") j += 2;
      else j += 1;
    }
    if (text[j] !== quote) return null;
    title = text.slice(titleStart, j);
    j += 1;
    while (j < text.length && (text[j] === " " || text[j] === "\t")) j += 1;
  }

  if (text[j] !== ")") return null;
  return { label, url, title, end: j + 1 };
}

// ---------------------------------------------------------------------------
// Block parser
// ---------------------------------------------------------------------------

interface ParseContext {
  headingSlugs: Map<string, number>;
  streaming: boolean;
  depth: number;
}

function isHorizontalRule(line: string): boolean {
  const trimmed = line.trim();
  if (trimmed.length < 3) return false;
  return /^(\*\s*){3,}$/.test(trimmed) || /^(-\s*){3,}$/.test(trimmed) || /^(_\s*){3,}$/.test(trimmed);
}

function parseFenceStart(line: string): { char: string; len: number; lang: string } | null {
  const m = /^\s{0,3}(`{3,}|~{3,})([^\n]*)$/.exec(line);
  if (!m) return null;
  const fence = m[1];
  const info = m[2].trim();
  if (fence[0] === "`" && info.includes("`")) return null;
  const lang = info.split(/\s+/)[0] ?? "";
  return { char: fence[0], len: fence.length, lang };
}

function parseTableAlignments(line: string): Alignment[] | null {
  const trimmed = line.trim();
  if (!trimmed.includes("|") && !trimmed.includes("-")) return null;
  const cells = splitTableRow(trimmed);
  if (cells.length === 0) return null;
  const alignments: Alignment[] = [];
  for (const cell of cells) {
    const c = cell.trim();
    if (!/^:?-{1,}:?$/.test(c)) return null;
    const left = c.startsWith(":");
    const right = c.endsWith(":");
    if (left && right) alignments.push("center");
    else if (right) alignments.push("right");
    else if (left) alignments.push("left");
    else alignments.push(null);
  }
  return alignments;
}

function splitTableRow(line: string): string[] {
  let trimmed = line.trim();
  if (trimmed.startsWith("|")) trimmed = trimmed.slice(1);
  if (trimmed.endsWith("|") && !trimmed.endsWith("\\|")) trimmed = trimmed.slice(0, -1);
  const cells: string[] = [];
  let current = "";
  let inCode = false;
  for (let i = 0; i < trimmed.length; i += 1) {
    const ch = trimmed[i];
    if (ch === "\\" && !inCode && i + 1 < trimmed.length && trimmed[i + 1] === "|") {
      current += "|";
      i += 1;
      continue;
    }
    if (ch === "`") {
      inCode = !inCode;
      current += ch;
      continue;
    }
    if (ch === "|" && !inCode) {
      cells.push(current.trim());
      current = "";
      continue;
    }
    current += ch;
  }
  cells.push(current.trim());
  return cells;
}

function isTableStart(lines: string[], idx: number): Alignment[] | null {
  if (idx + 1 >= lines.length) return null;
  const header = lines[idx];
  const delim = lines[idx + 1];
  if (!header.includes("|")) return null;
  const alignments = parseTableAlignments(delim);
  if (!alignments) return null;
  const headerCells = splitTableRow(header);
  if (headerCells.length !== alignments.length) return null;
  return alignments;
}

interface ListMarker {
  ordered: boolean;
  start: number;
  indent: number;
  contentIndent: number;
  content: string;
}

function parseListMarker(line: string): ListMarker | null {
  const ul = /^(\s*)([-*+])(?:\s+(.*)|$)/.exec(line);
  if (ul) {
    const indent = ul[1].length;
    const content = ul[3] ?? "";
    const contentIndent = indent + 2;
    return { ordered: false, start: 1, indent, contentIndent, content };
  }
  const ol = /^(\s*)(\d{1,9})([.)])(?:\s+(.*)|$)/.exec(line);
  if (ol) {
    const indent = ol[1].length;
    const start = Number.parseInt(ol[2], 10);
    const content = ol[4] ?? "";
    const contentIndent = indent + ol[2].length + 2;
    return { ordered: true, start, indent, contentIndent, content };
  }
  return null;
}

function isBlockStart(lines: string[], idx: number): boolean {
  const line = lines[idx];
  if (!line.trim()) return true;
  if (/^\s{0,3}#{1,6}(?:\s|$)/.test(line)) return true;
  if (parseFenceStart(line)) return true;
  if (/^\s{0,3}>/.test(line)) return true;
  if (isHorizontalRule(line)) return true;
  if (parseListMarker(line)) return true;
  if (isTableStart(lines, idx)) return true;
  return false;
}

function renderBlocks(lines: string[], ctx: ParseContext): string {
  if (ctx.depth > MAX_NESTING_DEPTH) {
    return `<p>${escapeHtml(lines.join("\n"))}</p>\n`;
  }

  const parts: string[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Skip blank lines.
    if (!line.trim()) {
      i += 1;
      continue;
    }

    // Fenced code block.
    const fence = parseFenceStart(line);
    if (fence) {
      const codeLines: string[] = [];
      i += 1;
      const closeRe = new RegExp(`^\\s{0,3}${fence.char}{${fence.len},}\\s*$`);
      while (i < lines.length && !closeRe.test(lines[i])) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1; // consume closing fence
      const codeText = codeLines.length > 0 ? `${codeLines.join("\n")}\n` : "";
      const safeLang = fence.lang.replace(/[^a-zA-Z0-9+#._-]/g, "");
      const langAttr = safeLang ? ` class="language-${escapeAttr(safeLang)}"` : "";
      parts.push(`<pre><code${langAttr}>${escapeHtml(codeText)}</code></pre>`);
      continue;
    }

    // ATX heading.
    const heading = /^\s{0,3}(#{1,6})(?:\s+(.*?))?\s*#*\s*$/.exec(line);
    if (heading) {
      const level = heading[1].length;
      const rawTitle = (heading[2] ?? "").replace(/\s+#+\s*$/, "").trim();
      const id = slugifyHeading(rawTitle, ctx.headingSlugs);
      const inner = renderInline(rawTitle, ctx.streaming);
      parts.push(
        `<h${level} id="${escapeAttr(id)}">${inner}<a class="anchor" href="#${escapeAttr(id)}" aria-label="Link to this section">#</a></h${level}>`,
      );
      i += 1;
      continue;
    }

    // Horizontal rule.
    if (isHorizontalRule(line)) {
      parts.push("<hr />");
      i += 1;
      continue;
    }

    // Blockquote or callout.
    if (/^\s{0,3}>/.test(line)) {
      const quoteLines: string[] = [];
      while (i < lines.length && (/^\s{0,3}>/.test(lines[i]) || (lines[i].trim() && quoteLines.length > 0 && !isBlockStart(lines, i)))) {
        quoteLines.push(lines[i].replace(/^\s{0,3}>\s?/, ""));
        i += 1;
      }
      const calloutMatch = /^\[!([A-Za-z]+)\][+-]?(?:\s+(.*))?$/.exec(quoteLines[0]?.trim() ?? "");
      if (calloutMatch) {
        const type = calloutMatch[1].toLowerCase();
        const customTitle = (calloutMatch[2] ?? "").trim();
        const titleText = customTitle || CALLOUT_LABELS[type] || type.charAt(0).toUpperCase() + type.slice(1);
        const bodyHtml = renderBlocks(quoteLines.slice(1), { ...ctx, depth: ctx.depth + 1 });
        parts.push(
          `<div class="callout" data-callout="${escapeAttr(type)}" data-callout-type="${escapeAttr(type)}">\n` +
            `<div class="callout-title"><span class="callout-title-inner">${renderInline(titleText, ctx.streaming)}</span></div>\n` +
            `<div class="callout-content">\n${bodyHtml}</div>\n</div>`,
        );
      } else {
        const inner = renderBlocks(quoteLines, { ...ctx, depth: ctx.depth + 1 });
        parts.push(`<blockquote>\n${inner}</blockquote>`);
      }
      continue;
    }

    // GFM Table.
    const alignments = isTableStart(lines, i);
    if (alignments) {
      const headerCells = splitTableRow(lines[i]);
      i += 2;
      const bodyRows: string[][] = [];
      while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
        if (isHorizontalRule(lines[i]) || parseFenceStart(lines[i])) break;
        bodyRows.push(splitTableRow(lines[i]));
        i += 1;
      }
      const alignAttr = (col: number): string => {
        const align = alignments[col];
        return align ? ` style="text-align: ${align}"` : "";
      };
      const thead =
        `<thead><tr>` +
        headerCells.map((cell, col) => `<th${alignAttr(col)}>${renderInline(cell, ctx.streaming)}</th>`).join("") +
        `</tr></thead>`;
      const tbodyRows = bodyRows
        .map(
          (row) =>
            `<tr>` +
            alignments
              .map((_, col) => `<td${alignAttr(col)}>${renderInline(row[col] ?? "", ctx.streaming)}</td>`)
              .join("") +
            `</tr>`,
        )
        .join("\n");
      parts.push(`<table>${thead}<tbody>\n${tbodyRows}\n</tbody></table>`);
      continue;
    }

    // Unordered or ordered list.
    const firstList = parseListMarker(line);
    if (firstList && firstList.indent <= 3) {
      const { html, nextIndex } = parseList(lines, i, firstList.ordered, firstList.indent, ctx);
      parts.push(html);
      i = nextIndex;
      continue;
    }

    // Indented code block (4 spaces or 1 tab).
    if (/^(?: {4}|\t)/.test(line)) {
      const codeLines: string[] = [];
      while (i < lines.length && (/^(?: {4}|\t)/.test(lines[i]) || !lines[i].trim())) {
        codeLines.push(lines[i].replace(/^(?: {4}|\t)/, ""));
        i += 1;
      }
      while (codeLines.length > 0 && !codeLines[codeLines.length - 1].trim()) {
        codeLines.pop();
      }
      parts.push(`<pre><code>${escapeHtml(`${codeLines.join("\n")}\n`)}</code></pre>`);
      continue;
    }

    // Paragraph (consume until blank line or next block start).
    const paraLines: string[] = [line];
    i += 1;
    while (i < lines.length && !isBlockStart(lines, i)) {
      paraLines.push(lines[i]);
      i += 1;
    }
    const paraText = paraLines.join("\n");
    parts.push(`<p>${renderInline(paraText, ctx.streaming)}</p>`);
  }

  return parts.length > 0 ? `${parts.join("\n")}\n` : "";
}

function parseList(
  lines: string[],
  startIdx: number,
  ordered: boolean,
  baseIndent: number,
  ctx: ParseContext,
): { html: string; nextIndex: number } {
  const firstMarker = parseListMarker(lines[startIdx])!;
  const startNum = firstMarker.start;
  const items: string[] = [];
  let i = startIdx;

  while (i < lines.length) {
    const marker = parseListMarker(lines[i]);
    if (!marker || marker.ordered !== ordered || marker.indent !== baseIndent) {
      break;
    }

    const itemLines: string[] = [marker.content];
    const minChildIndent = Math.max(baseIndent + 2, marker.contentIndent);
    i += 1;

    while (i < lines.length) {
      const next = lines[i];
      if (!next.trim()) {
        // Peek ahead: if next non-blank line belongs to this list item (indented), keep blank line.
        let peek = i + 1;
        while (peek < lines.length && !lines[peek].trim()) peek += 1;
        if (peek < lines.length) {
          const nextIndent = leadingSpaces(lines[peek]);
          if (nextIndent >= minChildIndent) {
            itemLines.push("");
            i += 1;
            continue;
          }
          // Another sibling list item after a blank line (loose list).
          const nextMarker = parseListMarker(lines[peek]);
          if (nextMarker && nextMarker.ordered === ordered && nextMarker.indent === baseIndent) {
            i = peek;
            break;
          }
        }
        break;
      }

      const nextIndent = leadingSpaces(next);
      if (nextIndent > baseIndent) {
        // Dedent by min(nextIndent, minChildIndent) so nested lists/quotes parse cleanly.
        const strip = Math.min(nextIndent, minChildIndent);
        itemLines.push(next.slice(strip));
        i += 1;
        continue;
      }

      const sibling = parseListMarker(next);
      if (sibling && sibling.ordered === ordered && sibling.indent === baseIndent) {
        break;
      }

      // Lazy continuation line if not starting another block.
      if (!isBlockStart(lines, i)) {
        itemLines.push(next.trim());
        i += 1;
        continue;
      }

      break;
    }

    // Check GFM task list item: `[ ] ` or `[x] ` or `[X] `.
    let checkboxPrefix = "";
    const firstItemLine = itemLines[0] ?? "";
    const taskMatch = /^\[([ xX])\](?:\s+(.*)|$)/.exec(firstItemLine);
    if (!ordered && taskMatch) {
      const checked = taskMatch[1].toLowerCase() === "x";
      checkboxPrefix = checked
        ? `<input disabled="" type="checkbox" checked=""/>\n`
        : `<input disabled="" type="checkbox"/>\n`;
      itemLines[0] = taskMatch[2] ?? "";
    }

    const hasNestedBlocks =
      itemLines.length > 1 &&
      itemLines.slice(1).some((l) => !l.trim() || /^\s*(?:[-*+]|\d+[.)]|>|```|~~~|\|)/.test(l));

    if (!hasNestedBlocks) {
      const inline = renderInline(itemLines.join("\n").trim(), ctx.streaming);
      items.push(`<li>${checkboxPrefix}${inline}</li>`);
    } else {
      const firstLineHtml = itemLines[0].trim() ? `${renderInline(itemLines[0].trim(), ctx.streaming)}\n` : "";
      const restHtml = renderBlocks(itemLines.slice(1), { ...ctx, depth: ctx.depth + 1 });
      items.push(`<li>${checkboxPrefix}${firstLineHtml}${restHtml}</li>`);
    }
  }

  const tag = ordered ? "ol" : "ul";
  const startAttr = ordered && startNum !== 1 ? ` start="${startNum}"` : "";
  return {
    html: `<${tag}${startAttr}>\n${items.join("\n")}\n</${tag}>`,
    nextIndex: i,
  };
}

function leadingSpaces(line: string): number {
  let n = 0;
  while (n < line.length && line[n] === " ") n += 1;
  return n;
}

// ---------------------------------------------------------------------------
// Allowlist HTML Sanitizer (works identically in Browser and Node/Vitest)
// ---------------------------------------------------------------------------

const TAG_TOKEN_RE = /<!--[\s\S]*?-->|<\/?([a-zA-Z][a-zA-Z0-9-]*)(\s[^<>]*?)?\/?>/g;
const ATTR_RE = /([a-zA-Z_:][a-zA-Z0-9_.:-]*)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?/g;

function decodeHtmlEntities(value: string): string {
  return value.replace(/&(#x[0-9a-fA-F]+|#\d+|amp|lt|gt|quot|apos|#39);/g, (full, entity: string) => {
    switch (entity) {
      case "amp":
        return "&";
      case "lt":
        return "<";
      case "gt":
        return ">";
      case "quot":
        return '"';
      case "apos":
      case "#39":
        return "'";
      default: {
        const codePoint = entity.startsWith("#x") || entity.startsWith("#X")
          ? Number.parseInt(entity.slice(2), 16)
          : Number.parseInt(entity.slice(1), 10);
        if (Number.isFinite(codePoint) && codePoint > 0 && codePoint <= 0x10ffff) {
          return String.fromCodePoint(codePoint);
        }
        return full;
      }
    }
  });
}

/**
 * Strips any tag or attribute not on the Markdown allowlist, blocks unsafe URL
 * schemes, and removes event handlers (`on*`) and dangerous elements.
 */
export function sanitizeMarkdownHtml(html: string): string {
  if (!html) return "";

  // First remove any dangerous container blocks (`<script>`, `<style>`, `<iframe>`, etc.) with their bodies.
  const strippedContainers = html.replace(
    /<(script|style|iframe|object|embed|form|template|svg|math)\b[^>]*>[\s\S]*?<\/\1>/gi,
    "",
  );

  return strippedContainers.replace(TAG_TOKEN_RE, (full, rawTag: string | undefined, rawAttrs: string | undefined) => {
    if (!rawTag) return ""; // Strip HTML comments.
    const tag = rawTag.toLowerCase();
    if (!ALLOWED_TAGS.has(tag)) return "";

    const isClosing = full.startsWith("</");
    if (isClosing) {
      return VOID_TAGS.has(tag) ? "" : `</${tag}>`;
    }

    const allowedForTag = TAG_ALLOWED_ATTRS[tag];
    const cleanAttrs: string[] = [];

    if (rawAttrs) {
      ATTR_RE.lastIndex = 0;
      let match: RegExpExecArray | null;
      while ((match = ATTR_RE.exec(rawAttrs)) !== null) {
        const name = match[1].toLowerCase();
        if (name.startsWith("on")) continue;
        if (!GLOBAL_ALLOWED_ATTRS.has(name) && !allowedForTag?.has(name)) continue;

        const value = decodeHtmlEntities(match[2] ?? match[3] ?? match[4] ?? "");
        if (name === "href") {
          cleanAttrs.push(`href="${escapeAttr(sanitizeLinkUrl(value))}"`);
        } else if (name === "src") {
          const { src } = classifyImageUrl(value);
          cleanAttrs.push(`src="${escapeAttr(src)}"`);
        } else if (name === "data-withheld-src") {
          if (/^https:\/\//i.test(value.trim())) {
            cleanAttrs.push(`data-withheld-src="${escapeAttr(value.trim())}"`);
          }
        } else if (name === "style") {
          const alignMatch = /^\s*text-align\s*:\s*(left|center|right)\s*;?\s*$/i.exec(value);
          if (alignMatch) {
            cleanAttrs.push(`style="text-align: ${alignMatch[1].toLowerCase()}"`);
          }
        } else if (name === "type" && tag === "input") {
          if (value.toLowerCase() === "checkbox") cleanAttrs.push(`type="checkbox"`);
        } else if ((name === "disabled" || name === "checked") && tag === "input") {
          cleanAttrs.push(`${name}=""`);
        } else if (name === "start" && tag === "ol") {
          if (/^\d+$/.test(value)) cleanAttrs.push(`start="${value}"`);
        } else {
          cleanAttrs.push(`${name}="${escapeAttr(value)}"`);
        }
      }
    }

    const attrStr = cleanAttrs.length > 0 ? ` ${cleanAttrs.join(" ")}` : "";
    if (VOID_TAGS.has(tag)) {
      return `<${tag}${attrStr}/>`;
    }
    return `<${tag}${attrStr}>`;
  });
}

/**
 * Synchronously renders Markdown to allowlist-sanitized HTML suitable for
 * insertion via `MarkdownContent.svelte`.
 */
export function renderClientMarkdown(
  source: string,
  options: ClientMarkdownOptions = {},
): string {
  if (!source) return "";
  const streaming = options.streaming === true;
  const normalized = capSource(source).replace(/\r\n?/g, "\n").replace(/\0/g, "");
  const prepared = streaming ? prepareStreamingSource(normalized) : normalized;
  const rawHtml = renderBlocks(prepared.split("\n"), {
    headingSlugs: new Map(),
    streaming,
    depth: 0,
  });
  return sanitizeMarkdownHtml(rawHtml);
}
