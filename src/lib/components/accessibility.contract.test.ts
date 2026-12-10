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
      results.push(relative(here, full));
    }
  }
  return results.sort();
}

const modalComponents = collectSvelteFiles(here).filter((file) =>
  source(file).includes('aria-modal="true"'),
);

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

describe("modal Escape, IME, and scrim guard contract", () => {
  it("discovers all aria-modal components under src/lib/components", () => {
    expect(modalComponents.length).toBeGreaterThanOrEqual(20);
  });

  it.each(modalComponents)("%s handles Escape through isDialogEscape or isImeComposition", (file) => {
    const text = source(file);
    expect(text).toMatch(/\b(?:isDialogEscape|isImeComposition)\b/);
    // A component that uses isDialogEscape must not also check raw Escape directly.
    if (text.includes("isDialogEscape") && !text.includes("isImeComposition")) {
      expect(text).not.toMatch(/\.key\s*===\s*["']Escape["']/);
    }
  });

  it.each(modalComponents)("%s uses canonical gp-scrim bg-black/50 dimming", (file) => {
    const text = source(file);
    expect(text).toContain("gp-scrim");
    expect(text).toContain("bg-black/50");
    expect(text).not.toMatch(/gp-scrim[^\n]*bg-black\/(?:40|45)\b/);
  });

  it.each(modalComponents)("%s avoids unguarded raw target === currentTarget scrim click handlers", (file) => {
    const text = source(file);
    const hasRawTargetClick = /onclick=\{\([^)]*\)\s*=>[^}]*\.target\s*===\s*[^.]*\.currentTarget/.test(text);
    expect(hasRawTargetClick).toBe(false);
    // Any scrim with a click handler must pair it with a pointerdown guard.
    if (text.includes("createScrimGuard")) {
      expect(text).toContain("onpointerdown=");
      expect(text).toContain("onclick=");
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
