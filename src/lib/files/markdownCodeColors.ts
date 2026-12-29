// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Syntax colours for the code blocks of a rendered note, when the reader
 * turned them on (`markdownCodeColors`). The renderer emits a fence as plain
 * text; this wraps parts of that text in coloured spans after it is on the
 * page. It never parses HTML and never changes the text, so what Copy and a
 * selection read stays the author's code.
 */
import { exceedsUtf8Bytes, tokensFromSpans, type TreeSitterSpan } from "../diff/highlight";
import { syntaxHighlight } from "../syntax/client";
import { tokenClass, type SyntaxToken } from "./syntaxHighlight";

/** Most code blocks coloured in one document; later ones stay plain. */
export const MAX_COLOURED_BLOCKS = 64;
/** Largest block coloured. Past it the spans cost more to lay out than they help. */
export const MAX_COLOURED_BLOCK_BYTES = 64 * 1024;

/** Fence languages with nothing to colour. */
const PLAIN_LANGUAGES: ReadonlySet<string> = new Set(["math", "text", "plaintext", "plain", "txt", "none"]);

export type Highlight = (language: string, code: string) => Promise<TreeSitterSpan[]>;

const TEXT_NODE = 3;

function textNodesUnder(root: Node, out: Text[] = []): Text[] {
  for (const child of Array.from(root.childNodes)) {
    if (child.nodeType === TEXT_NODE) out.push(child as Text);
    else textNodesUnder(child, out);
  }
  return out;
}

/**
 * Wraps the coloured tokens of `code` in spans, one text node at a time, so an
 * element already in there (a find hit) keeps its place. `tokens` cover the
 * element's text exactly.
 */
function wrapTokens(code: Element, tokens: readonly SyntaxToken[]): HTMLElement[] {
  const wrapped: HTMLElement[] = [];
  const doc = code.ownerDocument;
  let index = 0;
  /** How much of `tokens[index]` is already on the page. */
  let used = 0;
  for (const node of textNodesUnder(code)) {
    const text = node.data;
    const pieces: Node[] = [];
    let at = 0;
    while (at < text.length && index < tokens.length) {
      const token = tokens[index];
      const take = Math.min(token.text.length - used, text.length - at);
      const piece = doc.createTextNode(text.slice(at, at + take));
      if (token.type === "text") pieces.push(piece);
      else {
        const span = doc.createElement("span");
        span.className = tokenClass(token.type);
        span.append(piece);
        wrapped.push(span);
        pieces.push(span);
      }
      at += take;
      used += take;
      if (used === token.text.length) {
        index += 1;
        used = 0;
      }
    }
    node.replaceWith(...pieces);
  }
  return wrapped;
}

function unwrap(code: Element, wrapped: readonly HTMLElement[]): void {
  for (const span of wrapped) span.replaceWith(...Array.from(span.childNodes));
  code.normalize();
}

/**
 * Colours the fenced code under `container`, one block at a time, and returns
 * what puts it back. A block the highlighter does not know, refuses or fails on
 * stays plain; so does one that arrives after the returned function ran.
 */
export function colourCodeBlocks(container: ParentNode, highlight: Highlight = syntaxHighlight): () => void {
  let stopped = false;
  const done: { code: Element; wrapped: HTMLElement[] }[] = [];

  async function run(): Promise<void> {
    let asked = 0;
    for (const frame of Array.from(container.querySelectorAll(".gp-md-code[data-language]"))) {
      if (stopped || asked >= MAX_COLOURED_BLOCKS) return;
      const language = (frame.getAttribute("data-language") ?? "").trim().toLowerCase();
      const code = frame.querySelector("pre > code");
      const text = code?.textContent ?? "";
      if (!code || !text || !language || PLAIN_LANGUAGES.has(language)) continue;
      if (exceedsUtf8Bytes(text, MAX_COLOURED_BLOCK_BYTES)) continue;
      asked += 1;
      let spans: TreeSitterSpan[];
      try {
        spans = await highlight(language, text);
      } catch {
        // Plain code is the answer for a language nothing here colours.
        continue;
      }
      if (stopped) return;
      if (spans.length === 0 || code.textContent !== text) continue;
      done.push({ code, wrapped: wrapTokens(code, tokensFromSpans(text, spans)) });
    }
  }
  void run();

  return () => {
    stopped = true;
    for (const { code, wrapped } of done) unwrap(code, wrapped);
    done.length = 0;
  };
}
