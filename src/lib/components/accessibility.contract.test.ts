import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, relative } from "node:path";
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

function walkSvelteFiles(dir: string): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = join(dir, entry.name);
    if (entry.isDirectory()) {
      files.push(...walkSvelteFiles(full));
    } else if (entry.isFile() && entry.name.endsWith(".svelte")) {
      files.push(full);
    }
  }
  return files.sort();
}

interface AriaControlsOccurrence {
  file: string;
  line: number;
  value: string;
}

function extractAriaControls(file: string, content: string): AriaControlsOccurrence[] {
  // Strip HTML comments while preserving newlines so line numbers remain accurate.
  const stripped = content.replace(/<!--[\s\S]*?-->/g, (m) => m.replace(/[^\n]/g, " "));
  const results: AriaControlsOccurrence[] = [];
  const token = "aria-controls=";
  let index = 0;

  while ((index = stripped.indexOf(token, index)) !== -1) {
    const start = index + token.length;
    const line = stripped.slice(0, index).split("\n").length;
    const opener = stripped[start];
    let end = start;

    if (opener === '"' || opener === "'") {
      end = stripped.indexOf(opener, start + 1);
      end = end === -1 ? stripped.length : end + 1;
    } else if (opener === "{") {
      let depth = 0;
      for (let i = start; i < stripped.length; i++) {
        const ch = stripped[i];
        if (ch === "{") depth++;
        else if (ch === "}") {
          depth--;
          if (depth === 0) {
            end = i + 1;
            break;
          }
        }
      }
      if (end === start) end = stripped.length;
    }

    results.push({ file, line, value: stripped.slice(start, end) });
    index = end;
  }

  return results;
}

/**
 * Unconditional `aria-controls` bindings whose controlled target is permanently
 * mounted in the DOM (e.g. toggled via `hidden` rather than `{#if}`), or is a
 * tab/combobox/prop-forwarding helper whose target panel is always present.
 *
 * Every other `aria-controls` binding in `src/lib/components/` must include a
 * conditional `undefined` branch (`open ? id : undefined`) so Svelte removes
 * the attribute while the controlled element is unmounted (WCAG 2.2 SC 4.1.2).
 */
const PERMANENTLY_MOUNTED_ARIA_CONTROLS = new Set<string>([
  // Permanently mounted `hidden` containers:
  'TaskAgentPanel.svelte::"task-agent-launch"',
  'TaskEditor.svelte::"task-assist-body-{id}"',
  'TaskEditor.svelte::"task-logs-body-{id}"',
  // Always-mounted tab panels & open-only modal combobox listbox:
  "CommandPalette.svelte::{listboxId}",
  "FileViewer.svelte::{EDITOR_PANE_ID}",
  'SettingsModal.svelte::"settings-panel-{entry.id}"',
  "TaskBoard.svelte::{TASK_EDITOR_PANE_ID}",
  "TerminalPanel.svelte::{`terminal-pane-${tab.id}`}",
  // Tablist helpers forwarding `aria-controls` from tab prop builders:
  'SidebarViewSwitch.svelte::{props["aria-controls"]}',
  'TaskEditor.svelte::{props["aria-controls"]}',
  'ViewSectionTabs.svelte::{props["aria-controls"]}',
]);

describe("aria-controls target-existence contract", () => {
  it("guards every conditionally mounted aria-controls binding with an undefined branch", () => {
    const violations: string[] = [];
    const seenAllowlisted = new Set<string>();

    for (const fullPath of walkSvelteFiles(here)) {
      const relPath = relative(here, fullPath).replaceAll("\\", "/");
      const text = readFileSync(fullPath, "utf8");
      for (const hit of extractAriaControls(relPath, text)) {
        const key = `${hit.file}::${hit.value}`;
        if (PERMANENTLY_MOUNTED_ARIA_CONTROLS.has(key)) {
          seenAllowlisted.add(key);
          continue;
        }
        const hasUndefinedBranch = hit.value.startsWith("{") && /:\s*undefined\b/.test(hit.value);
        if (!hasUndefinedBranch) {
          violations.push(`${hit.file}:${hit.line} aria-controls=${hit.value}`);
        }
      }
    }

    expect(violations).toEqual([]);
    expect([...PERMANENTLY_MOUNTED_ARIA_CONTROLS].filter((k) => !seenAllowlisted.has(k))).toEqual([]);
  });
});
