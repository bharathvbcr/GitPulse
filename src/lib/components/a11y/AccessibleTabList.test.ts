import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createRawSnippet } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import AccessibleTabList from "./AccessibleTabList.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "AccessibleTabList.svelte"), "utf8");

describe("AccessibleTabList", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { filename: "AccessibleTabList.svelte" });
    const a11yWarnings = warnings.filter((w) => w.code.startsWith("a11y"));
    expect(a11yWarnings).toEqual([]);
  });

  it("renders strict role=tablist with role=tab children and keeps actions outside tablist", () => {
    const tabs = createRawSnippet(() => ({
      render: () =>
        `<button type="button" role="tab" aria-selected="true" tabindex="0">Alpha</button>` +
        `<button type="button" role="tab" aria-selected="false" tabindex="-1">Beta</button>`,
    }));
    const actions = createRawSnippet(() => ({
      render: () => `<button type="button" aria-label="Close Alpha">X</button>`,
    }));

    const { body } = render(AccessibleTabList, {
      props: {
        ariaLabel: "Workspace",
        tabs,
        actions,
        scrollCue: true,
      },
    });

    expect(body).toContain('role="tablist"');
    expect(body).toContain('aria-label="Workspace"');
    expect(body).toContain('aria-orientation="horizontal"');
    expect(body).toContain('tabindex="-1"');

    // Close button lives inside [data-tablist-actions], strictly AFTER the tablist closes.
    const tablistStart = body.indexOf('role="tablist"');
    const actionsStart = body.indexOf("data-tablist-actions");
    const closeStart = body.indexOf('aria-label="Close Alpha"');
    expect(tablistStart).toBeGreaterThan(-1);
    expect(actionsStart).toBeGreaterThan(tablistStart);
    expect(closeStart).toBeGreaterThan(actionsStart);

    // Every button inside the tablist segment has role="tab".
    const tablistSegment = body.slice(tablistStart, actionsStart);
    const buttonsInTablist = [...tablistSegment.matchAll(/<button\b[^>]*>/g)].map((m) => m[0]);
    expect(buttonsInTablist).toHaveLength(2);
    expect(buttonsInTablist.every((tag) => tag.includes('role="tab"'))).toBe(true);
  });

  it("places ScrollCue outside role=tablist in source structure", () => {
    const tablistClose = source.indexOf("</div>", source.indexOf('role="tablist"'));
    const scrollCueIdx = source.indexOf("<ScrollCue");
    expect(tablistClose).toBeGreaterThan(-1);
    expect(scrollCueIdx).toBeGreaterThan(tablistClose);
  });

  it("implements roving keyboard navigation for ArrowLeft, ArrowRight, Home, and End", () => {
    expect(source).toContain('import { nextRovingIndex, type RovingKey } from "../../dom/rovingFocus"');
    expect(source).toContain('key !== "ArrowLeft" && key !== "ArrowRight" && key !== "Home" && key !== "End"');
    expect(source).toContain('nextRovingIndex(current, tabNodes.length, key, "horizontal")');
    expect(source).toContain("tabNodes[next]?.focus()");
  });
});
