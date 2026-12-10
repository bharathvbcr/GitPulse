import { describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import VisuallyHidden from "./VisuallyHidden.svelte";

describe("VisuallyHidden", () => {
  it("renders a span with the Tailwind sr-only class", () => {
    const children = createRawSnippet(() => ({ render: () => "<span>extra context</span>" }));
    const { body } = render(VisuallyHidden, { props: { children } });
    expect(body).toContain('<span class="sr-only">');
    expect(body).toContain("extra context");
  });

  it("forwards an optional id for aria-describedby references", () => {
    const children = createRawSnippet(() => ({ render: () => "<span>Run in Claude Code</span>" }));
    const { body } = render(VisuallyHidden, { props: { id: "run-desc", children } });
    expect(body).toContain('id="run-desc"');
    expect(body).toContain('class="sr-only"');
    expect(body).toContain("Run in Claude Code");
  });
});
