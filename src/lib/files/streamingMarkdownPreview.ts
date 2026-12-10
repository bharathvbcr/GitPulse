/**
 * Lightweight, fail-closed client-side Markdown previewer for active streaming
 * assistant replies (`preset="mavi-stream"` with `streaming={true}`).
 *
 * Why this exists:
 *  - During streaming, tokens arrive every animation frame. Calling
 *    `cmd_markdown_render` over Tauri IPC on every delta causes visible lag
 *    and re-parses the entire message repeatedly.
 *  - This previewer splits completed Markdown blocks from the active trailing
 *    line (or an unclosed fenced code block), escapes all raw HTML before
 *    formatting so partial or hostile tags never parse as DOM nodes, and
 *    emits sanitized HTML that still passes through `MarkdownContent.svelte`
 *    (so link interception and ID namespacing remain active).
 *  - When streaming completes, `MarkdownSurface` hands off once to canonical
 *    Rust MarkDev (`renderMarkDevMarkdown`).
 */

export interface StreamingSplit {
  /** Completed Markdown blocks before the active trailing line or open fence. */
  settled: string;
  /** The active trailing line being streamed (empty when inside an open fence or after a blank line). */
  trailing: string;
  /** True when the stream currently ends inside an unclosed fenced code block. */
  inOpenFence: boolean;
  /** Validated language tag of the unclosed fence, if any. */
  openFenceLang: string;
  /** Raw code lines inside the unclosed fence. */
  openFenceBody: string;
}

