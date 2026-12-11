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

function stripComments(markup: string): string {
  return markup.replace(/<!--[\s\S]*?-->/g, (comment) => " ".repeat(comment.length));
}

/** Extract every opening tag containing `needle`, with balanced braces and quotes. */
function openingTagsContaining(markup: string, needle: string): string[] {
  const source = stripComments(markup);
  const tags: string[] = [];
  for (let at = source.indexOf(needle); at >= 0; at = source.indexOf(needle, at + 1)) {
    const start = source.lastIndexOf("<", at);
    if (start < 0) continue;
    let depth = 0;
    let quote = "";
    let end = at;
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

describe("dialog keyboard accessibility contract", () => {
  const files = svelteFiles(SRC).map((file) => ({
    rel: relative(SRC, file).replaceAll("\\", "/"),
    source: readFileSync(file, "utf8"),
  }));

  const modalSurfaces = files.flatMap(({ rel, source }) =>
    openingTagsContaining(source, 'aria-modal="true"').map((tag) => ({ rel, source, tag })),
  );

  const portaledDialogs = files.flatMap(({ rel, source }) =>
    openingTagsContaining(source, 'role="dialog"')
      .filter((tag) => /\buse:portal\b/.test(tag) && !/aria-modal="true"/.test(tag))
      .map((tag) => ({ rel, source, tag })),
  );

  it("finds all aria-modal and portaled dialog surfaces it is meant to guard", () => {
    expect(modalSurfaces.length).toBeGreaterThanOrEqual(10);
    expect(portaledDialogs.length).toBeGreaterThanOrEqual(10);
  });

  it("requires every aria-modal='true' dialog to handle Escape dismissal", () => {
    const missingEscape = modalSurfaces
      .filter(({ source, tag }) => {
        const hasTrapEscape = /use:trapFocus=\{\{[\s\S]*?\bonEscape\b/.test(tag);
        const hasComponentEscape =
          /\bisDialogEscape\b/.test(source) ||
          /\bclosesOnKey\b/.test(source) ||
          /\.key\s*[!=]==\s*["']Escape["']/.test(source);
        return !hasTrapEscape && !hasComponentEscape;
      })
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);

    expect(missingEscape).toEqual([]);
  });

  it("requires every portaled non-modal role='dialog' to use use:popover with focus entry, Escape dismissal, and focus restoration", () => {
    /**
     * Portaled dialogs that manage initial focus imperatively via `tick().then(...)`
     * instead of `focusEntry` in `use:popover`.
     */
    const EXPLICIT_FOCUS_ENTRY: Record<string, RegExp> = {
      "lib/components/HostLoadSegment.svelte": /openHealthBtnEl\?\.focus\(/,
      "lib/components/AgentCommitMenu.svelte": /noteEl\?\.focus\(/,
    };

    const violations: string[] = [];

    for (const { rel, source, tag } of portaledDialogs) {
      if (!/\buse:popover\b/.test(tag)) {
        violations.push(`${rel}: portaled role="dialog" must use use:popover`);
        continue;
      }

      const hasFocusEntry =
        /\bfocusEntry\s*:/.test(source) || Boolean(EXPLICIT_FOCUS_ENTRY[rel]?.test(source));
      if (!hasFocusEntry) {
        violations.push(`${rel}: portaled role="dialog" is missing focusEntry on use:popover`);
      }

      const hasEscape = /\bescape\s*:\s*["'](?:capture|bubble)["']/.test(source);
      if (!hasEscape) {
        violations.push(`${rel}: portaled role="dialog" is missing Escape dismissal`);
      }

      const hasRestoreFocus =
        /\brestoreFocus\s*:/.test(source) || /\brestoreFocusTo\s*\(/.test(source);
      if (!hasRestoreFocus) {
        violations.push(`${rel}: portaled role="dialog" is missing focus restoration on Escape`);
      }
    }

    expect(violations).toEqual([]);
  });
});
