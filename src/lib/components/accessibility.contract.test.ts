import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

function walkSvelteFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      if (entry.name === "a11y") continue;
      out.push(...walkSvelteFiles(full));
    } else if (entry.isFile() && entry.name.endsWith(".svelte")) {
      out.push(relative(here, full).replace(/\\/g, "/"));
    }
  }
  return out.sort();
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

describe("shared composite ARIA primitives contract", () => {
  it.each([
    ["RepoTabBar.svelte", "AccessibleTabList", 'role="tablist"'],
    ["TerminalPanel.svelte", "AccessibleTabList", 'role="tablist"'],
    ["BranchList.svelte", "AccessibleTree", 'role="tree"'],
    ["files/FileTreePanel.svelte", "AccessibleTree", 'role="tree"'],
    ["pulse/PulseHeatmap.svelte", "AccessibleDataGrid", 'role="gridcell"'],
    ["pulse/PulsePunchCard.svelte", "AccessibleDataGrid", 'role="gridcell"'],
  ])("migrates %s to %s with zero local %s markup", (file, primitive, forbiddenRole) => {
    const text = source(file);
    expect(text).toContain(primitive);
    expect(text).not.toContain(forbiddenRole);
  });

  it("forbids raw role=gridcell anywhere outside src/lib/components/a11y/", () => {
    const offenders = walkSvelteFiles(here).filter((file) =>
      /(?<!\[)\brole="gridcell"/.test(source(file)),
    );
    expect(offenders).toEqual([]);
  });

  it("forbids adding new raw role=tablist or role=tree outside src/lib/components/a11y/", () => {
    // Frozen legacy allowlist for pre-existing components not yet migrated.
    // Entries may only be REMOVED as components migrate to AccessibleTabList /
    // AccessibleTree — never add new components here.
    const legacyTablistFiles = new Set([
      "AgentInbox.svelte",
      "BrowserElementPicker.svelte",
      "DiffFileRail.svelte",
      "FileViewer.svelte",
      "GitHubPanel.svelte",
      "KeybindingsSettings.svelte",
      "RepoMapPanel.svelte",
      "SettingsModal.svelte",
      "SidebarViewSwitch.svelte",
      "TaskBoard.svelte",
      "TaskEditor.svelte",
      "ViewSectionTabs.svelte",
      "github/PullRequestDetail.svelte",
    ]);
    const legacyTreeFiles = new Set(["RepoMapPanel.svelte"]);

    const allFiles = walkSvelteFiles(here);
    const newTablistOffenders = allFiles.filter(
      (file) => !legacyTablistFiles.has(file) && /(?<!\[)\brole="tablist"/.test(source(file)),
    );
    const newTreeOffenders = allFiles.filter(
      (file) => !legacyTreeFiles.has(file) && /(?<!\[)\brole="tree"/.test(source(file)),
    );

    expect(newTablistOffenders).toEqual([]);
    expect(newTreeOffenders).toEqual([]);
  });
});

