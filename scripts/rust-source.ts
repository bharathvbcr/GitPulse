// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync } from "node:fs";
import path from "node:path";

/**
 * Reading the Rust sources as text, for the contract tests that ask what the
 * shipped build says: which files it holds, which of their items are only for
 * tests, and which function a position lies in.
 */

/**
 * Where the Rust literal, comment or char starting at `i` ends, or `i` when
 * none starts there. Braces and semicolons inside these do not count when a
 * test item's extent is measured. (A lifetime such as `'a` is not a literal.)
 */
export function literalEnd(text: string, i: number): number {
  const c = text[i];
  if (c === "/" && text[i + 1] === "/") {
    const nl = text.indexOf("\n", i);
    return nl < 0 ? text.length : nl;
  }
  if (c === "/" && text[i + 1] === "*") {
    let depth = 0;
    for (let j = i; j < text.length - 1; j++) {
      const pair = text.slice(j, j + 2);
      if (pair === "/*") (depth++, j++);
      else if (pair === "*/") {
        j++;
        if (--depth === 0) return j + 1;
      }
    }
    return text.length;
  }
  if (c === "r") {
    const raw = /r(#*)"/y;
    raw.lastIndex = i;
    const open = raw.exec(text);
    if (open) {
      const close = text.indexOf(`"${open[1]}`, i + open[0].length);
      return close < 0 ? text.length : close + 1 + open[1].length;
    }
    return i;
  }
  if (c === '"') {
    for (let j = i + 1; j < text.length; j++) {
      if (text[j] === "\\") j++;
      else if (text[j] === '"') return j + 1;
    }
    return text.length;
  }
  if (c === "'") {
    const ch = /'(?:\\u\{[0-9a-fA-F_]+\}|\\x[0-9a-fA-F]{2}|\\.|[^\\'\n])'/y;
    ch.lastIndex = i;
    const m = ch.exec(text);
    return m ? i + m[0].length : i;
  }
  return i;
}

/** The index just past the `}` that closes the `{` at `open`. */
export function blockEnd(text: string, open: number): number {
  let depth = 0;
  for (let i = open; i < text.length; ) {
    const lit = literalEnd(text, i);
    if (lit > i) {
      i = lit;
      continue;
    }
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return i + 1;
    i++;
  }
  return text.length;
}

