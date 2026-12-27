// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import {
  createCarryIndex,
  tokenizeLineWithCarry,
  type SupportedLanguage,
  type SyntaxToken,
} from "../syntaxHighlight";
import type { NotebookOutput } from "./types";

/** Above this a cell's source is shown without colours. */
export const MAX_HIGHLIGHT_CELL_LINES = 2_000;
/** Cells drawn at first and per "Show more": their heights vary, so they are not virtualized. */
export const CELL_PAGE = 100;

const LANGUAGES: Readonly<Record<string, SupportedLanguage>> = {
  python: "python",
  python3: "python",
  ipython: "python",
  javascript: "javascript",
  typescript: "typescript",
  rust: "rust",
  go: "go",
  bash: "shell",
  sh: "shell",
  shell: "shell",
  c: "c",
  "c++": "cpp",
  cpp: "cpp",
  sql: "sql",
};

export function notebookLanguage(name: string): SupportedLanguage {
  const key = name.trim().toLowerCase();
  return Object.prototype.hasOwnProperty.call(LANGUAGES, key) ? LANGUAGES[key] : "plaintext";
}

export function highlightCell(source: string, language: SupportedLanguage): SyntaxToken[][] {
  const lines = source.split("\n");
  if (language === "plaintext" || lines.length > MAX_HIGHLIGHT_CELL_LINES) {
    return lines.map((text) => [{ text, type: "text" }]);
  }
  const carry = createCarryIndex(lines, language);
  return lines.map((line, i) => tokenizeLineWithCarry(line, language, carry(i)).tokens);
}

/** Terminal colour and cursor codes in tracebacks and progress bars. */
export function plainOutput(text: string): string {
  // eslint-disable-next-line no-control-regex
  return text.replace(/\u001b(?:\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\[[0-?]*[ -/]*[@-~]|[@-Z\\-_])/g, "");
}

const RASTER = new Set(["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp"]);

/**
 * A data URL for a raster output, or null. The reader already leaves SVG and
 * HTML out; this refuses them again because it is what builds the URL.
 */
export function outputImageSrc(output: NotebookOutput): string | null {
  const mime = output.mime.trim().toLowerCase();
  if (output.output_type !== "image" || !RASTER.has(mime)) return null;
  const data = output.data.replace(/\s+/g, "");
  return data && /^[A-Za-z0-9+/]+={0,2}$/.test(data) ? `data:${mime};base64,${data}` : null;
}
