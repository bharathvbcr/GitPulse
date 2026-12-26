// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { detectLanguageFromPath, type SupportedLanguage } from "../files/syntaxHighlight";

/**
 * The Waylode language ids that VS Code spells differently or splits.
 *
 * Waylode colours a family with one set of rules (`css` is also SCSS and Less),
 * while an extension names each member, so this is one to many and written out:
 * a guess by similar spelling would offer Dockerfile snippets in a shell
 * script, because both are drawn as `shell`. An id not listed here is the same
 * in both (`rust`, `python`, `zig`).
 */
const VSCODE_IDS: Readonly<Partial<Record<SupportedLanguage, readonly string[]>>> = {
  typescript: ["typescript", "typescriptreact"],
  javascript: ["javascript", "javascriptreact"],
  css: ["css", "scss", "sass", "less"],
  json: ["json", "jsonc", "json5"],
  markdown: ["markdown", "mdx"],
  shell: ["shellscript"],
  hcl: ["terraform", "hcl"],
  protobuf: ["proto3", "proto", "protobuf"],
  latex: ["latex", "tex", "bibtex"],
  lisp: ["lisp", "scheme", "racket", "elisp"],
  pascal: ["pascal", "objectpascal"],
  ruby: ["ruby", "erb"],
  shader: ["hlsl", "glsl", "shaderlab", "wgsl", "metal"],
  "objective-c": ["objective-c", "objective-cpp"],
};

/** Endings where one Waylode language hides several VS Code ones. */
const ID_BY_ENDING: Readonly<Record<string, string>> = {
  tsx: "typescriptreact",
  jsx: "javascriptreact",
  scss: "scss",
  sass: "sass",
  less: "less",
  jsonc: "jsonc",
  json5: "json5",
  mdx: "mdx",
  fish: "fish",
  ini: "ini",
  cfg: "ini",
  env: "dotenv",
  conf: "properties",
  properties: "properties",
  tf: "terraform",
  tfvars: "terraform-vars",
  erb: "erb",
  tex: "latex",
  bib: "bibtex",
  scm: "scheme",
  rkt: "racket",
  el: "elisp",
  glsl: "glsl",
  vert: "glsl",
  frag: "glsl",
  wgsl: "wgsl",
  metal: "metal",
  mm: "objective-cpp",
};

const ID_BY_NAME: Readonly<Record<string, string>> = {
  dockerfile: "dockerfile",
  makefile: "makefile",
  justfile: "just",
};

/** The VS Code ids a language stands for: a Waylode id's family, or the id itself when it is already VS Code's. */
export function vscodeIdsFor(languageId: string): readonly string[] {
  const id = languageId.toLowerCase();
  return (Object.hasOwn(VSCODE_IDS, id) && VSCODE_IDS[id as SupportedLanguage]) || [id];
}

/** The one VS Code id for a file of a language Waylode knows, or null. */
export function vscodeIdForPath(path: string): string | null {
  const name = path.slice(Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\")) + 1).toLowerCase();
  if (Object.hasOwn(ID_BY_NAME, name)) return ID_BY_NAME[name];
  const ending = name.slice(name.lastIndexOf(".") + 1);
  if (name.includes(".") && Object.hasOwn(ID_BY_ENDING, ending)) return ID_BY_ENDING[ending];
  const known = detectLanguageFromPath(path);
  return known === "plaintext" ? null : vscodeIdsFor(known)[0];
}
