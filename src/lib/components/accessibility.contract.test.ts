import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const here = dirname(fileURLToPath(import.meta.url));
const source = (path: string) => readFileSync(join(here, path), "utf8");

function listSvelteFiles(dir: string, prefix = ""): string[] {
  const results: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const rel = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) {
      results.push(...listSvelteFiles(join(dir, entry.name), rel));
    } else if (entry.name.endsWith(".svelte")) {
      results.push(rel);
    }
  }
  return results;
}

const MIGRATED_MODALS = [
  "BranchCleanupModal.svelte",
  "CloneModal.svelte",
  "CommandPalette.svelte",
  "CrashReportDialog.svelte",
  "DiagnosticsModal.svelte",
  "MergeBranchDialog.svelte",
  "NativeNotificationBridgeView.svelte",
  "PolicyActivity.svelte",
  "PromptModal.svelte",
  "QuickEnhanceSheet.svelte",
  "RebaseModal.svelte",
  "SettingsModal.svelte",
  "ShortcutsModal.svelte",
  "TaskActionDialog.svelte",
  "TaskHandoffSheet.svelte",
  "TaskMergeDialog.svelte",
  "forge/ForgeImportModal.svelte",
  "onboarding/SetupWizard.svelte",
  "settings/WorkspaceImportModal.svelte",
  "pulse/PulseExportModal.svelte",
] as const;

function extractDialogOpenTag(sourceText: string): string | null {
  const start = sourceText.indexOf("<Dialog");
  if (start === -1) return null;
  let depth = 0;
  let quote: string | null = null;
  for (let i = start + "<Dialog".length; i < sourceText.length; i += 1) {
    const ch = sourceText[i];
    if (quote) {
      if (ch === "\\" && i + 1 < sourceText.length) {
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
    } else if (ch === "{") {
      depth += 1;
    } else if (ch === "}") {
      depth = Math.max(0, depth - 1);
    } else if (ch === ">" && depth === 0) {
      return sourceText.slice(start, i + 1);
    }
  }
  return null;
}

describe("modal accessible-name and Dialog shell contract", () => {
  it("routes every aria-modal surface through Dialog.svelte (no hand-rolled modal shells)", () => {
    const dialogSource = source("Dialog.svelte");
    expect(dialogSource).toContain('aria-modal="true"');
    expect(dialogSource).toContain("aria-labelledby={labelledBy}");

    // ProductTour.svelte is a hybrid floating coachmark that toggles between non-modal live steps
    // (anchored to target elements at LAYERS.TOUR) and centered modal steps via `aria-modal={!live}`.
    const ALLOWED_NON_DIALOG_MODAL = new Set(["Dialog.svelte", "onboarding/ProductTour.svelte"]);
    const offenders: string[] = [];
    for (const file of listSvelteFiles(here)) {
      if (ALLOWED_NON_DIALOG_MODAL.has(file)) continue;
      const text = source(file);
      // Exclude DOM querySelector strings (e.g. CommandPalette checking if another modal is open).
      const withoutQuery = text.replace(/\[aria-modal=(?:"true"|'true')\]/g, "");
      // Catch literal and expression-valued aria-modal attributes (e.g. aria-modal="true" or aria-modal={true}).
      if (/\baria-modal\s*=/.test(withoutQuery)) offenders.push(file);
    }
    expect(offenders).toEqual([]);
  });

  it.each(MIGRATED_MODALS)(
    "%s delegates its modal shell to Dialog.svelte without local scrim or trapFocus and supplies an accessible name",
    (file) => {
      const text = source(file);
      expect(text).toMatch(/import Dialog from ["'](?:\.\/|\.\.\/)Dialog\.svelte["']/);
      const dialogTag = extractDialogOpenTag(text);
      expect(dialogTag, `${file} must render <Dialog ...>`).not.toBeNull();
      expect(text).not.toContain("gp-scrim");
      expect(text).not.toContain("use:trapFocus");

      const tag = dialogTag ?? "";
      const hasTitleSnippet = /\{#snippet title\(\)\}/.test(text);
      const hasTitleProp = /\btitle\s*=/.test(tag);
      const hasAriaLabel = /\bariaLabel\s*=/.test(tag);
      const titleIdMatch = /\btitleId\s*=\s*(?:"([^"]+)"|'([^']+)')/.exec(tag);
      const hasDynamicTitleId = /\btitleId\s*=\s*\{/.test(tag);
      const hasTitleId = Boolean(titleIdMatch || hasDynamicTitleId);

      // If a chromeless or headerless dialog relies solely on titleId, verify the referenced id exists in the component.
      if (titleIdMatch && !hasTitleSnippet && !hasTitleProp && !hasAriaLabel) {
        const referencedId = titleIdMatch[1] ?? titleIdMatch[2];
        expect(text, `${file} references titleId="${referencedId}" without a matching id element`).toMatch(
          new RegExp(`\\bid\\s*=\\s*(?:"${referencedId}"|'${referencedId}')`),
        );
      }

      const hasAccessibleName = hasTitleSnippet || hasTitleProp || hasTitleId || hasAriaLabel;
      expect(hasAccessibleName, `${file} must pass title, titleId, or ariaLabel to Dialog`).toBe(true);
    },
  );

  it.each([
    ["CloneModal.svelte", "clone-modal-title"],
    ["RebaseModal.svelte", "rebase-modal-title"],
    ["CommandPalette.svelte", "command-palette-title"],
    ["SettingsModal.svelte", "settings-modal-title"],
    ["QuickEnhanceSheet.svelte", "quick-enhance-title"],
    ["BranchCleanupModal.svelte", "deadbranch-title"],
  ])("gives %s a stable titleId (%s) wired through Dialog", (file, titleId) => {
    const text = source(file);
    expect(text).toContain(`titleId="${titleId}"`);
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
