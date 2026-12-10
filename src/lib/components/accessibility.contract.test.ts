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

describe("label-in-name contract", () => {
  it("aligns CoverageAgentPrompt button aria-labels with visible text", () => {
    const text = source("CoverageAgentPrompt.svelte");
    expect(text).toContain('aria-label={`${actionLabel} in ${PROVIDER_LABELS[launcher]}`}');
    expect(text).toContain('aria-label={copied ? "Copied coverage agent prompt" : "Copy prompt for coverage agent"}');
  });

  it("aligns HealthPanel copy button aria-label with visible text", () => {
    const text = source("HealthPanel.svelte");
    expect(text).toContain('aria-label={agentCopied ? "Copied health agent prompt" : "Copy prompt for health agent"}');
  });

  it("aligns DiffViewer Turns button aria-label with visible text", () => {
    const text = source("DiffViewer.svelte");
    expect(text).toContain('aria-label="Turns checkpoints"');
    expect(text).not.toContain('aria-label="Turn checkpoints"');
  });

  it("aligns AgentsView busy Starting… aria-label with visible text", () => {
    const text = source("AgentsView.svelte");
    expect(text).toContain('aria-label={isStarting ? `Starting… ${action.ariaLabel}` : action.ariaLabel}');
  });

  it("aligns TaskEditor copy button aria-labels with visible text", () => {
    const text = source("TaskEditor.svelte");
    expect(text).toContain('aria-label={copying ? "Copying… task for an AI agent" : copied ? "Copied task for an AI agent" : "Copy for agent — task packet"}');
    expect(text).toContain('aria-label="Copy logs (raw)"');
  });

  it("derives CommandPalette option accessible names from visible content without aria-label override", () => {
    const text = source("CommandPalette.svelte");
    expect(text).not.toContain("aria-label={cmd.label}");
    expect(text).not.toContain('aria-describedby={`${idp}-description-${i}`}');
    expect(text).toContain('<span class="palette-icon" aria-hidden="true">');
    expect(text).toContain('<ArrowRight size={13} aria-hidden="true" />');
  });

  it("hides numeric count badges with aria-hidden while announcing counts in Diagnostics, Inbox, and Archive aria-labels", () => {
    const app = source("../../App.svelte");
    expect(app).toContain('aria-label={diagnosticErrorCount > 0 ? `Open Diagnostics, ${diagnosticErrorCount} ${diagnosticErrorCount === 1 ? "error" : "errors"}` : "Open Diagnostics"}');
    expect(app).toMatch(/\{#if diagnosticErrorCount > 0\}\s*<span\s+aria-hidden="true"/);

    const board = source("TaskBoard.svelte");
    expect(board).toContain('aria-label={!unreadError && unread > 0 ? `Inbox, ${unread} unread` : "Inbox"}');
    expect(board).toContain('<span class="gp-attention-badge bg-accent text-onAccent!" aria-hidden="true">{unread}</span>');
    expect(board).toContain('aria-label={archivedCount > 0 ? `Archive, ${archivedCount} archived` : "Archive"}');
    expect(board).toContain('<span class="tally" aria-hidden="true">{archivedCount}</span>');
  });
});
