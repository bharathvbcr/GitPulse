import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import PreviewSplitPane from "./PreviewSplitPane.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "PreviewSplitPane.svelte"), "utf8");

const codePane = createRawSnippet(() => ({
  render: () => "<div data-test-code>Code</div>",
}));
const previewPane = createRawSnippet(() => ({
  render: () => "<div data-test-preview>Preview</div>",
}));

describe("PreviewSplitPane", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { generate: "client" });
    expect(warnings.filter(({ code }) => code.startsWith("a11y_"))).toEqual([]);
  });

  it("renders horizontal HTML split with vertical WAI-ARIA separator and data-html-split* attributes", () => {
    const { body } = render(PreviewSplitPane, {
      props: {
        prefix: "html",
        direction: "horizontal",
        splitRatio: 42,
        codePane,
        previewPane,
      },
    });
    expect(body).toContain('data-html-split="horizontal"');
    expect(body).not.toContain("data-svg-split");
    expect(body).toContain("data-html-split-code");
    expect(body).toContain("data-html-split-preview");
    expect(body).toContain("width: 42%;");
    expect(body).toContain('role="separator"');
    expect(body).toContain('aria-orientation="vertical"');
    expect(body).toContain('aria-valuenow="42"');
    expect(body).toContain('aria-valuemin="25"');
    expect(body).toContain('aria-valuemax="75"');
    expect(body).toContain('data-testid="html-split-sash"');
    expect(body).toContain("data-test-code");
    expect(body).toContain("data-test-preview");
  });

  it("renders vertical SVG split with horizontal WAI-ARIA separator and data-svg-split* attributes", () => {
    const { body } = render(PreviewSplitPane, {
      props: {
        prefix: "svg",
        direction: "vertical",
        splitVerticalRatio: 60,
        codePane,
        previewPane,
      },
    });
    expect(body).toContain('data-svg-split="vertical"');
    expect(body).not.toContain("data-html-split");
    expect(body).toContain("data-svg-split-code");
    expect(body).toContain("data-svg-split-preview");
    expect(body).toContain("height: 60%;");
    expect(body).toContain('role="separator"');
    expect(body).toContain('aria-orientation="horizontal"');
    expect(body).toContain('aria-valuenow="60"');
    expect(body).toContain('data-testid="svg-split-sash"');
  });
});
