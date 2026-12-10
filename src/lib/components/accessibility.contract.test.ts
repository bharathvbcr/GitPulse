import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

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

function extractDivBlockContaining(text: string, marker: string): string {
  const markerIdx = text.indexOf(marker);
  expect(markerIdx, `expected ${marker}`).toBeGreaterThan(-1);
  const start = text.lastIndexOf("<div", markerIdx);
  expect(start).toBeGreaterThan(-1);
  let depth = 0;
  const tagRe = /<\/?div\b/g;
  tagRe.lastIndex = start;
  let match: RegExpExecArray | null;
  while ((match = tagRe.exec(text)) !== null) {
    if (match[0].startsWith("</")) {
      depth -= 1;
      if (depth === 0) {
        const end = text.indexOf(">", match.index);
        return text.slice(start, end + 1);
      }
    } else {
      depth += 1;
    }
  }
  throw new Error(`Unbalanced <div> block for ${marker}`);
}

function extractSnippet(text: string, name: string): string {
  const start = text.indexOf(`{#snippet ${name}`);
  expect(start, `expected snippet ${name}`).toBeGreaterThan(-1);
  const end = text.indexOf("{/snippet}", start);
  expect(end, `expected closing {/snippet} for ${name}`).toBeGreaterThan(start);
  return text.slice(start, end + "{/snippet}".length);
}

function assertOnlyTabButtonsAndNoInputs(fragment: string, label: string) {
  expect(fragment, `${label} must not contain <input>`).not.toMatch(/<input\b/);
  const buttons = [...fragment.matchAll(/<button\b[\s\S]*?>/g)].map((m) => m[0]);
  for (const btn of buttons) {
    expect(btn, `${label} contains non-tab button: ${btn.slice(0, 120)}`).toContain('role="tab"');
  }
}

describe("pure ARIA tablist contract", () => {
  it.each([
    ["FileViewer.svelte", 'aria-label="Open files"', [] as string[], 'aria-label="Open file actions"'],
    ["TaskBoard.svelte", 'aria-label="Open tasks"', [] as string[], 'aria-label="Open task actions"'],
    ["TerminalPanel.svelte", 'aria-label="Terminal sessions"', ["tabItem"], 'aria-label="Active terminal actions"'],
    ["RepoTabBar.svelte", 'aria-label="Workspace"', ["surfaceTab", "repoTab", "stackHead"], 'aria-label="Active tab actions"'],
  ])("%s owns only role=tab buttons inside role=tablist and puts actions in a sibling role=toolbar", (file, tablistLabel, snippets, toolbarLabel) => {
    const text = source(file);
    const tablistBlock = extractDivBlockContaining(text, tablistLabel);
    expect(tablistBlock).toContain('role="tablist"');
    assertOnlyTabButtonsAndNoInputs(tablistBlock, `${file} tablist`);

    for (const snippetName of snippets) {
      const snippet = extractSnippet(text, snippetName);
      assertOnlyTabButtonsAndNoInputs(snippet, `${file} snippet ${snippetName}`);
    }

    // No nested interactive controls inside any <button role="tab">...</button>
    const searchScope = [tablistBlock, ...snippets.map((name) => extractSnippet(text, name))].join("\n");
    const tabButtonBodies = [...searchScope.matchAll(/<button\b[^>]*role="tab"[^>]*>([\s\S]*?)<\/button>/g)];
    expect(tabButtonBodies.length, `${file} must render semantic <button role="tab">`).toBeGreaterThan(0);
    for (const match of tabButtonBodies) {
      expect(match[1], `${file} role="tab" must not nest interactive controls`).not.toMatch(/<(?:button|input|select|a)\b/);
    }

    // Closable tabs expose Delete and Backspace in aria-keyshortcuts
    expect(searchScope).toMatch(/aria-keyshortcuts=[^\n>]*Delete[^\n>]*Backspace/);

    // Sibling role="toolbar" exists outside role="tablist"
    expect(text).toContain(`role="toolbar" ${toolbarLabel}`);
    expect(tablistBlock).not.toContain('role="toolbar"');
  });

  it("renders TerminalPanel tab and pair rename inputs in role=dialog popovers outside role=tablist", () => {
    const text = source("TerminalPanel.svelte");
    const tablistBlock = extractDivBlockContaining(text, 'aria-label="Terminal sessions"');
    expect(tablistBlock).not.toContain('data-testid="terminal-inline-rename-input"');
    expect(tablistBlock).not.toContain('data-testid="terminal-group-rename-input"');
    expect(text).toContain('data-testid="terminal-rename-popover"');
    expect(text).toContain('data-testid="terminal-group-rename-popover"');
    expect(text).toContain('role="dialog"');
  });
});
