import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { buildAccessibleName, containsVisibleLabel } from "../ui/accessibleName";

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

describe("accessible-name helper (WCAG 2.2 SC 2.5.3)", () => {
  it("leads with the trimmed visible label and joins context with a comma", () => {
    expect(buildAccessibleName("  Copy prompt  ", "  coverage agent  ")).toBe(
      "Copy prompt, coverage agent",
    );
    expect(buildAccessibleName("Turns", "agent turn checkpoints")).toBe(
      "Turns, agent turn checkpoints",
    );
    expect(buildAccessibleName("+20", "expand context above hunk")).toBe(
      "+20, expand context above hunk",
    );
  });

  it("normalizes internal whitespace and omits empty context", () => {
    expect(buildAccessibleName("Open   Diagnostics", "")).toBe("Open Diagnostics");
    expect(buildAccessibleName("Open Diagnostics", "   ")).toBe("Open Diagnostics");
    expect(buildAccessibleName("Open Diagnostics", null)).toBe("Open Diagnostics");
    expect(buildAccessibleName("Open Diagnostics")).toBe("Open Diagnostics");
    expect(buildAccessibleName("   ", "choose repository")).toBe("choose repository");
  });

  it("checks visible label containment case-insensitively with whitespace normalization", () => {
    expect(containsVisibleLabel("Copy prompt, health agent", "Copy prompt")).toBe(true);
    expect(containsVisibleLabel("Open Diagnostics, 99+ errors", "99+")).toBe(true);
    expect(containsVisibleLabel("Changed 12", "  changed   12 ")).toBe(true);
    expect(containsVisibleLabel("Waylode, choose repository", "WAYLODE")).toBe(true);
    expect(containsVisibleLabel("Turn checkpoints", "Turns")).toBe(false);
    expect(containsVisibleLabel("12 changed", "Changed 12")).toBe(false);
    expect(containsVisibleLabel("Open Diagnostics", "")).toBe(true);
  });
});

describe("label-in-name contract across interactive controls", () => {
  it("computes CommandPalette option names from native text without conflicting aria-label", () => {
    const text = source("CommandPalette.svelte");
    const optionMatch = text.match(/<button id=\{`\$\{idp\}-option-\$\{i\}`\}[\s\S]*?<\/button>/);
    expect(optionMatch, "CommandPalette option button not found").not.toBeNull();
    const optionMarkup = optionMatch![0];
    expect(optionMarkup).toContain('role="option"');
    expect(optionMarkup).not.toContain("aria-label={cmd.label}");
    expect(optionMarkup).not.toContain("aria-describedby=");
    expect(optionMarkup).toContain('<span class="palette-icon" aria-hidden="true">');
    expect(optionMarkup).toContain('<ArrowRight size={13} aria-hidden="true" />');
  });

  it("preserves visible labels in StatusPopover repository switcher and metric buttons", () => {
    const text = source("../desktop/StatusPopover.svelte");
    expect(text).toContain('import { buildAccessibleName } from "../ui/accessibleName";');
    expect(text).toContain(
      'aria-label={buildAccessibleName(card?.repository ?? "Waylode", "choose repository")}',
    );
    expect(text).toContain('aria-label={`${metric.label} ${metric.value ?? "Unknown"}`}');
    expect(text).not.toContain('aria-label="Choose repository"');
    expect(text).not.toContain('aria-label={`${metric.value ?? "Unknown"} ${metric.label.toLowerCase()}`}');
  });

  it("preserves visible labels in DiffViewer Turns toggle and unified/split hunk expand buttons", () => {
    const text = source("DiffViewer.svelte");
    expect(text).toContain('import { buildAccessibleName } from "../ui/accessibleName";');
    expect(text).toContain('aria-label={buildAccessibleName("Turns", "agent turn checkpoints")}');
    expect(text).not.toContain('aria-label="Turn checkpoints"');
    expect(text).not.toContain('aria-label="Expand context above hunk"');
    expect(text).not.toContain('aria-label="Expand context below hunk"');
    const aboveMatches = text.match(
      /aria-label=\{buildAccessibleName\(`\+\$\{Math\.min\(CONTEXT_EXPAND_STEP, hunkMeta\.canExpandAbove\)\}`, "expand context above hunk"\)\}/g,
    );
    const belowMatches = text.match(
      /aria-label=\{buildAccessibleName\(`\+\$\{hunkMeta\.canExpandBelowCount !== null \? Math\.min\(CONTEXT_EXPAND_STEP, hunkMeta\.canExpandBelowCount\) : CONTEXT_EXPAND_STEP\}`, "expand context below hunk"\)\}/g,
    );
    expect(aboveMatches?.length).toBe(2);
    expect(belowMatches?.length).toBe(2);
  });

  it("includes the visible error badge count in App Diagnostics button aria-label", () => {
    const text = source("../../App.svelte");
    expect(text).toContain('import { buildAccessibleName } from "./lib/ui/accessibleName";');
    expect(text).toContain("let diagnosticsButtonLabel = $derived(");
    expect(text).toContain('buildAccessibleName(\n          "Open Diagnostics",');
    expect(text).toContain("aria-label={diagnosticsButtonLabel}");
    expect(text).toContain('data-waylode-protected="true"');
  });

  it("leads with visible labels in CoverageAgentPrompt and HealthPanel action buttons", () => {
    const coverage = source("CoverageAgentPrompt.svelte");
    expect(coverage).toContain('import { buildAccessibleName } from "../ui/accessibleName";');
    expect(coverage).toContain(
      "aria-label={buildAccessibleName(actionLabel, `run in ${PROVIDER_LABELS[launcher]}`)}",
    );
    expect(coverage).toContain(
      'aria-label={copied ? buildAccessibleName("Copied", "coverage agent prompt") : buildAccessibleName("Copy prompt", "coverage agent")}',
    );

    const health = source("HealthPanel.svelte");
    expect(health).toContain('import { buildAccessibleName } from "../ui/accessibleName";');
    expect(health).toContain(
      'aria-label={agentCopied ? buildAccessibleName("Copied", "health agent prompt") : buildAccessibleName("Copy prompt", "health agent")}',
    );
  });

  it("preserves visible labels for child row actions in AgentsView via rowActions", () => {
    const agentsView = source("AgentsView.svelte");
    expect(agentsView).toContain("aria-label={action.ariaLabel}");

    const rowActions = source("../agents/rowActions.ts");
    expect(rowActions).toContain('import { buildAccessibleName } from "../ui/accessibleName";');
    expect(rowActions).toContain("`Show parent terminal for ${parent.session}`");
    expect(rowActions).toContain("`Open parent task for ${parent.session}`");
  });
});
