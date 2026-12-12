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

/** Opening tags containing `needle`, with Svelte `{...}` expressions and quotes balanced. */
function extractTags(markup: string, needle: string): string[] {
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

describe("modal dialog accessibility contract", () => {
  const modals = svelteFiles(SRC).flatMap((file) => {
    const rel = relative(SRC, file).replaceAll("\\", "/");
    const source = readFileSync(file, "utf8");
    return extractTags(source, 'aria-modal="true"').map((tag) => ({ rel, tag, source }));
  });

  it("finds all aria-modal dialogs across src/", () => {
    expect(modals.length).toBeGreaterThanOrEqual(20);
  });

  it('wires tabindex="-1" on every aria-modal="true" element', () => {
    const missing = modals
      .filter(({ tag }) => !/\btabindex="-1"/.test(tag))
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);
    expect(missing).toEqual([]);
  });

  it('wires Escape dismissal on every aria-modal="true" dialog', () => {
    // Escape is wired either directly on the dialog (`onkeydown=` or
    // `use:trapFocus={{ ... onEscape ... }}`) or on its scrim wrapper in the
    // same component (QuickEnhanceSheet).
    const missing = modals
      .filter(({ rel, tag, source }) => {
        if (/\bonkeydown=/.test(tag)) return false;
        if (/use:trapFocus=\{\{[\s\S]*?\bonEscape\b/.test(tag)) return false;
        if (rel === "lib/components/QuickEnhanceSheet.svelte" && /\bonkeydown=\{onKey\}/.test(source)) {
          return false;
        }
        return true;
      })
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);
    expect(missing).toEqual([]);
  });
});

describe("portaled popover dialog focus-entry contract", () => {
  /**
   * Portaled non-modal dialog popovers that manage initial focus imperatively
   * via `tick()` rather than `popover({ focus: { enter: true } })`.
   */
  const IMPERATIVE_FOCUS_POPOVERS: Record<string, { tag: RegExp; check: RegExp; why: string }> = {
    "lib/components/HostLoadSegment.svelte": {
      tag: /data-host-load-panel/,
      check: /tick\(\)\.then\(\(\)\s*=>\s*openHealthBtnEl\?\.focus\(\)\)/,
      why: "focuses the Health button via tick()",
    },
    "lib/components/AgentCommitMenu.svelte": {
      tag: /data-agent-commit-panel/,
      check: /await tick\(\);[\s\S]*?noteEl\?\.focus/,
      why: "focuses the note input via await tick()",
    },
    "lib/components/TaskDuePicker.svelte": {
      tag: /data-task-due-popup/,
      check: /tick\(\)\.then\(\(\)\s*=>\s*phraseInputEl\?\.focus\(\)\)/,
      why: "focuses the phrase input via tick()",
    },
    "lib/components/TerminalPanel.svelte": {
      tag: /id="terminal-launcher-menu"/,
      check: /launcherSearchInput\?\.focus/,
      why: "focuses the launcher search input on open",
    },
  };

  const popovers = svelteFiles(SRC).flatMap((file) => {
    const rel = relative(SRC, file).replaceAll("\\", "/");
    const source = readFileSync(file, "utf8");
    return extractTags(source, 'role="dialog"')
      .filter((tag) => /\buse:portal\b/.test(tag) && !/\baria-modal="true"/.test(tag))
      .map((tag) => ({ rel, tag, source }));
  });

  it('finds all portaled non-modal role="dialog" popovers across src/', () => {
    expect(popovers.length).toBeGreaterThanOrEqual(12);
  });

  it("wires focus entry on open for every portaled popover dialog", () => {
    const missing = popovers
      .filter(({ rel, tag, source }) => {
        const imperative = IMPERATIVE_FOCUS_POPOVERS[rel];
        if (imperative?.tag.test(tag)) {
          return !imperative.check.test(source);
        }
        if (/\buse:popover\b/.test(tag)) {
          return !/\bfocus:\s*\{[\s\S]*?\benter:\s*true\b/.test(source);
        }
        return true;
      })
      .map(({ rel, tag }) => `${rel}: ${tag.slice(0, 120).replace(/\s+/g, " ")}`);
    expect(missing).toEqual([]);
  });

  it("guards manual Escape handling in TaskDuePicker with isDialogEscape", () => {
    const source = readFileSync(join(SRC, "lib/components/TaskDuePicker.svelte"), "utf8");
    expect(source).toContain("isDialogEscape(event)");
  });
});
