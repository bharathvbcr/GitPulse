import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import { withoutHtmlComments } from "../testing/markup";
import ListRowButton from "./ListRowButton.svelte";

const labelSnippet = (text: string) =>
  createRawSnippet(() => ({
    render: () => `<span>${text}</span>`,
  }));

describe("ListRowButton", () => {
  it("renders a single native button with gp-row styling and no extra wrapper nodes", () => {
    const { body } = render(ListRowButton, {
      props: {
        children: labelSnippet("src/app.ts"),
      },
    });
    const trimmed = withoutHtmlComments(body).trim();
    expect(trimmed).toMatch(/^<button\b[^>]*type="button"[^>]*>/);
    expect(trimmed).toMatch(/<\/button>$/);
    expect(trimmed).toContain("gp-row");
    expect(trimmed).toContain("<span>src/app.ts</span>");
  });

  it("enforces the 24px CSS floor via @utility gp-row in fluid density mode", () => {
    const css = readFileSync(new URL("../../app.css", import.meta.url), "utf8");
    const gpRowBlock = css.slice(css.indexOf("@utility gp-row {"), css.indexOf("@utility gp-page {"));
    expect(gpRowBlock).toContain("min-height: max(24px, var(--gp-row-h));");

    const { body } = render(ListRowButton, {
      props: { children: labelSnippet("fluid row") },
    });
    // Fluid mode delegates height to CSS rather than hardcoding inline height.
    expect(body).not.toMatch(/style="[^"]*height:/);
  });

  it("clamps fixed virtualized heights to at least 24px", () => {
    for (const small of [22, 18, 0, -4, Number.NaN]) {
      const { body } = render(ListRowButton, {
        props: { height: small, children: labelSnippet("clamped") },
      });
      expect(body, `height=${small}`).toContain("height: 24px;");
      expect(body, `height=${small}`).toContain("min-height: 24px;");
    }

    for (const valid of [24, 26, 30]) {
      const { body } = render(ListRowButton, {
        props: { height: valid, children: labelSnippet("exact") },
      });
      expect(body, `height=${valid}`).toContain(`height: ${valid}px;`);
      expect(body, `height=${valid}`).toContain(`min-height: ${valid}px;`);
    }
  });

  it("emits aria-current and data-selected only when active", () => {
    const inactive = render(ListRowButton, {
      props: { active: false, children: labelSnippet("idle") },
    }).body;
    expect(inactive).not.toContain("aria-current");
    expect(inactive).not.toContain("data-selected");

    const active = render(ListRowButton, {
      props: { active: true, children: labelSnippet("current") },
    }).body;
    expect(active).toContain('aria-current="true"');
    expect(active).toContain('data-selected="true"');
  });

  it("emits aria-expanded only when expanded is explicitly provided", () => {
    const fileRow = render(ListRowButton, {
      props: { children: labelSnippet("file.ts") },
    }).body;
    expect(fileRow).not.toContain("aria-expanded");

    const collapsedDir = render(ListRowButton, {
      props: { expanded: false, children: labelSnippet("src/") },
    }).body;
    expect(collapsedDir).toContain('aria-expanded="false"');

    const expandedDir = render(ListRowButton, {
      props: { expanded: true, children: labelSnippet("src/") },
    }).body;
    expect(expandedDir).toContain('aria-expanded="true"');
  });

  it("applies indentPx, title, class, and extra HTML attributes cleanly", () => {
    const { body } = render(ListRowButton, {
      props: {
        indentPx: 18,
        title: "Open src/app.ts",
        class: "font-mono text-meta",
        "data-search-match": "",
        children: labelSnippet("match"),
      },
    });
    expect(body).toContain("padding-left: 18px;");
    expect(body).toContain('title="Open src/app.ts"');
    expect(body).toContain("font-mono text-meta");
    expect(body).toContain("data-search-match");
  });

  it("remains keyboard-focusable and natively activatable without overriding tabindex", () => {
    const source = readFileSync(new URL("./ListRowButton.svelte", import.meta.url), "utf8");
    expect(source).toContain('type="button"');
    expect(source).toContain("{onclick}");
    expect(source).not.toContain("tabindex=");

    const { body } = render(ListRowButton, {
      props: { onclick: () => {}, children: labelSnippet("action") },
    });
    expect(body).toContain('type="button"');
    expect(body).not.toContain("tabindex");
    expect(body).not.toContain("disabled");
  });
});
