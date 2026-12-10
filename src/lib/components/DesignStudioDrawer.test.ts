import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import DesignStudioDrawer from "./DesignStudioDrawer.svelte";
import type { ElementStyleInspection, MutationJournalState } from "../browser/browserSession";

const sampleInspection: ElementStyleInspection = {
  node_id: 42,
  selector: "h1#hero-title",
  tag: "h1",
  text: "Design Studio",
  outer_html: '<h1 id="hero-title" class="hero">Design Studio</h1>',
  attributes: [
    { name: "id", value: "hero-title" },
    { name: "class", value: "hero" },
  ],
  inline_styles: [{ name: "letter-spacing", value: "-0.02em", important: false, disabled: false }],
  matched_rules: [
    {
      style_sheet_id: "sheet-1",
      selector_text: ".hero",
      origin: "regular",
      properties: [
        { name: "color", value: "#0ea5e9", important: false, disabled: false },
        { name: "font-size", value: "32px", important: false, disabled: false },
      ],
      range: { startLine: 2, startColumn: 0, endLine: 5, endColumn: 1 },
      source_url: "http://127.0.0.1:5173/src/styles/hero.css",
      source_location: {
        file: "src/styles/hero.css",
        line: 3,
        column: 1,
        source_url: "http://127.0.0.1:5173/src/styles/hero.css",
      },
    },
  ],
  component_source: {
    file: "src/components/Hero.svelte",
    line: 14,
    column: 3,
    source_url: "src/components/Hero.svelte:14:3",
  },
  is_sensitive_input: false,
};

const sampleJournal: MutationJournalState = {
  entries: [
    {
      id: 1,
      timestamp_ms: 1730000000000,
      session_id: "browser-1",
      actor: "user",
      mutation: {
        kind: "set_css_rule_property",
        style_sheet_id: "sheet-1",
        selector_text: ".hero",
        property: "color",
        value: "#22d3ee",
        source_file: "src/styles/hero.css",
        source_line: 3,
      },
      before_value: "#0ea5e9",
      after_value: "#22d3ee",
      source_file: "src/styles/hero.css",
      source_line: 3,
      undone: false,
    },
  ],
  active_count: 1,
  can_undo: true,
  can_redo: false,
  source_diffs: [
    {
      file: "src/styles/hero.css",
      mutation_count: 1,
      unified_diff: "--- a/src/styles/hero.css\n+++ b/src/styles/hero.css\n@@ -1,4 +1,4 @@\n .hero {\n-  color: #0ea5e9;\n+  color: #22d3ee;\n }",
      appliable: true,
    },
  ],
};

describe("DesignStudioDrawer", () => {
  it("renders Styles tab with matched rules and worktree source-map badges", () => {
    const { body } = render(DesignStudioDrawer, {
      props: {
        inspection: sampleInspection,
        journal: sampleJournal,
        repoPath: "/tmp/repo",
        initialTab: "styles",
        onMutate: vi.fn(),
        onUndo: vi.fn(),
        onRedo: vi.fn(),
        onApplySourceDiff: vi.fn(),
        onClose: vi.fn(),
      },
    });
    expect(body).toContain('data-testid="design-studio-drawer"');
    expect(body).toContain("src/components/Hero.svelte:14");
    expect(body).toContain("src/styles/hero.css:3");
    expect(body).toContain(".hero");
    expect(body).toContain("#0ea5e9");
    expect(body).toContain('data-testid="studio-mutation-count"');
  });

  it("renders HTML tab and warns on sensitive password inputs", () => {
    const { body } = render(DesignStudioDrawer, {
      props: {
        inspection: {
          ...sampleInspection,
          tag: "input",
          selector: 'input[type="password"]',
          is_sensitive_input: true,
        },
        journal: sampleJournal,
        repoPath: "/tmp/repo",
        initialTab: "html",
        onMutate: vi.fn(),
        onUndo: vi.fn(),
        onRedo: vi.fn(),
        onApplySourceDiff: vi.fn(),
        onClose: vi.fn(),
      },
    });
    expect(body).toContain('data-testid="studio-sensitive-warning"');
    expect(body).toContain("Password and credential inputs are protected");
    expect(body).toContain("outerHTML");
  });

  it("renders Source Diff tab with unified diff preview and confirmation guard", () => {
    const { body } = render(DesignStudioDrawer, {
      props: {
        inspection: sampleInspection,
        journal: sampleJournal,
        repoPath: "/tmp/repo",
        initialTab: "diff",
        onMutate: vi.fn(),
        onUndo: vi.fn(),
        onRedo: vi.fn(),
        onApplySourceDiff: vi.fn(),
        onClose: vi.fn(),
      },
    });
    expect(body).toContain('data-testid="studio-source-diff-panel"');
    expect(body).toContain('data-testid="studio-confirm-write"');
    expect(body).toContain('data-testid="studio-apply-diff"');
    expect(body).toContain("src/styles/hero.css");
    expect(body).toContain("+  color: #22d3ee;");
    expect(body).toContain("-  color: #0ea5e9;");
  });
});
