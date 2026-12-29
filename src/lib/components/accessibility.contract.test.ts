// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parse } from "svelte/compiler";
import { describe, expect, it } from "vitest";
import { wallClockBudget } from "../testing/wallClock";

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

describe("diff viewer ARIA grid and roving tabindex contract", () => {
  it("exposes ARIA grid semantics, hidden column headers, and row/gridcell roles in unified and split views", () => {
    const diff = source("DiffViewer.svelte");
    const vlist = source("VirtualList.svelte");
    expect(diff).toContain('listRole="grid"');
    expect(diff).toContain("ariaRowCount={lines.length + 1}");
    expect(diff).toContain("ariaRowCount={splitRows.length + 1}");
    expect(diff).toContain("ariaColCount={5}");
    expect(diff).toContain("ariaColCount={8}");
    expect(diff).toContain('<div role="rowgroup" class="sr-only select-none">');
    expect(diff).toContain('<span role="columnheader" class="block">Old line</span>');
    expect(diff).toContain('<span role="columnheader" class="block">New line</span>');
    expect(diff).toContain('<span role="columnheader" class="block">Change</span>');
    expect(diff).toContain('<span role="columnheader" class="block">Code</span>');
    expect(diff).toContain('role="row"');
    expect(diff).toContain("aria-rowindex={index + 2}");
    expect(diff).toContain("aria-rowindex={rowIndex + 2}");
    expect(diff).toContain('role="gridcell"');
    expect(vlist).toContain("aria-rowcount={isGrid ? ariaRowCount : undefined}");
    expect(vlist).toContain("aria-colcount={isGrid ? ariaColCount : undefined}");
    expect(vlist).toContain("activeRowIndex?: number | null");
  });

  it("exposes aria-pressed, contextual labels, sr-only change markers, selection toolbar, and staging failure reporting", () => {
    const diff = source("DiffViewer.svelte");
    expect(diff).toContain("aria-pressed={selected}");
    expect(diff).toContain("data-diff-stage-box");
    expect(diff).toContain('<span aria-hidden="true">{signChar}</span>{#if signLabel}<span class="sr-only select-none">{signLabel}</span>{/if}');
    expect(diff).toContain('role="toolbar"');
    expect(diff).toContain('aria-label="Selected diff lines"');
    expect(diff).toContain('data-testid="diff-staging-status"');
    expect(diff).toContain("reportFailure(outcome, failurePrefix)");
    expect(diff).toContain("announceStaging(");
    expect(diff).toContain("tabindex={rowTabIndex(");
    expect(diff).toContain("tabindex={controlTabIndex(");
  });
});

describe("form-control names", () => {
  type Node = Record<string, unknown> & { type: string; start: number; end: number };
  const CONTROLS = new Set(["input", "select", "textarea"]);
  const elementName = (node: Node) => (node.type === "RegularElement" ? String(node.name) : "");

  /**
   * Controls named by neither an `aria-label`, an `aria-labelledby`, a `<label>`
   * around them nor a `<label for>`. A placeholder does not count: it vanishes as
   * soon as something is typed. A spread attribute may carry the name.
   */
  function unnamedControls(text: string): string[] {
    const labelTargets = new Set<string>();
    const unlabelled: { tag: string; line: number; id: string | undefined }[] = [];

    const visit = (value: unknown, inLabel: boolean): void => {
      if (Array.isArray(value)) return value.forEach((item) => visit(item, inLabel));
      if (!value || typeof value !== "object") return;
      const node = value as Node;
      const tag = elementName(node);
      if (tag) {
        const attributes = node.attributes as Node[];
        const written = (name: string) => {
          const attribute = attributes.find((a) => a.type === "Attribute" && a.name === name);
          // `{id}`, `id={id}` and `id="x"` all reduce to what stands for the value.
          return attribute && text.slice(attribute.start, attribute.end).replace(/^[\w-]+=/, "").replace(/^["{]+|["}]+$/g, "");
        };
        if (tag === "label") {
          const target = written("for");
          if (target) labelTargets.add(target);
        }
        const exempt =
          inLabel ||
          written("type") === "hidden" ||
          written("aria-hidden") === "true" ||
          Boolean(written("aria-label")) ||
          Boolean(written("aria-labelledby")) ||
          attributes.some((a) => a.type === "SpreadAttribute");
        if (CONTROLS.has(tag) && !exempt) {
          unlabelled.push({ tag, line: text.slice(0, node.start).split("\n").length, id: written("id") });
        }
      }
      for (const child of Object.values(node)) visit(child, inLabel || tag === "label");
    };
    visit(parse(text, { modern: true }).fragment, false);

    return unlabelled
      .filter(({ id }) => !id || !labelTargets.has(id))
      .map(({ tag, line }) => `${line} <${tag}>`);
  }

  it("tells a named control from one with only a placeholder", () => {
    expect(unnamedControls('<input placeholder="Name" /><select></select>')).toEqual(["1 <input>", "1 <select>"]);
    expect(unnamedControls('<input aria-label="" />')).toEqual(["1 <input>"]);
    expect(
      unnamedControls(
        '<input aria-label="Name" /><label>Name <input /></label><label for={id}>N</label><input {id} /><input type="hidden" />',
      ),
    ).toEqual([]);
  });

  it("names every form control in every component", { timeout: wallClockBudget(30_000) }, () => {
    const root = join(here, "..");
    const files = readdirSync(root, { recursive: true, encoding: "utf8" }).filter((file) => file.endsWith(".svelte"));
    expect(files.length).toBeGreaterThan(100);
    const unnamed = files.flatMap((file) =>
      unnamedControls(readFileSync(join(root, file), "utf8")).map((found) => `${file}:${found}`),
    );
    expect(unnamed).toEqual([]);
  });
});
