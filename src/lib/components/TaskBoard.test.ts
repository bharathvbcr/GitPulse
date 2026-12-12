import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import TaskBoard from "./TaskBoard.svelte";

/**
 * What TaskBoard does is checked by rendering it: `harness/tasksChecks.js`
 * (run by `node scripts/browser-regressions.mjs --harness tasks`) drives the
 * real board in Chrome through drags, keys, menus, searches, archive, undo,
 * handoff and the editor sheet. This file keeps only what the source alone can
 * show, because a rendered page cannot see it:
 *
 * - it compiles without warnings;
 * - no rule paints an opaque fill over the shared material, and nothing here
 *   adds a backdrop filter per card;
 * - the board never wires an HTML5 drag, which is what Tauri's file-drop
 *   handler would intercept on the desktop shell (Chrome has no such handler);
 * - no native `window.confirm`, which blocks the webview.
 */
const source = readFileSync(new URL("./TaskBoard.svelte", import.meta.url), "utf8");

describe("TaskBoard source contracts", () => {
  it("compiles", () => {
    const { warnings } = compile(source, { generate: "client", filename: "TaskBoard.svelte" });
    expect(warnings.filter((w) => w.code !== "css-unused-selector")).toEqual([]);
  });

  it("lets the shared material paint the board instead of covering it with opaque local fills", () => {
    for (const selector of ["workbench", "search", "column-title", "card", "ghost"]) {
      const rule = source.match(new RegExp(`\\.${selector}\\{([^}]*)\\}`))?.[1];
      expect(rule, `missing .${selector} rule`).toBeDefined();
      expect(rule, `.${selector} covers the shared material`).not.toMatch(/(?:^|;)background(?:-color)?:/);
    }
  });

  it("filters nothing per card", () => {
    expect(source).not.toContain("backdrop-filter:");
    expect(source).not.toMatch(/\bbackdrop-blur-/);
  });

  it("moves cards with pointer events, never an HTML5 drag that Tauri's file-drop would take over", () => {
    expect(source).not.toContain("ondragstart");
    expect(source).not.toContain("ondrop");
    expect(source).not.toContain("dataTransfer");
  });

  // The behaviour is rendered in harness/tasksChecks.js ("long column" checks:
  // 60 cards in one column, a drop far down it, Home/End, keyed re-render, and
  // the list layout). This is only the fast tripwire for the cause: the board
  // finds cards in the DOM (drop slot, Home/End, focus after a move), so a
  // fixed-height window over its cards (cfac83b3, undone by 8a611e6e) must not return.
  it("draws every loaded card: no windowing of columns or list", () => {
    expect(source).not.toMatch(/import\s+VirtualList\b/);
    expect(source).not.toContain("<VirtualList");
  });

  it("draws every loaded card (a column past 200 cards is not capped) and surfaces DAG blocked badges", () => {
    // The harness (harness/tasks.html) proves the 200+ column draws all of its cards;
    // these pin the source shape that would cap it: any render limit, slice of the drawn cards, or Show more.
    expect(source).not.toMatch(/RENDER_CAP|RenderLimit|renderCap|showMoreRendered|showMoreListRendered/);
    expect(source).not.toContain("task-column-show-more");
    expect(source).not.toMatch(/(?:drawn|drawnList|allVisible|allDrawn|listCards)\w*\.slice\(0,/);
    expect(source).toContain("{@const drawn = visibleIn(status)}");
    expect(source).toContain("{#each listCards as card (card.id)}");
    expect(source).toContain("createCardStatusController");
    expect(source).toContain('data-testid="card-blocked"');
    expect(source).toContain('data-testid="card-readiness-unknown"');
    expect(source).toContain('data-testid="board-readiness-error"');
    expect(source).toContain('data-testid="board-retry-checks"');
  });

  it("keeps its controls on the shared owners instead of scoped widget classes", () => {
    expect(source).toContain('import Checkbox from "./Checkbox.svelte"');
    for (const dialect of ["archive-toggle", "hint-action", "chip-remove", "class=\"tab-close\"", "agents-chip", "gp-pill", "gp-btn-primary", "gp-btn-danger", 'class="link"']) {
      expect(source, `${dialect} is a retired dialect`).not.toContain(dialect);
    }
    expect(source).toContain('data-testid="card-agents"');
    expect(source).toContain('data-testid="task-hidden-toggle"');
  });

  it("words its failures through describeFailure and none through the retired verbs", () => {
    expect(source).toContain("describeFailureText({ verb, object }");
    expect(source).not.toMatch(/>\s*(Retry|Organise)[^<]*</);
  });

  it("asks through the in-app dialog, never the native confirm", () => {
    expect(source).not.toContain("window.confirm");
  });

  it("offers a repository sort trigger and menu in the scope navigator", () => {
    expect(source).toContain('data-testid="task-repo-sort-trigger"');
    expect(source).toContain('data-testid="task-repo-sort-menu"');
  });

  it("uses a named section rather than a nested <main> landmark", () => {
    expect(source).not.toMatch(/<main\b/);
    expect(source).not.toContain("</main>");
    expect(source).toMatch(/<section [^>]*class="board-main" aria-label="Task board">/);
  });

  it("binds aria-controls conditionally and uses aria-expanded on panel disclosure buttons", () => {
    expect(source).toContain('aria-expanded={initialized && showSearchHelp} aria-controls={initialized && showSearchHelp ? "task-search-help" : undefined}');
    expect(source).toContain('aria-expanded={showArchive} aria-controls={showArchive ? "task-archive-dock" : undefined}');
    expect(source).toContain('aria-expanded={initialized && showSuggest} aria-controls={initialized && showSuggest ? "task-suggest" : undefined}');
    expect(source).toContain('aria-expanded={initialized && showOrganize} aria-controls={initialized && showOrganize ? "task-organize" : undefined}');
    for (const id of ["task-search-help", "task-archive-dock", "task-suggest", "task-organize"]) {
      expect(source, `static aria-controls="${id}" would dangle while panel is unmounted`).not.toContain(`aria-controls="${id}"`);
    }
  });

  it("wraps ul.read-notes in a persistent status live region without overriding li roles", () => {
    const statusRegion = source.match(/<div role="status" aria-live="polite" aria-atomic="false">[\s\S]*?<ul class="read-notes[\s\S]*?<\/ul>[\s\S]*?<\/div>/)?.[0];
    expect(statusRegion, "ul.read-notes must be wrapped in a persistent polite status live region").toBeDefined();
    const listMarkup = statusRegion?.match(/<ul class="read-notes[\s\S]*?<\/ul>/)?.[0] ?? "";
    // The test id sits on the notice that frames the list (it also carries
    // the dismiss control), inside the same live region.
    expect(statusRegion).toContain('data-testid="board-read-notes"');
    expect(listMarkup).toContain('data-testid="board-verdicts-error"');
    expect(listMarkup).toContain('data-testid="board-lineage-error"');
    expect(listMarkup).toContain('data-testid="board-agents-error"');
    expect(listMarkup, "<li> elements inside ul.read-notes must keep native listitem role").not.toContain('role="status"');
  });

  it("exposes an explicit Current repository / All workspaces scope toggle defaulting to the active repository", () => {
    expect(source).toContain('data-testid="task-scope-toggle"');
    expect(source).toContain('data-testid="task-scope-current-repo"');
    expect(source).toContain('data-testid="task-scope-all-workspaces"');
    expect(source).toContain("Current repository");
    expect(source).toContain("All workspaces");
  });

  it("tracks readiness errors and busyGrace alongside verdicts and lineage", () => {
    // Readiness is read by the shared card status controller (one busyGrace per channel),
    // which the board follows for its held state and read notes.
    const controller = readFileSync(new URL("../workbench/cardStatusController.ts", import.meta.url), "utf8");
    expect(controller).toContain("readiness: { grace: createBusyGrace(deps.clock)");
    expect(controller).toContain("sameReadiness");
    expect(source).toContain("$cardStatus.held.readiness");
    expect(source).toContain("$cardStatus.readinessError");
    expect(source).toContain('data-testid="board-readiness-error"');
  });

  it("folds secondary Manvi toolbar controls into a popover with an active indicator when narrow", () => {
    expect(source).toContain('data-testid="task-manvi-menu-trigger"');
    expect(source).toContain('data-testid="task-manvi-menu"');
    expect(source).toContain('data-testid="task-manvi-menu-active-dot"');
  });

  it("exposes aria-expanded and conditional aria-controls on toolbar disclosure buttons", () => {
    const disclosures = [
      {
        label: "Search syntax",
        marker: 'aria-label="Search syntax"',
        expanded: "aria-expanded={initialized && showSearchHelp}",
        controls: 'aria-controls={initialized && showSearchHelp ? "task-search-help" : undefined}',
      },
      {
        label: "Archive",
        marker: 'aria-label={badgedIconLabel("Archive"',
        expanded: "aria-expanded={showArchive}",
        controls: 'aria-controls={showArchive ? "task-archive-dock" : undefined}',
      },
      {
        label: "Suggest next",
        marker: 'data-testid="task-suggest-toggle"',
        expanded: "aria-expanded={initialized && showSuggest}",
        controls: 'aria-controls={initialized && showSuggest ? "task-suggest" : undefined}',
      },
      {
        label: "Organize",
        marker: 'data-testid="task-organize-toggle"',
        expanded: "aria-expanded={initialized && showOrganize}",
        controls: 'aria-controls={initialized && showOrganize ? "task-organize" : undefined}',
      },
    ];

    for (const item of disclosures) {
      const idx = source.indexOf(item.marker);
      expect(idx, `${item.label} button not found`).toBeGreaterThan(-1);
      const start = source.lastIndexOf("<button", idx);
      const end = source.indexOf(">", idx);
      const tag = source.slice(start, end + 1);
      expect(tag, `${item.label} should not use aria-pressed`).not.toContain("aria-pressed");
      expect(tag, `${item.label} should bind aria-expanded`).toContain(item.expanded);
      expect(tag, `${item.label} should bind conditional aria-controls`).toContain(item.controls);
    }

    // On an uninitialized board, closed disclosure buttons expose aria-expanded="false"
    // and omit aria-controls so no dangling IDREF is published.
    const html = render(TaskBoard).body;
    for (const marker of [
      'aria-label="Search syntax"',
      'data-testid="task-suggest-toggle"',
      'data-testid="task-organize-toggle"',
    ]) {
      const idx = html.indexOf(marker);
      expect(idx, `${marker} missing in rendered HTML`).toBeGreaterThan(-1);
      const start = html.lastIndexOf("<button", idx);
      const end = html.indexOf(">", idx);
      const tag = html.slice(start, end + 1);
      expect(tag).toContain('aria-expanded="false"');
      expect(tag).not.toContain("aria-controls=");
      expect(tag).not.toContain("aria-pressed=");
    }
  });

  it("wraps ul.read-notes in a persistent polite status region without role='status' on ul or li", () => {
    expect(source).toMatch(
      /<div role="status" aria-live="polite"(?: aria-atomic="false")?>\s*\{#if hasReadNotes\}/,
    );
    const ulStart = source.indexOf('<ul class="read-notes');
    const ulEnd = source.indexOf("</ul>", ulStart);
    expect(ulStart).toBeGreaterThan(-1);
    expect(ulEnd).toBeGreaterThan(ulStart);
    const ulBlock = source.slice(ulStart, ulEnd + "</ul>".length);
    expect(ulBlock).not.toContain('role="status"');

    // The persistent polite status wrapper is mounted even before read notes appear.
    const html = render(TaskBoard).body;
    expect(html).toMatch(/<div role="status" aria-live="polite"(?: aria-atomic="false")?>/);
  });
});
