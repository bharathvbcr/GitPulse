import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import PreviewModeSwitch from "./PreviewModeSwitch.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "PreviewModeSwitch.svelte"), "utf8");

describe("PreviewModeSwitch", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("renders HTML prefix attributes, active state, and inline container-query classes", () => {
    const { body } = render(PreviewModeSwitch, {
      props: {
        prefix: "html",
        viewMode: "split",
        toolbarLayout: "inline",
        effectiveSplitDirection: "horizontal",
        onSelect: () => {},
        groupAriaLabel: "HTML view mode",
        previewTitle: "Live HTML preview",
        splitVerticalTitle: "Split view: HTML code above live preview",
        splitHorizontalTitle: "Split view: HTML code and live preview side by side",
        codeTitle: "HTML source editor with line numbers and find",
      },
    });
    expect(body).toContain('aria-label="HTML view mode"');
    expect(body).toContain('data-html-modes="inline"');
    expect(body).not.toContain("data-svg-modes");
    expect(body).toContain('data-active="false" data-testid="html-mode-preview"');
    expect(body).toContain('data-active="true" data-testid="html-mode-split"');
    expect(body).toContain('data-active="false" data-testid="html-mode-code"');
    expect(body).toContain("@md/htmlview:gap-1.5");
    expect(body).toContain('title="Split view: HTML code and live preview side by side"');
  });

  it("renders SVG prefix attributes, vertical split tooltip, and stacked layout classes", () => {
    const { body } = render(PreviewModeSwitch, {
      props: {
        prefix: "svg",
        viewMode: "code",
        toolbarLayout: "stacked",
        effectiveSplitDirection: "vertical",
        onSelect: () => {},
        groupAriaLabel: "SVG view mode",
        previewTitle: "Rendered SVG preview",
        splitVerticalTitle: "Split view: SVG code above rendered preview",
        splitHorizontalTitle: "Split view: SVG code and rendered preview side by side",
        codeTitle: "SVG source editor with line numbers and find",
      },
    });
    expect(body).toContain('aria-label="SVG view mode"');
    expect(body).toContain('data-svg-modes="stacked"');
    expect(body).not.toContain("data-html-modes");
    expect(body).toContain('data-active="true" data-testid="svg-mode-code"');
    expect(body).toContain("@3xs/svgview:inline");
    expect(body).toContain('title="Split view: SVG code above rendered preview"');
  });
});
