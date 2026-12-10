import { describe, it, expect, beforeEach } from "vitest";
import { render } from "svelte/server";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { get } from "svelte/store";
import HeaderDisplayPopover from "./HeaderDisplayPopover.svelte";
import GraphDisplayPopover from "./GraphDisplayPopover.svelte";
import DiffDisplayPopover from "./DiffDisplayPopover.svelte";
import { interfaceStore } from "../stores/interfaceStore";
import { LAYERS } from "../ui/layers";

const headerSource = readFileSync(
  resolve(import.meta.dirname, "HeaderDisplayPopover.svelte"),
  "utf8",
);
const graphSource = readFileSync(
  resolve(import.meta.dirname, "GraphDisplayPopover.svelte"),
  "utf8",
);
const diffSource = readFileSync(
  resolve(import.meta.dirname, "DiffDisplayPopover.svelte"),
  "utf8",
);

describe("Contextual Display Popovers", () => {
  beforeEach(() => {
    interfaceStore.reset();
  });

  describe("HeaderDisplayPopover", () => {
    it("renders trigger closed by default without rendering the dialog", () => {
      const { body } = render(HeaderDisplayPopover, { props: { open: false } });
      expect(body).toContain('data-testid="header-display-trigger"');
      expect(body).toContain('aria-expanded="false"');
      expect(body).not.toContain('data-testid="header-display-popover"');
    });

    it("renders view visibility, header labels, and status bar controls when open", () => {
      const { body } = render(HeaderDisplayPopover, { props: { open: true } });
      expect(body).toContain('data-testid="header-display-popover"');
      expect(body).toContain(`z-index: ${LAYERS.MENU}`);
      expect(body).toContain('data-popover-setting="view-visibility"');
      expect(body).toContain('data-popover-setting="header-labels"');
      expect(body).toContain('data-popover-setting="status-bar"');
      expect(body).toContain("Automatic");
      expect(body).toContain("Icons only");
      expect(body).toContain("Compact");
    });

    it("reflects interfaceStore state for hidden views, header labels, and status bar", () => {
      interfaceStore.setViewHidden("terminal", true);
      interfaceStore.setHeaderLabels("icons");
      interfaceStore.setStatusBarMode("minimal");

      const { body } = render(HeaderDisplayPopover, { props: { open: true } });
      expect(body).toContain("Show all");
      expect(get(interfaceStore).hiddenViews).toContain("terminal");
      expect(get(interfaceStore).headerLabels).toBe("icons");
      expect(get(interfaceStore).statusBarMode).toBe("minimal");
    });

    it("uses portal, popover, out:popoverExit, LAYERS.MENU, and escape capture", () => {
      expect(headerSource).toContain('use:portal={"body"}');
      expect(headerSource).toContain("use:popover={popoverOptions}");
      expect(headerSource).toContain("out:popoverExit");
      expect(headerSource).toContain("LAYERS.MENU");
      expect(headerSource).toContain('escape: "capture"');
      expect(headerSource).toContain("restoreFocusTo(triggerEl)");
    });
  });

  describe("GraphDisplayPopover", () => {
    it("renders trigger closed by default", () => {
      const { body } = render(GraphDisplayPopover, { props: { open: false } });
      expect(body).toContain('data-testid="graph-display-trigger"');
      expect(body).toContain('aria-expanded="false"');
      expect(body).not.toContain('data-testid="graph-display-popover"');
    });

    it("renders graph width, ref scope, and author avatars controls backed by interfaceStore", () => {
      interfaceStore.setGraphWidthMode("wide");
      interfaceStore.setGraphRefScope("all");
      interfaceStore.setShowGraphAvatars(false);

      const { body } = render(GraphDisplayPopover, { props: { open: true } });
      expect(body).toContain('data-testid="graph-display-popover"');
      expect(body).toContain(`z-index: ${LAYERS.MENU}`);
      expect(body).toContain('data-popover-setting="graph-width"');
      expect(body).toContain('data-popover-setting="ref-scope"');
      expect(body).toContain('data-popover-setting="graph-avatars"');
      expect(body).toContain("Balanced");
      expect(body).toContain("Wide");
      expect(body).toContain("Named refs");
      expect(body).toContain("All refs");
      expect(body).toContain("Author avatars");
    });

    it("uses portal, popover, out:popoverExit, LAYERS.MENU, and escape capture", () => {
      expect(graphSource).toContain('use:portal={"body"}');
      expect(graphSource).toContain("use:popover={popoverOptions}");
      expect(graphSource).toContain("out:popoverExit");
      expect(graphSource).toContain("LAYERS.MENU");
      expect(graphSource).toContain('escape: "capture"');
      expect(graphSource).toContain("restoreFocusTo(triggerEl)");
    });
  });

  describe("DiffDisplayPopover", () => {
    it("renders trigger closed by default", () => {
      const { body } = render(DiffDisplayPopover, { props: { open: false } });
      expect(body).toContain('data-testid="diff-display-trigger"');
      expect(body).toContain('aria-expanded="false"');
      expect(body).not.toContain('data-testid="diff-display-popover"');
    });

    it("renders diff layout, wrap, syntax, and ignore whitespace controls backed by interfaceStore", () => {
      interfaceStore.setDiffLayout("split");
      interfaceStore.setDiffWordWrap(true);
      interfaceStore.setDiffSyntaxHighlight(false);
      interfaceStore.setDiffIgnoreWhitespace(true);

      const { body } = render(DiffDisplayPopover, { props: { open: true } });
      expect(body).toContain('data-testid="diff-display-popover"');
      expect(body).toContain(`z-index: ${LAYERS.MENU}`);
      expect(body).toContain('data-popover-setting="diff-layout"');
      expect(body).toContain('data-popover-setting="diff-wrap"');
      expect(body).toContain('data-popover-setting="diff-syntax"');
      expect(body).toContain('data-popover-setting="diff-whitespace"');
      expect(body).toContain("Unified");
      expect(body).toContain("Split");
      expect(body).toContain("Wrap long lines");
      expect(body).toContain("Syntax highlighting");
      expect(body).toContain("Ignore whitespace");
    });

    it("uses portal, popover, out:popoverExit, LAYERS.MENU, and escape capture", () => {
      expect(diffSource).toContain('use:portal={"body"}');
      expect(diffSource).toContain("use:popover={popoverOptions}");
      expect(diffSource).toContain("out:popoverExit");
      expect(diffSource).toContain("LAYERS.MENU");
      expect(diffSource).toContain('escape: "capture"');
      expect(diffSource).toContain("restoreFocusTo(triggerEl)");
    });
  });
});
