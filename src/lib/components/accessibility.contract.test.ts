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

describe("label-in-name and badged icon-button contracts (WCAG 2.5.3)", () => {
  it("uses extendVisibleLabel for contextual action buttons across audited surfaces", () => {
    expect(source("CoverageAgentPrompt.svelte")).toContain('extendVisibleLabel(actionLabel, `in ${PROVIDER_LABELS[launcher]}`)');
    expect(source("CoverageAgentPrompt.svelte")).toContain('extendVisibleLabel("Copy prompt", "for coverage agent")');
    expect(source("HealthPanel.svelte")).toContain('extendVisibleLabel("Copy prompt", "for health agent")');
    expect(source("DiffViewer.svelte")).toContain('extendVisibleLabel("Turns",');
    expect(source("AgentsView.svelte")).toContain('extendVisibleLabel("Starting…", action.target.session)');
    expect(source("TaskEditor.svelte")).toContain('extendVisibleLabel(copyAgentLabel, "task packet")');
    expect(source("TaskEditor.svelte")).toContain('extendVisibleLabel("Copy logs",');
  });

  it("uses badgedIconLabel and hides count badge spans with aria-hidden in App and TaskBoard", () => {
    const app = readFileSync(join(here, "../../App.svelte"), "utf8");
    expect(app).toContain('badgedIconLabel("Open Diagnostics", diagnosticErrorCount, "error")');
    expect(app).toMatch(/diagnosticErrorCount > 99 \? "99\+" : diagnosticErrorCount/);
    const diagBtn = app.slice(app.indexOf('badgedIconLabel("Open Diagnostics"'), app.indexOf("</button>", app.indexOf('badgedIconLabel("Open Diagnostics"')));
    expect(diagBtn).toContain('aria-hidden="true"');

    const board = source("TaskBoard.svelte");
    expect(board).toContain('badgedIconLabel("Inbox", unreadError ? 0 : unread, "unread notification")');
    expect(board).toContain('badgedIconLabel("Archive", archivedCount, "archived task")');
    expect(board).toContain('<span class="gp-attention-badge bg-accent text-onAccent!" aria-hidden="true">{unread}</span>');
    expect(board).toContain('<span class="tally" aria-hidden="true">{archivedCount}</span>');
  });

  it("lets CommandPalette options derive their accessible name from natural text content", () => {
    const palette = source("CommandPalette.svelte");
    expect(palette).not.toContain("aria-label={cmd.label}");
    expect(palette).not.toContain('aria-describedby={`${idp}-description-${i}`}');
  });
});
