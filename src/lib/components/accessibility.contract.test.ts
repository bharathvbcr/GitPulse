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

describe("shared form primitives and accessible control labels", () => {
  it("FormField enforces Named | Anonymous labeling with $props.id() and aria-describedby", () => {
    const text = source("FormField.svelte");
    expect(text).toContain("type Named = {");
    expect(text).toContain("type Anonymous = {");
    expect(text).toContain("const uid = $props.id();");
    expect(text).toContain("for={fieldId}");
    expect(text).toContain("id={descriptionId}");
    expect(text).toContain('class="sr-only"');
  });

  it("SettingRow pairs a clickable <label for> and description with $props.id()", () => {
    const text = source("SettingRow.svelte");
    expect(text).toContain("const uid = $props.id();");
    expect(text).toContain("for={rowId}");
    expect(text).toContain("id={descriptionId}");
  });

  it("TerminalSettingsSection uses SettingRow and Slider with no raw range input", () => {
    const text = source("settings/TerminalSettingsSection.svelte");
    expect(text).toContain('import SettingRow from "../SettingRow.svelte";');
    expect(text).toContain('import Slider from "../Slider.svelte";');
    expect(text).toContain('<SettingRow\n      label="Default new tab"');
    expect(text).toContain('<Slider\n      label="Terminal font size"');
    expect(text).toContain("format={(n) => `${n}px`}");
    expect(text).not.toContain('type="range"');
  });

  it("multi-field forms provide persistent visible labels through FormField", () => {
    const worktrees = source("WorktreesPanel.svelte");
    expect(worktrees).toContain('<FormField label="Worktree path">');
    expect(worktrees).toContain('<FormField label="New branch"');
    expect(worktrees).toContain('<FormField label="Start point"');
    expect(worktrees).toContain('<FormField label="Sparse checkout paths">');

    const profiles = source("settings/ProfilesSettingsSection.svelte");
    expect(profiles).toContain('<FormField label="Profile name">');
    expect(profiles).toContain('<FormField label="Exported profile JSON">');
    expect(profiles).toContain('<FormField label="Import profile JSON">');

    const claude = source("ManviClaudeModel.svelte");
    expect(claude).toContain('import FormField from "./FormField.svelte";');
    expect(claude).toContain("Anthropic API key");

    const mods = source("settings/ModsSettingsSection.svelte");
    expect(mods).toContain('<FormField label="Mod source"');

    const keybindings = source("KeybindingsSettings.svelte");
    expect(keybindings).toContain('<FormField label="Config JSON to import">');
    expect(keybindings).toContain("aria-label={`Record shortcut for ${entry.label}`}");
  });

  it("compact single-field search, modal, task, and editor controls expose programmatic labels", () => {
    expect(source("BranchList.svelte")).toContain('aria-label="Filter branches"');
    expect(source("ShortcutsModal.svelte")).toContain('aria-label="Search keyboard shortcuts"');
    expect(source("TaskRelations.svelte")).toContain('aria-label="New checklist item"');
    expect(source("TaskRelations.svelte")).toContain('aria-label="Search tasks to link"');
    expect(source("PromptModal.svelte")).toContain("aria-label={options.title}");
    expect(source("files/CodeViewer.svelte")).toContain('aria-label={filePath ? `Edit ${filePath}` : "File editor"}');
  });
});