/** An item or statement, after its attributes and visibility: a comma does not end it. */
const ITEM =
  /^(?:\s|#\[[^\n]*\](?![^\n]*\]))*(?:pub(?:\([^)]*\))?\s+)?(?:fn|mod|use|impl|struct|enum|union|const|static|type|trait|async|unsafe|extern|let|if|for|while|match|return|loop|(?:std::)?thread_local!|macro_rules!)(?!\w)/;

/**
 * The index just past the item starting at `from`: up to its `;`, or through its
 * `{ .. }` body. A field, an argument or a match arm ends at its comma, and
 * nothing runs past the bracket it stands in.
 */
function itemEnd(text: string, from: number): number {
  const item = ITEM.test(text.slice(from, from + 2_000));
  let open = 0;
  for (let i = from; i < text.length; ) {
    const lit = literalEnd(text, i);
    if (lit > i) {
      i = lit;
      continue;
    }
    const c = text[i];
    if (c === "(" || c === "[") open++;
    else if (c === ")" || c === "]") {
      if (--open < 0) return i;
    } else if (open === 0) {
      if (c === "}") return i;
      if (c === ";" || (c === "," && !item)) return i + 1;
      if (c === "{") return blockEnd(text, i);
    }
    i++;
  }
  return text.length;
}

/**
 * `text` without the items a `#[cfg(test)]` / `#[cfg(all(test, ..))]`
 * attribute puts out of the production build: a `mod x;` declaration (its body
 * is another file), an inline `mod x { .. }` (to its closing brace), a test-only
 * `fn`, `const` or statement. Everything around them is kept, so code after a
 * test module is still scanned. Line breaks are kept so positions stay put.
 */
export function withoutTestItems(text: string): string {
  const attr = /#\[cfg\((?:all\()?test\b[^\n\]]*\]/y;
  let out = "";
  for (let i = 0; i < text.length; ) {
    const lit = literalEnd(text, i);
    if (lit > i) {
      out += text.slice(i, lit);
      i = lit;
      continue;
    }
    attr.lastIndex = i;
    const found = text[i] === "#" ? attr.exec(text) : null;
    if (!found) {
      out += text[i++];
      continue;
    }
    const end = itemEnd(text, i + found[0].length);
    out += text.slice(i, end).replace(/[^\n]/g, "");
    i = end;
  }
  return out;
}

/** The `#[path = ".."]` among the attribute lines right above the line that starts at `at`. */
function pathAttribute(text: string, at: number): string | undefined {
  const above = text.slice(Math.max(0, at - 1_000), at).trimEnd().split("\n");
  for (let line = above.pop()?.trim(); line?.startsWith("#["); line = above.pop()?.trim()) {
    const given = /^#\[path\s*=\s*"([^"]+)"\]/.exec(line)?.[1];
    if (given) return given;
  }
  return undefined;
}

/**
 * The files the crate roots reach through `mod x;` lines that a test-only
 * attribute does not remove, each with its text without test items. The build
 * decides what is shipped, so a file's name does not. A `mod x;` whose file is
 * not there is an error: a file that cannot be found was not read.
 */
export function shippedRustFiles(src: string, roots: string[]): Map<string, string> {
  const shipped = new Map<string, string>();
  const queue = roots.map((root) => ({ file: path.join(src, root), isRoot: true }));
  for (let next = queue.pop(); next !== undefined; next = queue.pop()) {
    const { file, isRoot } = next;
    const name = path.relative(src, file).split(path.sep).join("/");
    if (shipped.has(name)) continue;
    const text = withoutTestItems(readFileSync(file, "utf8"));
    shipped.set(name, text);
    const dir = path.dirname(file);
    const base = isRoot || path.basename(file) === "mod.rs" ? dir : path.join(dir, path.basename(file, ".rs"));
    for (const match of text.matchAll(/^((?:[ \t]*)(?:pub(?:\([^)]*\))?\s+)?)mod\s+(\w+)\s*;/gm)) {
      const given = pathAttribute(text, match.index);
      const candidates = given
        ? [path.join(dir, given)]
        : [path.join(base, `${match[2]}.rs`), path.join(base, match[2], "mod.rs")];
      const found = candidates.find((candidate) => existsSync(candidate));
      if (!found) throw new Error(`${name}: \`mod ${match[2]};\` names no file`);
      // A file given by `#[path]` looks for its own modules beside itself.
      queue.push({ file: found, isRoot: given !== undefined });
    }
  }
  return shipped;
}

export interface FunctionBody {
  name: string;
  /** From `fn` to just past the closing brace. */
  start: number;
  end: number;
  /** The text between `fn` and the opening brace. */
  signature: string;
}

/** Every function with a body in `text`, in source order; a nested one comes after the one around it. */
export function functionBodies(text: string): FunctionBody[] {
  const found: FunctionBody[] = [];
  const declaration = /fn\s+([A-Za-z_]\w*)/y;
  for (let i = 0; i < text.length; ) {
    const lit = literalEnd(text, i);
    if (lit > i) {
      i = lit;
      continue;
    }
    declaration.lastIndex = i;
    const match = text[i] === "f" && !/\w/.test(text[i - 1] ?? "") ? declaration.exec(text) : null;
    if (!match) {
      i++;
      continue;
    }
    const start = i;
    i += match[0].length;
    let open = 0;
    for (let j = i; j < text.length; ) {
      const inner = literalEnd(text, j);
      if (inner > j) {
        j = inner;
        continue;
      }
      const c = text[j];
      if (c === "(" || c === "[") open++;
      else if (c === ")" || c === "]") open--;
      else if (open === 0 && c === ";") break;
      else if (open === 0 && c === "{") {
        found.push({ name: match[1], start, end: blockEnd(text, j), signature: text.slice(start, j) });
        break;
      }
      j++;
    }
  }
  return found;
}
