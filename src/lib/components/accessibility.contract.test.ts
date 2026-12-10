import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

function svelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) {
      out.push(...svelteFiles(full));
    } else if (entry.endsWith(".svelte")) {
      out.push(full);
    }
  }
  return out;
}

/**
 * Strips `<script>`, `<style>`, and HTML comments so markup scanners only inspect
 * live Svelte template elements.
 */
function templateMarkup(markup: string): string {
  return markup
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/g, "")
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/g, "")
    .replace(/<!--[\s\S]*?-->/g, "");
}

/**
 * Scans forward from `<` at `start` to find the matching `>` of a Svelte HTML
 * tag, respecting quoted strings and nested `{...}` expressions (so `=>` inside
 * event handlers does not prematurely end the tag).
 */
function findTagEnd(template: string, start: number): number {
  let quote: string | null = null;
  let braceDepth = 0;
  for (let i = start + 1; i < template.length; i += 1) {
    const ch = template[i];
    if (quote) {
      if (ch === "\\" && i + 1 < template.length) {
        i += 1;
      } else if (ch === quote) {
        quote = null;
      }
      continue;
    }
    if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
    } else if (ch === "{") {
      braceDepth += 1;
    } else if (ch === "}" && braceDepth > 0) {
      braceDepth -= 1;
    } else if (ch === ">" && braceDepth === 0) {
      return i;
    }
  }
  return template.length - 1;
}

interface ParsedTag {
  name: string;
  closing: boolean;
  selfClosing: boolean;
  start: number;
  end: number;
  raw: string;
}

function scanTags(template: string): ParsedTag[] {
  const tags: ParsedTag[] = [];
  for (let i = 0; i < template.length; i += 1) {
    if (template[i] !== "<") continue;
    const match = /^<(\/?)([a-zA-Z][\w-]*)(?=[\s/>])/.exec(template.slice(i));
    if (!match) continue;
    const end = findTagEnd(template, i);
    const raw = template.slice(i, end + 1);
    tags.push({
      name: match[2],
      closing: match[1] === "/",
      selfClosing: raw.endsWith("/>"),
      start: i,
      end: end + 1,
      raw,
    });
    i = end;
  }
  return tags;
}

/**
 * Extracts balanced element blocks whose opening tag satisfies `predicate`.
 */
function findElementBlocks(markup: string, predicate: (openTag: string) => boolean): string[] {
  const template = templateMarkup(markup);
  const tags = scanTags(template);
  const blocks: string[] = [];
  for (let i = 0; i < tags.length; i += 1) {
    const tag = tags[i];
    if (tag.closing || !predicate(tag.raw)) continue;
    if (tag.selfClosing) {
      blocks.push(tag.raw);
      continue;
    }
    let depth = 1;
    let end = template.length;
    for (let j = i + 1; j < tags.length; j += 1) {
      const next = tags[j];
      if (next.name !== tag.name) continue;
      if (next.closing) {
        depth -= 1;
        if (depth === 0) {
          end = next.end;
          break;
        }
      } else if (!next.selfClosing) {
        depth += 1;
      }
    }
    blocks.push(template.slice(tag.start, end));
  }
  return blocks;
}

describe("modal accessible-name contract", () => {
  it.each([
    ["CloneModal.svelte", "clone-modal-title"],
    ["RebaseModal.svelte", "rebase-modal-title"],
    ["CommandPalette.svelte", "command-palette-title"],
    ["SettingsModal.svelte", "settings-modal-title"],
    ["QuickEnhanceSheet.svelte", "quick-enhance-title"],
    ["BranchCleanupModal.svelte", "deadbranch-title"],
  ])("gives %s a title referenced by its dialog", (file, titleId) => {
    const text = source(file);
    expect(text).toContain(`aria-labelledby="${titleId}"`);
    expect(text).toContain(`id="${titleId}"`);
  });
});

