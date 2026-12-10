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
    } else if (entry.isFile() && entry.name.endsWith(".svelte")) {
      results.push(full);
    }
  }
  return results;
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

describe("disclosure-trigger aria-controls contract", () => {
  // Always-mounted targets (tablist `role="tab"` panels, `hidden={!open}`
  // wrappers, and always-open dialog comboboxes) may bind raw `aria-controls=`
  // because their target ID stays in the DOM. Every conditionally mounted
  // `{#if open}` panel MUST use `disclosureTriggerAttrs` from `src/lib/ui/disclosure.ts`
  // so collapsed triggers omit `aria-controls` (WCAG 2.2 SC 4.1.2).
  const ALWAYS_MOUNTED_RAW_ARIA_CONTROLS = new Map<string, readonly string[]>([
    ["CommandPalette.svelte", ["aria-controls={listboxId}"]],
    ["FileViewer.svelte", ["aria-controls={EDITOR_PANE_ID}"]],
    ["SettingsModal.svelte", ['aria-controls="settings-panel-{entry.id}"']],
    ["SidebarViewSwitch.svelte", ['aria-controls={props["aria-controls"]}']],
    ["TaskAgentPanel.svelte", ['aria-controls="task-agent-launch"']],
    ["TaskBoard.svelte", ["aria-controls={TASK_EDITOR_PANE_ID}"]],
    [
      "TaskEditor.svelte",
      [
        'aria-controls={props["aria-controls"]}',
        'aria-controls="task-assist-body-{id}"',
        'aria-controls="task-logs-body-{id}"',
      ],
    ],
    ["TerminalPanel.svelte", ["aria-controls={`terminal-pane-${tab.id}`}"]],
    ["ViewSectionTabs.svelte", ['aria-controls={props["aria-controls"]}']],
  ]);

  const MIGRATED_DISCLOSURE_COMPONENTS = [
    "TaskBoard.svelte",
    "RepoTabBar.svelte",
    "BranchList.svelte",
    "BranchTagCleanup.svelte",
    "PolicyActivity.svelte",
    "HealthPanel.svelte",
    "files/FileTreePanel.svelte",
    "TerminalPill.svelte",
    "TerminalPanel.svelte",
    "DockHeader.svelte",
    "DiagnosticsModal.svelte",
    "AutomaticEnhancements.svelte",
    "TaskSearchField.svelte",
    "WorkView.svelte",
    "ViewTabBar.svelte",
    "TerminalPillMenu.svelte",
    "PageSearch.svelte",
    "AgentCommitMenu.svelte",
    "../desktop/StatusPopover.svelte",
  ] as const;

  it("forbids raw aria-controls= on conditionally mounted panels", () => {
    const roots = [here, join(here, "..", "desktop")];
    const violations: string[] = [];

    for (const root of roots) {
      for (const file of collectSvelteFiles(root)) {
        const rel = relative(here, file).replaceAll("\\", "/");
        const allowed = ALWAYS_MOUNTED_RAW_ARIA_CONTROLS.get(rel) ?? [];
        const text = readFileSync(file, "utf8");
        const matches = text.match(/aria-controls=(?:"[^"]*"|\{`[^`]*`\}|\{[^}]+\})/g) ?? [];

        for (const match of matches) {
          if (!allowed.includes(match)) {
            violations.push(`${rel}: unexpected raw ${match} — use disclosureTriggerAttrs()`);
          }
        }
      }
    }

    expect(violations).toEqual([]);
  });

  it.each(MIGRATED_DISCLOSURE_COMPONENTS)(
    "routes disclosure triggers in %s through disclosureTriggerAttrs",
    (file) => {
      const text = source(file);
      expect(text).toContain("disclosureTriggerAttrs");
      expect(text).toMatch(/\{\.\.\.disclosureTriggerAttrs\(/);
    },
  );
});