const SAFE_LANG = /^[\w+#.-]{1,32}$/;
const SCHEME = /^[A-Za-z][A-Za-z0-9+.-]*:/;
const ALLOWED_LINK_SCHEME = /^(?:https?:|mailto:)/i;

/** Escapes HTML special characters so raw or partial tags never parse as markup. */
export function escapeHtml(input: string): string {
  return input
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

/**
 * Validates a Markdown link destination for safe preview rendering.
 * Disallowed schemes (`javascript:`, `data:`, `vbscript:`, control chars, etc.)
 * collapse to `#`, which `MarkdownContent` refuses on click.
 */
function sanitizeHref(rawHref: string): string {
  const trimmed = rawHref.trim();
  if (!trimmed || /[\u0000-\u001f\u007f]/.test(trimmed)) return "#";
  if (trimmed.startsWith("#")) return trimmed;
  if (ALLOWED_LINK_SCHEME.test(trimmed)) return trimmed;
  if (SCHEME.test(trimmed) || trimmed.startsWith("//") || trimmed.startsWith("\\")) {
    return "#";
  }
  return trimmed;
}

function parseFenceOpen(line: string): { char: "`" | "~"; count: number; lang: string } | null {
  const match = /^[ \t]{0,3}(`{3,}|~{3,})([^\n]*)$/.exec(line);
  if (!match) return null;
  const marker = match[1];
  const char = marker[0] as "`" | "~";
  const rest = match[2].trim();
  // Backtick fences cannot contain backticks in their info string (CommonMark).
  if (char === "`" && rest.includes("`")) return null;
  const firstToken = rest.split(/\s+/)[0] ?? "";
  const lang = SAFE_LANG.test(firstToken) ? firstToken : "";
  return { char, count: marker.length, lang };
}

function isFenceClose(line: string, char: "`" | "~", minCount: number): boolean {
  const match = /^[ \t]{0,3}(`{3,}|~{3,})[ \t]*$/.exec(line);
  if (!match) return false;
  return match[1][0] === char && match[1].length >= minCount;
}

/**
 * Splits a streaming Markdown buffer into completed blocks and the active
 * trailing line (or an open fenced code block).
 */
export function splitStreamingMarkdown(source: string): StreamingSplit {
  if (!source) {
    return { settled: "", trailing: "", inOpenFence: false, openFenceLang: "", openFenceBody: "" };
  }

  const normalized = source.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");

  let openFence: { char: "`" | "~"; count: number; lang: string; startLine: number } | null = null;
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (!openFence) {
      const opened = parseFenceOpen(line);
      if (opened) {
        openFence = { ...opened, startLine: i };
      }
    } else if (isFenceClose(line, openFence.char, openFence.count)) {
      openFence = null;
    }
  }

  if (openFence) {
    const settled = lines.slice(0, openFence.startLine).join("\n");
    const openFenceBody = lines.slice(openFence.startLine + 1).join("\n");
    return {
      settled,
      trailing: "",
      inOpenFence: true,
      openFenceLang: openFence.lang,
      openFenceBody,
    };
  }

  // If the buffer ends with a newline, all lines so far are complete.
  if (normalized.endsWith("\n")) {
    return {
      settled: normalized,
      trailing: "",
      inOpenFence: false,
      openFenceLang: "",
      openFenceBody: "",
    };
  }

  const lastNewline = normalized.lastIndexOf("\n");
  if (lastNewline < 0) {
    return {
      settled: "",
      trailing: normalized,
      inOpenFence: false,
      openFenceLang: "",
      openFenceBody: "",
    };
  }

  return {
    settled: normalized.slice(0, lastNewline + 1),
    trailing: normalized.slice(lastNewline + 1),
    inOpenFence: false,
    openFenceLang: "",
    openFenceBody: "",
  };
}

/**
 * Formats closed inline Markdown spans (`code`, `**bold**`, `*italic*`,
 * `~~strike~~`, and `[label](url)`) on already-plain text. Unclosed delimiters
 * remain literal escaped text so partial streaming tokens never flicker.
 */
function renderInline(raw: string): string {
  // Split around closed inline code spans first so delimiters inside `code`
  // are never interpreted as emphasis or links.
  const codePlaceholders: string[] = [];
  const withCodeTokens = raw.replace(/`([^`\n]{1,300})`/g, (_m, code: string) => {
    const idx = codePlaceholders.length;
    codePlaceholders.push(`<code>${escapeHtml(code)}</code>`);
    return `\u0000CODE${idx}\u0000`;
  });

  // Escape all remaining text BEFORE emitting any HTML tags.
  let out = escapeHtml(withCodeTokens);

  // Links: [label](url) with bounded lengths to avoid quadratic backtracking.
  out = out.replace(/\[([^\]\n]{1,200})\]\(([^)\n]{1,500})\)/g, (_m, label: string, url: string) => {
    // Unescape only `&amp;` in raw URL before checking scheme, then re-escape.
    const rawUrl = url.replace(/&amp;/g, "&");
    const safeUrl = escapeHtml(sanitizeHref(rawUrl));
    return `<a href="${safeUrl}">${label}</a>`;
  });

  // Bold (**text** or __text__)
  out = out.replace(/\*\*([^\s*](?:[^*\n]{0,300}[^\s*])?)\*\*/g, "<strong>$1</strong>");
  out = out.replace(/__([^\s_](?:[^_\n]{0,300}[^\s_])?)__/g, "<strong>$1</strong>");

  // Strikethrough (~~text~~)
  out = out.replace(/~~([^\s~](?:[^~\n]{0,300}[^\s~])?)~~/g, "<del>$1</del>");

  // Italic (*text*)
  out = out.replace(/\*([^\s*](?:[^*\n]{0,300}[^\s*])?)\*/g, "<em>$1</em>");

  // Restore inline code spans.
  out = out.replace(/\u0000CODE(\d+)\u0000/g, (_m, index: string) => codePlaceholders[Number(index)] ?? "");
  return out;
}

function isTableSeparator(line: string): boolean {
  return /^\s*\|?(?:\s*:?-{3,}:?\s*\|)+\s*:?-{3,}:?\s*\|?\s*$/.test(line);
}

function splitTableCells(line: string): string[] {
  const trimmed = line.trim().replace(/^\|/, "").replace(/\|$/, "");
  return trimmed.split("|").map((cell) => cell.trim());
}

function isBlockStart(line: string): boolean {
  return (
    /^\s*$/.test(line) ||
    parseFenceOpen(line) !== null ||
    /^[ \t]{0,3}#{1,6}\s+/.test(line) ||
    /^[ \t]{0,3}(?:[-*_])(?:\s*\1){2,}\s*$/.test(line) ||
    /^[ \t]{0,3}>\s?/.test(line) ||
    /^[ \t]{0,3}[-*+]\s+/.test(line) ||
    /^[ \t]{0,3}\d+\.\s+/.test(line)
  );
}

function renderBlocks(markdown: string): string {
  if (!markdown.trim()) return "";
  const lines = markdown.split("\n");
  const html: string[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];

    // Blank line
    if (/^\s*$/.test(line)) {
      i++;
      continue;
    }

    // Fenced code block
    const fence = parseFenceOpen(line);
    if (fence) {
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !isFenceClose(lines[i], fence.char, fence.count)) {
        codeLines.push(lines[i]);
        i++;
      }
      if (i < lines.length) i++; // consume closing fence
      const langClass = fence.lang ? ` class="language-${escapeHtml(fence.lang)}"` : "";
      html.push(`<pre><code${langClass}>${escapeHtml(codeLines.join("\n"))}</code></pre>`);
      continue;
    }

    // ATX heading (# .. ######)
    const headingMatch = /^[ \t]{0,3}(#{1,6})\s+(.+?)\s*#*\s*$/.exec(line);
    if (headingMatch) {
      const level = headingMatch[1].length;
      html.push(`<h${level}>${renderInline(headingMatch[2])}</h${level}>`);
      i++;
      continue;
    }

    // Horizontal rule
    if (/^[ \t]{0,3}([-*_])(?:\s*\1){2,}\s*$/.test(line)) {
      html.push("<hr>");
      i++;
      continue;
    }

    // Blockquote
    if (/^[ \t]{0,3}>\s?/.test(line)) {
      const quoteLines: string[] = [];
      while (i < lines.length && /^[ \t]{0,3}>\s?/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^[ \t]{0,3}>\s?/, ""));
        i++;
      }
      html.push(`<blockquote>${renderBlocks(quoteLines.join("\n"))}</blockquote>`);
      continue;
    }

    // GFM pipe table
    if (line.includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1])) {
      const headers = splitTableCells(line);
      i += 2; // consume header + separator
      const bodyRows: string[][] = [];
      while (i < lines.length && lines[i].includes("|") && !/^\s*$/.test(lines[i])) {
        bodyRows.push(splitTableCells(lines[i]));
        i++;
      }
      const thead = `<thead><tr>${headers.map((cell) => `<th>${renderInline(cell)}</th>`).join("")}</tr></thead>`;
      const tbody =
        bodyRows.length > 0
          ? `<tbody>${bodyRows
              .map(
                (row) =>
                  `<tr>${headers.map((_, col) => `<td>${renderInline(row[col] ?? "")}</td>`).join("")}</tr>`,
              )
              .join("")}</tbody>`
          : "";
      html.push(`<table>${thead}${tbody}</table>`);
      continue;
    }

    // Unordered list
    if (/^[ \t]{0,3}[-*+]\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^[ \t]{0,3}[-*+]\s+/.test(lines[i])) {
        items.push(`<li>${renderInline(lines[i].replace(/^[ \t]{0,3}[-*+]\s+/, ""))}</li>`);
        i++;
      }
      html.push(`<ul>${items.join("")}</ul>`);
      continue;
    }

    // Ordered list
    if (/^[ \t]{0,3}\d+\.\s+/.test(line)) {
      const items: string[] = [];
      while (i < lines.length && /^[ \t]{0,3}\d+\.\s+/.test(lines[i])) {
        items.push(`<li>${renderInline(lines[i].replace(/^[ \t]{0,3}\d+\.\s+/, ""))}</li>`);
        i++;
      }
      html.push(`<ol>${items.join("")}</ol>`);
      continue;
    }

    // Paragraph: collect contiguous non-block lines
    const paraLines: string[] = [line];
    i++;
    while (i < lines.length && !isBlockStart(lines[i])) {
      if (lines[i].includes("|") && i + 1 < lines.length && isTableSeparator(lines[i + 1])) break;
      paraLines.push(lines[i]);
      i++;
    }
    html.push(`<p>${paraLines.map((part) => renderInline(part)).join("<br>")}</p>`);
  }

  return html.join("\n");
}

const STREAM_CURSOR_HTML = '<span class="gp-md-stream-cursor" aria-hidden="true"></span>';

/**
 * Renders an actively streaming Markdown string into sanitized preview HTML
 * suitable for immediate display inside `MarkdownContent.svelte`.
 */
export function renderStreamingMarkdownPreview(source: string): string {
  if (!source) return "";
  const split = splitStreamingMarkdown(source);
  const parts: string[] = [];

  if (split.settled.trim()) {
    parts.push(renderBlocks(split.settled));
  }

  if (split.inOpenFence) {
    const langClass = split.openFenceLang ? ` class="language-${escapeHtml(split.openFenceLang)}"` : "";
    parts.push(`<pre><code${langClass}>${escapeHtml(split.openFenceBody)}</code></pre>`);
  } else if (split.trailing.trim()) {
    // Render active trailing line conservatively (only closed inline spans)
    // followed by the subtle streaming cursor.
    const headingMatch = /^[ \t]{0,3}(#{1,6})\s+(.+)$/.exec(split.trailing);
    if (headingMatch) {
      const level = headingMatch[1].length;
      parts.push(`<h${level}>${renderInline(headingMatch[2])}${STREAM_CURSOR_HTML}</h${level}>`);
    } else if (/^[ \t]{0,3}[-*+]\s+/.test(split.trailing)) {
      const itemText = split.trailing.replace(/^[ \t]{0,3}[-*+]\s+/, "");
      parts.push(`<ul><li>${renderInline(itemText)}${STREAM_CURSOR_HTML}</li></ul>`);
    } else if (/^[ \t]{0,3}\d+\.\s+/.test(split.trailing)) {
      const itemText = split.trailing.replace(/^[ \t]{0,3}\d+\.\s+/, "");
      parts.push(`<ol><li>${renderInline(itemText)}${STREAM_CURSOR_HTML}</li></ol>`);
    } else {
      parts.push(`<p>${renderInline(split.trailing)}${STREAM_CURSOR_HTML}</p>`);
    }
  }

  return parts.join("\n");
}