describe("segmented-control semantics", () => {
  it("announces diff layout as a pressed-button group", () => {
    const text = source("DiffViewer.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Diff layout"');
    expect(text).toContain('aria-pressed={viewMode === "unified"}');
    expect(text).toContain('aria-pressed={viewMode === "split"}');
  });

  it("announces health filters as a pressed-button group", () => {
    const text = source("HealthPanel.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Vulnerability scope"');
    expect(text).toContain('aria-pressed={filter === "all"}');
    expect(text).toContain('aria-pressed={filter === "direct"}');
  });

  it("announces Markdown modes as a pressed-button group", () => {
    // Manvi's pane switcher was the other group here; its cards now live on
    // Overview, Remote and Settings, so it has no modes left to announce.
    const markdev = source("files/MarkDevViewer.svelte");
    expect(markdev).toContain('class="gp-segmented" role="group" aria-label="Markdown view"');
    expect(markdev).toContain('aria-pressed={viewMode === "rendered"}');
    expect(markdev).toContain('aria-pressed={viewMode === "split"}');
    expect(markdev).toContain('aria-pressed={viewMode === "raw"}');
  });

  it("announces dock sections as a pressed-button group", () => {
    // The Dock's section switcher (Shell / Agents / Console, then the Explorer
    // toggle) replaced the two-mode switcher. Still a pressed-button group,
    // never a tablist: the session strip below it is already the tablist.
    const text = source("DockHeader.svelte");
    expect(text).toContain('role="group" aria-label="Dock section"');
    expect(text).toContain('<div class="gp-segmented shrink-0">');
    expect(text).toContain("aria-pressed={pressed(entry.id)}");
    expect(text).toContain('return id === "files" ? explorerOpen : section === id;');
    expect(text).not.toContain('role="tablist"');
    expect(source("TerminalPanel.svelte")).not.toContain('role="tablist" aria-label="Dock section"');
  });

  it("announces image comparison modes as a pressed-button group", () => {
    const text = source("ImageDiffViewer.svelte");
    expect(text).toContain('class="gp-segmented" role="group" aria-label="Image comparison mode"');
    expect(text).toContain('aria-pressed={mode === "2up"}');
    expect(text).toContain('aria-pressed={mode === "swipe"}');
    expect(text).toContain('aria-pressed={mode === "onion"}');
    expect(text).toContain('aria-label="Swipe comparison divider"');
    expect(text).toContain('aria-label="After-image opacity"');
    expect(text).toContain('alt={`Before version of ${filePath}`}');
    expect(text).toContain('alt={`After version of ${filePath}`}');
  });
});

describe("tablist and closable toolbar ARIA contract", () => {
  it.each([
    ["FileViewer.svelte", "Open files"],
    ["TaskBoard.svelte", "Open tasks"],
    ["RepoTabBar.svelte", "Workspace"],
    ["TerminalPanel.svelte", "Terminal sessions"],
  ])("%s exposes %s as a horizontal toolbar with grouped native buttons", (file, label) => {
    const markup = templateMarkup(source(file));
    expect(markup).toContain('role="toolbar"');
    expect(markup).toContain(`aria-label="${label}"`);
    expect(markup).toContain('role="group"');
    expect(markup).toContain("aria-current=");
    expect(markup).not.toContain('role="tablist"');
    expect(markup).not.toContain('role="tab"');
  });

  it("never nests a <button> inside an element with role=\"tab\"", () => {
    const violations: string[] = [];
    for (const file of svelteFiles(here)) {
      const text = readFileSync(file, "utf8");
      const blocks = findElementBlocks(text, (openTag) => /\brole="tab"/.test(openTag));
      for (const block of blocks) {
        const inner = block.slice(findTagEnd(block, 0) + 1);
        const nestedButtons = scanTags(inner).filter((tag) => !tag.closing && tag.name === "button");
        if (nestedButtons.length > 0) {
          violations.push(relative(here, file));
        }
      }
    }
    expect(violations).toEqual([]);
  });

  it("never places non-tab interactive controls inside role=\"tablist\"", () => {
    const violations: string[] = [];
    const interactiveTags = new Set(["button", "input", "select", "textarea", "a"]);
    for (const file of svelteFiles(here)) {
      const text = readFileSync(file, "utf8");
      const blocks = findElementBlocks(text, (openTag) => /\brole="tablist"/.test(openTag));
      for (const block of blocks) {
        const inner = block.slice(findTagEnd(block, 0) + 1);
        for (const tag of scanTags(inner)) {
          if (tag.closing || !interactiveTags.has(tag.name)) continue;
          const isTab =
            /\brole="tab"/.test(tag.raw) ||
            /\brole=\{props\.role\}/.test(tag.raw) ||
            /\{\.\.\.tabProps\(/.test(tag.raw) ||
            /\{\.\.\.props\}/.test(tag.raw);
          if (!isTab) {
            violations.push(`${relative(here, file)}: ${tag.raw.replace(/\s+/g, " ").slice(0, 120)}`);
          }
        }
      }
    }
    expect(violations).toEqual([]);
  });
});
