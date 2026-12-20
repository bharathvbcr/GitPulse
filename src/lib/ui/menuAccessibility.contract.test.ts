// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SRC = join(dirname(fileURLToPath(import.meta.url)), "..", "..");

function svelteFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return svelteFiles(path);
    return path.endsWith(".svelte") ? [path] : [];
  });
}

/** The opening tag around every `role="menu"` (or `role='menu'`) in a component, braces and quotes balanced. */
function menuTags(markup: string): string[] {
  const source = markup.replace(/<!--[\s\S]*?-->/g, (comment) => " ".repeat(comment.length));
  const tags: string[] = [];
  const roleRe = /\brole\s*=\s*(?:"menu"|'menu')/g;
  for (let match = roleRe.exec(source); match; match = roleRe.exec(source)) {
    const start = source.lastIndexOf("<", match.index);
    if (start < 0) continue;
    let depth = 0;
    let quote = "";
    let end = start;
    for (; end < source.length; end += 1) {
      const ch = source[end];
      if (quote) {
        if (ch === quote) quote = "";
        continue;
      }
      if (depth === 0 && (ch === '"' || ch === "'")) {
        quote = ch;
        continue;
      }
      if (ch === "{") depth += 1;
      else if (ch === "}") depth -= 1;
      else if (ch === ">" && depth === 0) break;
    }
    tags.push(source.slice(start, end + 1));
  }
  return tags;
}

/** Whether a `role="menu"` opening tag exposes a non-empty `aria-label` or `aria-labelledby`. */
function hasAccessibleName(tag: string): boolean {
  return /\baria-label(?:ledby)?\s*=\s*(?:"[^"\s][^"]*"|'[^'\s][^']*'|\{[^}]+\})/.test(tag);
}

/** Extract the expression inside `use:popover={...}` from an opening tag, if present. */
function popoverExpression(tag: string): string | null {
  const match = /\buse:popover\s*=\s*\{/.exec(tag);
  if (!match) return null;
  let depth = 0;
  const start = match.index + match[0].length;
  for (let i = start; i < tag.length; i += 1) {
    const ch = tag[i];
    if (ch === "{") depth += 1;
    else if (ch === "}") {
      if (depth === 0) return tag.slice(start, i).trim();
      depth -= 1;
    }
  }
  return null;
}

/** Check whether a popover options expression (inline or declared identifier in `source`) enables `menuKeyboard`. */
function enablesMenuKeyboard(source: string, tag: string): boolean {
  const expr = popoverExpression(tag);
  if (!expr) return false;
  if (/\bmenuKeyboard\s*:\s*(?!false\b)/.test(expr)) return true;
  if (!/^[A-Za-z_$][\w$]*$/.test(expr)) return false;

  const declRe = new RegExp(`\\b(?:const|let)\\s+${expr}\\b[^=]*=`, "g");
  for (let match = declRe.exec(source); match; match = declRe.exec(source)) {
    // Walk from the `=` to the terminating `;` at depth 0 so we inspect the whole initializer.
    let paren = 0;
    let brace = 0;
    let bracket = 0;
    let quote = "";
    let end = match.index + match[0].length;
    for (; end < source.length; end += 1) {
      const ch = source[end];
      if (quote) {
        if (ch === "\\") {
          end += 1;
          continue;
        }
        if (ch === quote) quote = "";
        continue;
      }
      if (ch === '"' || ch === "'" || ch === "`") {
        quote = ch;
        continue;
      }
      if (ch === "(") paren += 1;
      else if (ch === ")") paren -= 1;
      else if (ch === "{") brace += 1;
      else if (ch === "}") brace -= 1;
      else if (ch === "[") bracket += 1;
      else if (ch === "]") bracket -= 1;
      else if (ch === ";" && paren === 0 && brace === 0 && bracket === 0) break;
    }
    const init = source.slice(match.index, end + 1);
    if (/\bmenuKeyboard\s*:\s*(?!false\b)/.test(init)) return true;
  }
  return false;
}

describe("every ARIA menu in src/ is named and keyboard-operable", () => {
  const found = svelteFiles(SRC).flatMap((file) => {
    const rel = relative(SRC, file).replaceAll("\\", "/");
    const source = readFileSync(file, "utf8");
    return menuTags(source).map((tag) => ({ rel, source, tag }));
  });

  it("finds the role=\"menu\" surfaces it is meant to police", () => {
    expect(found.length).toBeGreaterThanOrEqual(20);
  });

  it("gives every role=\"menu\" an accessible name via aria-label or aria-labelledby", () => {
    const unnamed = found
      .filter(({ tag }) => !hasAccessibleName(tag))
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);
    expect(unnamed).toEqual([]);
  });

  it("wires every role=\"menu\" with either popover menuKeyboard or an explicit onkeydown handler", () => {
    const unnavigable = found
      .filter(({ source, tag }) => !/\bonkeydown\s*=/.test(tag) && !enablesMenuKeyboard(source, tag))
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);
    expect(unnavigable).toEqual([]);
  });
});
