import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

function walkSvelteFiles(dir: string): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    const stat = statSync(full);
    if (stat.isDirectory()) files.push(...walkSvelteFiles(full));
    else if (entry.endsWith(".svelte")) files.push(full);
  }
  return files;
}

/**
 * Strips `<script>`, `<style>`, and HTML comments so structural role checks
 * inspect only rendered markup.
 */
function stripNonMarkup(src: string): string {
  return src
    .replace(/<script\b[^>]*>[\s\S]*?<\/script>/g, "")
    .replace(/<style\b[^>]*>[\s\S]*?<\/style>/g, "")
    .replace(/<!--[\s\S]*?-->/g, "");
}

/** Finds the closing `>` of an HTML/Svelte opening tag starting at `start`, respecting quotes and `{...}` expressions. */
function findTagEnd(src: string, start: number): number {
  let braceDepth = 0;
  let quote: '"' | "'" | "`" | null = null;
  for (let i = start; i < src.length; i += 1) {
    const ch = src[i];
    if (quote) {
      if (ch === "\\" && quote !== '"') {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
    } else if (ch === "{") {
      braceDepth += 1;
    } else if (ch === "}") {
      if (braceDepth > 0) braceDepth -= 1;
    } else if (ch === ">" && braceDepth === 0) {
      return i;
    }
  }
  return -1;
}

/**
 * Extracts the inner markup of every HTML element whose opening tag carries
 * `role="<roleValue>"`. Tracks matching `<tag>` / `</tag>` nesting depth while
 * respecting `{...}` mustaches and quoted attribute strings.
 */
function extractElementsWithRole(markup: string, roleValue: string): Array<{ tag: string; openTag: string; inner: string }> {
  const results: Array<{ tag: string; openTag: string; inner: string }> = [];
  const startRe = /<([a-z][a-z0-9-]*)\b/g;
  const roleRe = new RegExp(`\\brole="${roleValue}"`);
  let match: RegExpExecArray | null;
  while ((match = startRe.exec(markup)) !== null) {
    const tag = match[1];
    const tagEnd = findTagEnd(markup, match.index + match[0].length);
    if (tagEnd === -1) break;
    const openTag = markup.slice(match.index, tagEnd + 1);
    if (!roleRe.test(openTag) || openTag.endsWith("/>")) continue;
    const startInner = tagEnd + 1;
    const nestedRe = new RegExp(`<(\\/?)${tag}\\b`, "g");
    nestedRe.lastIndex = startInner;
    let depth = 1;
    let endInner = markup.length;
    let tok: RegExpExecArray | null;
    while ((tok = nestedRe.exec(markup)) !== null) {
      const end = findTagEnd(markup, tok.index + tok[0].length);
      if (end === -1) break;
      if (tok[1] === "/") {
        depth -= 1;
        if (depth === 0) {
          endInner = tok.index;
          break;
        }
      } else if (!markup.slice(tok.index, end + 1).endsWith("/>")) {
        depth += 1;
      }
      nestedRe.lastIndex = end + 1;
    }
    results.push({ tag, openTag, inner: markup.slice(startInner, endInner) });
  }
  return results;
}

/** Extracts all interactive opening tags (`<button>`, `<input>`, `<select>`, `<textarea>`, `<a>`) inside `fragment`. */
function extractInteractiveTags(fragment: string): Array<{ tag: string; openTag: string }> {
  const out: Array<{ tag: string; openTag: string }> = [];
  const re = /<(button|input|select|textarea|a)\b/g;
  let m: RegExpExecArray | null;
  while ((m = re.exec(fragment)) !== null) {
    const end = findTagEnd(fragment, m.index + m[0].length);
    if (end === -1) break;
    out.push({ tag: m[1], openTag: fragment.slice(m.index, end + 1) });
    re.lastIndex = end + 1;
  }
  return out;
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

describe("closable tab-bar toolbar semantics and ARIA ownership contract", () => {
  it("defines ClosableTabBar with role=toolbar, aria-label, and aria-orientation", () => {
    const bar = source("ClosableTabBar.svelte");
    expect(bar).toContain('role="toolbar"');
    expect(bar).toContain("aria-label={ariaLabel}");
    expect(bar).toContain("aria-orientation={orientation}");
  });

  it("defines ClosableTabItem with role=group, a native button trigger, and sibling actions", () => {
    const item = source("ClosableTabItem.svelte");
    expect(item).toContain('role="group"');
    expect(item).toContain("data-closable-tab-trigger");
    expect(item).toContain("<button");
    expect(item.indexOf("</button>")).toBeLessThan(item.indexOf("{@render actions?.()}"));
  });

  it.each([
    ["RepoTabBar.svelte", "Workspace"],
    ["TerminalPanel.svelte", "Terminal sessions"],
    ["FileViewer.svelte", "Open files"],
    ["TaskBoard.svelte", "Open tasks"],
  ])("migrates %s (%s) onto ClosableTabBar and ClosableTabItem with no role=tablist or role=tab", (file, label) => {
    const text = source(file);
    expect(text).toContain("<ClosableTabBar");
    expect(text).toContain("<ClosableTabItem");
    expect(text).toContain(`aria-label="${label}"`);
    const markup = stripNonMarkup(text);
    expect(markup).not.toContain('role="tablist"');
    expect(markup).not.toContain('role="tab"');
  });

  it("verifies no role=tablist wraps non-tab interactive controls", () => {
    const violations: string[] = [];
    for (const file of walkSvelteFiles(here)) {
      const fullSource = readFileSync(file, "utf8");
      const markup = stripNonMarkup(fullSource);
      if (!markup.includes('role="tablist"')) continue;
      const usesTabProps = /\btabProps\b/.test(fullSource);
      for (const tablist of extractElementsWithRole(markup, "tablist")) {
        for (const control of extractInteractiveTags(tablist.inner)) {
          const hasTabRole =
            /\brole="tab"/.test(control.openTag) ||
            (usesTabProps && (/\brole=\{props\.role\}/.test(control.openTag) || /\{\.\.\.(?:tabProps\(|props\b)/.test(control.openTag)));
          if (!hasTabRole) {
            violations.push(`${relative(here, file)}: <${control.tag}> inside role="tablist" is missing role="tab"`);
          }
        }
      }
    }
    expect(violations).toEqual([]);
  });

  it("verifies no role=tab nests interactive controls", () => {
    const violations: string[] = [];
    for (const file of walkSvelteFiles(here)) {
      const markup = stripNonMarkup(readFileSync(file, "utf8"));
      if (!markup.includes('role="tab"')) continue;
      for (const tab of extractElementsWithRole(markup, "tab")) {
        for (const nested of extractInteractiveTags(tab.inner)) {
          violations.push(`${relative(here, file)}: role="tab" nests interactive <${nested.tag}>`);
        }
      }
    }
    expect(violations).toEqual([]);
  });
});
