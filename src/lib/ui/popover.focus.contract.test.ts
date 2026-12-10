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

/**
 * Every opening tag carrying `role="dialog"` in a component, with HTML comments
 * stripped and braces/quotes balanced so Svelte expressions containing `>` do
 * not truncate the tag.
 */
function dialogTags(markup: string): string[] {
  const source = markup.replace(/<!--[\s\S]*?-->/g, (comment) => " ".repeat(comment.length));
  const tags: string[] = [];
  const needle = 'role="dialog"';
  for (let at = source.indexOf(needle); at >= 0; at = source.indexOf(needle, at + 1)) {
    const start = source.lastIndexOf("<", at);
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

describe("every portaled non-modal dialog popover manages keyboard focus", () => {
  const portaledDialogPopovers = svelteFiles(SRC).flatMap((file) => {
    const rel = relative(SRC, file).replaceAll("\\", "/");
    if (rel === "lib/components/Dialog.svelte") return [];
    const source = readFileSync(file, "utf8");
    return dialogTags(source)
      .filter((tag) => /\buse:portal\b/.test(tag) && !/\baria-modal="true"/.test(tag))
      .map((tag) => ({ rel, tag, source }));
  });

  it("finds all portaled dialog popovers it is meant to police", () => {
    // Mavi's five anchored popovers share one `role="dialog"` tag in MaviPopoverDialog.svelte.
    expect(portaledDialogPopovers.length).toBeGreaterThanOrEqual(8);
  });

  it("attaches use:popover on every portaled non-modal role='dialog' element", () => {
    const missing = portaledDialogPopovers
      .filter(({ tag }) => !/\buse:popover\b/.test(tag))
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);
    expect(missing).toEqual([]);
  });

  it("keeps dialog focus management active (never disables focus or trap on a portaled dialog popover)", () => {
    const disabled = portaledDialogPopovers
      .filter(({ source }) => /focus\s*:\s*\{[^}]*(enabled\s*:\s*false|trap\s*:\s*false)/.test(source))
      .map(({ rel }) => rel);
    expect(disabled).toEqual([]);
  });
});
