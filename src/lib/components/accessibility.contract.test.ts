import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import TaskSearchField from "./TaskSearchField.svelte";
import BranchTagCleanup from "./BranchTagCleanup.svelte";
import PolicyActivity from "./PolicyActivity.svelte";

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

function openingTagWithId(markup: string, id: string): string | null {
  const needle = `id="${id}"`;
  const at = markup.indexOf(needle);
  if (at < 0) return null;
  const start = markup.lastIndexOf("<", at);
  let depth = 0;
  let quote = "";
  for (let i = start; i < markup.length; i += 1) {
    const ch = markup[i];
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
    else if (ch === ">" && depth === 0) return markup.slice(start, i + 1);
  }
  return null;
}

describe("controlled panels stay mounted with hidden while collapsed", () => {
  it.each([
    ["TaskBoard.svelte", "task-repo-sort-menu", "hidden={!repoSortMenu}"],
    ["TaskBoard.svelte", "task-add-repo-menu", "hidden={!addMenu}"],
    ["TaskBoard.svelte", "task-hidden-repository-rows", "hidden={!expanded}"],
    ["TaskBoard.svelte", "task-search-help", "hidden={!(initialized && showSearchHelp)}"],
    ["TaskBoard.svelte", "task-archive-dock", "hidden={!showArchive}"],
    ["TaskBoard.svelte", "task-suggest", "hidden={!(initialized && showSuggest)}"],
    ["TaskBoard.svelte", "task-organize", "hidden={!(initialized && showOrganize)}"],
    ["RepoTabBar.svelte", "repo-overflow-menu", "hidden={!overflowOpen}"],
    ["RepoTabBar.svelte", "recent-repositories-menu", "hidden={!recentsOpen}"],
    ["BranchList.svelte", "branch-create-menu", "hidden={!createMenuOpen}"],
    ["BranchTagCleanup.svelte", "branch-tag-cleanup-body", "hidden={!open}"],
    ["PolicyActivity.svelte", "policy-activity-body", "hidden={!open}"],
    ["HealthPanel.svelte", "health-agent-prompt-preview", "hidden={!agentPreviewOpen}"],
    ["files/FileTreePanel.svelte", "file-tree-filters", "hidden={!(filtersOpen && !contentMode)}"],
    ["TerminalPanel.svelte", "terminal-session-list", "hidden={!sessionListOpen}"],
    ["TerminalPanel.svelte", "terminal-launcher-menu", "hidden={!launcherMenuOpen}"],
    ["TerminalPillMenu.svelte", "terminal-pill-menu", "hidden={!open}"],
  ])("mounts #%s container in %s with %s", (file, id, hiddenAttr) => {
    const text = source(file);
    const idMatches = text.match(new RegExp(`\\bid="${id}"`, "g")) ?? [];
    expect(idMatches).toHaveLength(1);
    const tag = openingTagWithId(text, id);
    expect(tag).toBeTruthy();
    expect(tag).toContain(hiddenAttr);
  });

  it("keeps dynamic controlled containers mounted with hidden and no duplicate child IDs", () => {
    expect(source("TaskBoard.svelte")).toContain('class="rail-overlay" hidden={!railOpen}');
    expect(source("TaskArchive.svelte")).not.toMatch(/\bid="task-archive-dock"/);
    expect(source("TaskSuggestPanel.svelte")).not.toMatch(/\bid="task-suggest"/);
    expect(source("TaskOrganizePanel.svelte")).not.toMatch(/\bid="task-organize"/);
    expect(source("DiagnosticsModal.svelte")).toMatch(
      /id=\{`diagnostic-occurrences-\$\{groupDomId\(group\.key\)\}`\}[\s\S]*?hidden=\{!open\}/,
    );
    expect(source("AutomaticEnhancements.svelte")).toMatch(
      /<div id=\{settingsID\}[\s\S]*?hidden=\{!opened\}>/,
    );
    expect(source("TaskSearchField.svelte")).toMatch(
      /<ul id=\{listId\}[\s\S]*?hidden=\{!open\}>/,
    );
    expect(source("TerminalPill.svelte")).toContain('<div id="terminal-pill-menu" hidden></div>');
  });

  it("gates use:popover window listeners on active for every hidden-mounted popover", () => {
    expect(source("TaskBoard.svelte")).toContain("active: addMenu,");
    expect(source("TaskBoard.svelte")).toContain("active: railOpen,");
    expect(source("TaskBoard.svelte")).toContain("active: repoSortMenu,");
    expect(source("RepoTabBar.svelte")).toContain("active: recentsOpen,");
    expect(source("RepoTabBar.svelte")).toContain("active: overflowOpen && overflowUnits.length > 0,");
    expect(source("BranchList.svelte")).toContain("active: createMenuOpen,");
    expect(source("TerminalPanel.svelte")).toContain("active: launcherMenuOpen && mode === \"shell\",");
    expect(source("TerminalPillMenu.svelte")).toContain("active: open,");
  });

  it("renders unique hidden targets with zero focusable descendants when collapsed", () => {
    const searchHtml = render(TaskSearchField, {
      props: { id: "task-search", value: "", sources: { repo: [], owner: [], label: [] }, title: "", describedby: "" },
    }).body;
    expect(searchHtml).toContain('aria-controls="task-search-suggestions"');
    expect(searchHtml.match(/id="task-search-suggestions"/g)).toHaveLength(1);
    const searchPanel = searchHtml.match(/<ul[^>]*id="task-search-suggestions"[^>]*>([\s\S]*?)<\/ul>/);
    expect(searchPanel?.[0]).toContain("hidden");
    expect(searchPanel?.[1]).not.toMatch(/<(button|input|select|textarea|a\b)|tabindex="0"/i);

    const cleanupHtml = render(BranchTagCleanup).body;
    expect(cleanupHtml).toContain('aria-controls="branch-tag-cleanup-body"');
    expect(cleanupHtml.match(/id="branch-tag-cleanup-body"/g)).toHaveLength(1);
    const cleanupPanel = cleanupHtml.match(/<div[^>]*id="branch-tag-cleanup-body"[^>]*>([\s\S]*?)<\/div>/);
    expect(cleanupPanel?.[0]).toContain("hidden");
    expect(cleanupPanel?.[1]).not.toMatch(/<(button|input|select|textarea|a\b)|tabindex="0"/i);

    const policyHtml = render(PolicyActivity).body;
    expect(policyHtml).toContain('aria-controls="policy-activity-body"');
    expect(policyHtml.match(/id="policy-activity-body"/g)).toHaveLength(1);
    const policyPanel = policyHtml.match(/<div[^>]*id="policy-activity-body"[^>]*>([\s\S]*?)<\/div>/);
    expect(policyPanel?.[0]).toContain("hidden");
    expect(policyPanel?.[1]).not.toMatch(/<(button|input|select|textarea|a\b)|tabindex="0"/i);
  });
});

