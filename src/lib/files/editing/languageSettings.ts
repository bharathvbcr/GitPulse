// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the editing commands need to know of a language: its comment marks and
 * its pairs. An enabled extension's language contribution wins over the table
 * here, field by field, so an extension that names only comments keeps the
 * built-in brackets.
 */

import type { ExtensionLanguage } from "../../vscode/types";
import { vscodeIdForPath } from "../../vscode/languageIds";
import type { SupportedLanguage } from "../syntaxHighlight";

export type Pair = readonly [open: string, close: string];

export interface EditorLanguage {
  /** The VS Code id, which is what snippets are filed under. */
  id: string;
  lineComment: string | null;
  blockComment: Pair | null;
  brackets: readonly Pair[];
  autoClosing: readonly Pair[];
}

const BRACKETS: readonly Pair[] = [["(", ")"], ["[", "]"], ["{", "}"]];
const DOUBLE: Pair = ['"', '"'];
const SINGLE: Pair = ["'", "'"];
const BACKTICK: Pair = ["`", "`"];
const SLASHES = { line: "//", block: ["/*", "*/"] as Pair };
const HTML_BLOCK: Pair = ["<!--", "-->"];

interface Row {
  line?: string;
  block?: Pair;
  /** Quotes that close themselves. Left out where the mark is not a pair (Rust's `'a`). */
  quotes?: readonly Pair[];
}

const ROWS: Partial<Record<SupportedLanguage, Row>> = {
  typescript: { ...SLASHES, quotes: [DOUBLE, SINGLE, BACKTICK] },
  javascript: { ...SLASHES, quotes: [DOUBLE, SINGLE, BACKTICK] },
  svelte: { block: HTML_BLOCK, quotes: [DOUBLE, SINGLE, BACKTICK] },
  vue: { block: HTML_BLOCK, quotes: [DOUBLE, SINGLE, BACKTICK] },
  astro: { block: HTML_BLOCK, quotes: [DOUBLE, SINGLE, BACKTICK] },
  rust: { ...SLASHES, quotes: [DOUBLE] },
  html: { block: HTML_BLOCK, quotes: [DOUBLE, SINGLE] },
  xml: { block: HTML_BLOCK, quotes: [DOUBLE, SINGLE] },
  markdown: { block: HTML_BLOCK, quotes: [] },
  css: { block: SLASHES.block, quotes: [DOUBLE, SINGLE] },
  json: { ...SLASHES, quotes: [DOUBLE] },
  go: { ...SLASHES, quotes: [DOUBLE, SINGLE, BACKTICK] },
  c: { ...SLASHES },
  cpp: { ...SLASHES },
  java: { ...SLASHES },
  kotlin: { ...SLASHES },
  scala: { ...SLASHES },
  swift: { ...SLASHES, quotes: [DOUBLE] },
  csharp: { ...SLASHES },
  fsharp: { line: "//", block: ["(*", "*)"], quotes: [DOUBLE] },
  php: { ...SLASHES },
  groovy: { ...SLASHES },
  dart: { ...SLASHES },
  zig: { line: "//" },
  hcl: { line: "#", block: SLASHES.block, quotes: [DOUBLE] },
  protobuf: { ...SLASHES },
  prisma: { line: "//", quotes: [DOUBLE] },
  solidity: { ...SLASHES },
  shader: { ...SLASHES, quotes: [DOUBLE] },
  "objective-c": { ...SLASHES },
  d: { ...SLASHES },
  dot: { ...SLASHES, quotes: [DOUBLE] },
  python: { line: "#" },
  shell: { line: "#", quotes: [DOUBLE, SINGLE, BACKTICK] },
  yaml: { line: "#" },
  toml: { line: "#" },
  ruby: { line: "#", block: ["=begin", "=end"], quotes: [DOUBLE, SINGLE, BACKTICK] },
  perl: { line: "#" },
  r: { line: "#" },
  elixir: { line: "#" },
  nim: { line: "#", block: ["#[", "]#"], quotes: [DOUBLE] },
  nix: { line: "#", block: SLASHES.block, quotes: [DOUBLE] },
  julia: { line: "#", block: ["#=", "=#"], quotes: [DOUBLE] },
  powershell: { line: "#", block: ["<#", "#>"] },
  tcl: { line: "#", quotes: [DOUBLE] },
  makefile: { line: "#" },
  cmake: { line: "#", quotes: [DOUBLE] },
  graphql: { line: "#", quotes: [DOUBLE] },
  ignore: { line: "#", quotes: [] },
  sql: { line: "--", block: SLASHES.block },
  lua: { line: "--", block: ["--[[", "]]"] },
  haskell: { line: "--", block: ["{-", "-}"], quotes: [DOUBLE] },
  ocaml: { block: ["(*", "*)"], quotes: [DOUBLE] },
  pascal: { line: "//", block: ["{", "}"], quotes: [SINGLE] },
  clojure: { line: ";", quotes: [DOUBLE] },
  lisp: { line: ";", block: ["#|", "|#"], quotes: [DOUBLE] },
  asm: { line: ";" },
  erlang: { line: "%" },
  latex: { line: "%", quotes: [] },
  bat: { line: "REM", quotes: [DOUBLE] },
  vb: { line: "'", quotes: [DOUBLE] },
  viml: { line: '"', quotes: [SINGLE] },
  handlebars: { block: ["{{!--", "--}}"] },
  restructuredtext: { line: "..", quotes: [] },
  plaintext: { quotes: [] },
  diff: { quotes: [] },
};

export function editorLanguage(
  filePath: string,
  language: SupportedLanguage,
  extension: ExtensionLanguage | null = null,
): EditorLanguage {
  const row = ROWS[language] ?? {};
  const id = extension?.id ?? vscodeIdForPath(filePath) ?? language;
  // SCSS and Less take line comments; plain CSS does not, and one there breaks the rule after it.
  const line = row.line ?? (id === "scss" || id === "less" ? "//" : null);
  return {
    id,
    lineComment: extension?.line_comment ?? line,
    blockComment: extension?.block_comment ?? row.block ?? null,
    brackets: extension?.brackets.length ? extension.brackets : BRACKETS,
    autoClosing: extension?.auto_closing_pairs.length
      ? extension.auto_closing_pairs
      : [...BRACKETS, ...(row.quotes ?? [DOUBLE, SINGLE])],
  };
}
