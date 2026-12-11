import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { createRawSnippet } from "svelte";
import { render } from "svelte/server";
import StatusNoticeList from "./StatusNoticeList.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "StatusNoticeList.svelte"), "utf8");

describe("StatusNoticeList", () => {
  it("keeps the live region mounted when empty and omits the ul", () => {
    const html = render(StatusNoticeList, {
      props: {
        items: [],
        testId: "empty-notices",
        regionTestId: "empty-notices-region",
        class: "basis-full",
      },
    }).body;

    expect(html).toContain('role="status"');
    expect(html).toContain('aria-live="polite"');
    expect(html).toContain('aria-atomic="true"');
    expect(html).toContain('data-testid="empty-notices-region"');
    expect(html).toMatch(/class="[^"]*\bstatus-notice-region-empty\b[^"]*"/);
    expect(html).not.toMatch(/class="[^"]*\bsr-only\b[^"]*"/);
    expect(html).not.toContain("<ul");
    expect(html).not.toContain('data-testid="empty-notices"');
  });

  it("renders a semantic ul and native li items without role overrides", () => {
    const html = render(StatusNoticeList, {
      props: {
        items: ["priority:huge is not a priority", "unknown filter"],
        ariaLabel: "Query problems",
        tone: "warn",
        testId: "query-problems",
        class: "basis-full",
        listClass: "extra-list",
        itemClass: "extra-item",
        itemAttrs: (_entry, index) => ({ "data-index": index }),
      },
    }).body;

    expect(html).toContain('role="status"');
    expect(html).toContain('aria-live="polite"');
    expect(html).toMatch(/class="[^"]*\bbasis-full\b[^"]*"/);
    expect(html).toContain('aria-label="Query problems"');
    expect(html).toContain('data-tone="warn"');
    expect(html).toContain("gp-notice");
    expect(html).toContain('data-testid="query-problems"');
    expect(html).toContain('data-index="0"');
    expect(html).toContain('data-index="1"');
    expect(html).toContain("priority:huge is not a priority");
    expect(html).toContain("unknown filter");
    expect(html).not.toMatch(/<ul\b[^>]*\brole=/i);
    expect(html).not.toMatch(/<li\b[^>]*\brole=/i);
  });

  it("supports ariaAtomic=false and custom children snippet", () => {
    const children = createRawSnippet(() => ({
      render: () => '<li data-testid="child-one">First warning</li>',
    }));

    const html = render(StatusNoticeList, {
      props: {
        hasItems: true,
        ariaAtomic: false,
        testId: "board-read-notes",
        children,
      },
    }).body;

    expect(html).toContain('aria-atomic="false"');
    expect(html).toContain('data-testid="board-read-notes"');
    expect(html).toContain('<li data-testid="child-one">First warning</li>');
    expect(html).not.toMatch(/<ul\b[^>]*\brole=/i);
    expect(html).not.toMatch(/<li\b[^>]*\brole=/i);
  });

  it("never applies display: contents to the live-region wrapper", () => {
    const withoutComments = source.replace(/\/\*[\s\S]*?\*\//g, "");
    expect(withoutComments).not.toMatch(/display\s*:\s*contents/i);
    expect(withoutComments).not.toMatch(/\bcontents\b(?=[^"]*")/);
  });
});
