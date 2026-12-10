import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

function collectSvelteFiles(dir: string): string[] {
  const results: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...collectSvelteFiles(full));
    } else if (entry.name.endsWith(".svelte")) {
      results.push(relative(here, full).replaceAll("\\", "/"));
    }
  }
  return results.sort();
}

describe("modal accessible-name contract", () => {
  it.each([
    ["CommandPalette.svelte", "command-palette-title"],
    ["SettingsModal.svelte", "settings-modal-title"],
    ["QuickEnhanceSheet.svelte", "quick-enhance-title"],
    ["BranchCleanupModal.svelte", "deadbranch-title"],
  ])("gives %s a title referenced by its dialog", (file, titleId) => {
    const text = source(file);
    expect(text).toContain(`aria-labelledby="${titleId}"`);
    expect(text).toContain(`id="${titleId}"`);
  });

  it.each([
    "PolicyActivity.svelte",
    "PromptModal.svelte",
    "CloneModal.svelte",
    "MergeBranchDialog.svelte",
    "RebaseModal.svelte",
    "TaskActionDialog.svelte",
    "TaskMergeDialog.svelte",
    "settings/WorkspaceImportModal.svelte",
    "CrashReportDialog.svelte",
    "NativeNotificationBridgeView.svelte",
  ])("renders standard modal %s through Dialog.svelte", (file) => {
    const text = source(file);
    expect(text).toMatch(/import Dialog from ["']\.\.?\/Dialog\.svelte["'];/);
    expect(text).toContain("<Dialog");
    expect(text).not.toContain('aria-modal="true"');
  });

  it("requires every aria-modal=\"true\" component to use Dialog.svelte or use:modalShell with gp-scrim-modal", () => {
    const modalFiles = collectSvelteFiles(here).filter((file) =>
      source(file).includes('aria-modal="true"'),
    );
    expect(modalFiles.length).toBeGreaterThan(0);

    for (const file of modalFiles) {
      const text = source(file);
      expect(text, `${file} must use gp-scrim`).toContain("gp-scrim");
      expect(text, `${file} must use the canonical gp-scrim-modal class`).toContain("gp-scrim-modal");
      if (file === "Dialog.svelte") {
        expect(text, "Dialog.svelte must delegate to modalShell").toContain("modalShell(");
      } else {
        expect(text, `${file} must attach use:modalShell`).toContain("use:modalShell");
      }
    }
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
