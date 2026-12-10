import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import PreviewSplitSash from "./PreviewSplitSash.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "PreviewSplitSash.svelte"), "utf8");

describe("PreviewSplitSash contracts", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("renders horizontal split sash with vertical separator semantics and column resize cursor", () => {
    const { body } = render(PreviewSplitSash, {
      props: {
        axis: "horizontal",
        ratio: 42.6,
        hostEl: undefined,
        ariaLabel: "Resize HTML code and preview panes (double-click to reset)",
        testId: "html-split-sash",
        onRatioChange: () => {},
        onDraggingChange: () => {},
      },
    });
    expect(body).toContain('role="separator"');
    expect(body).toContain('tabindex="0"');
    expect(body).toContain('aria-orientation="vertical"');
    expect(body).toContain('aria-label="Resize HTML code and preview panes (double-click to reset)"');
    expect(body).toContain('aria-valuenow="43"');
    expect(body).toContain('aria-valuemin="25"');
    expect(body).toContain('aria-valuemax="75"');
    expect(body).toContain('data-testid="html-split-sash"');
    expect(body).toContain("w-1.5 shrink-0 flex items-center justify-center cursor-col-resize select-none group");
    expect(body).toContain("w-px h-full");
  });

  it("renders vertical split sash with horizontal separator semantics and row resize cursor", () => {
    const { body } = render(PreviewSplitSash, {
      props: {
        axis: "vertical",
        ratio: 58.2,
        hostEl: undefined,
        ariaLabel: "Resize SVG code and preview panes vertically (double-click to reset)",
        testId: "svg-split-sash",
        onRatioChange: () => {},
        onDraggingChange: () => {},
      },
    });
    expect(body).toContain('role="separator"');
    expect(body).toContain('tabindex="0"');
    expect(body).toContain('aria-orientation="horizontal"');
    expect(body).toContain('aria-label="Resize SVG code and preview panes vertically (double-click to reset)"');
    expect(body).toContain('aria-valuenow="58"');
    expect(body).toContain('aria-valuemin="25"');
    expect(body).toContain('aria-valuemax="75"');
    expect(body).toContain('data-testid="svg-split-sash"');
    expect(body).toContain("h-1.5 shrink-0 flex items-center justify-center cursor-row-resize select-none group");
    expect(body).toContain("h-px w-full");
  });
});
