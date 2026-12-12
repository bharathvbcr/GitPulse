import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { createRawSnippet } from "svelte";
import { compile } from "svelte/compiler";
import { render } from "svelte/server";
import { describe, expect, it } from "vitest";
import AccessibleTree from "./AccessibleTree.svelte";

const here = dirname(fileURLToPath(import.meta.url));
const source = readFileSync(join(here, "AccessibleTree.svelte"), "utf8");
const virtualListSource = readFileSync(join(here, "../VirtualList.svelte"), "utf8");

interface SampleNode {
  id: string;
  label: string;
  level: number;
  expanded?: boolean;
}

describe("AccessibleTree", () => {
  it("compiles with zero accessibility warnings", () => {
    const { warnings } = compile(source, { filename: "AccessibleTree.svelte" });
    const a11yWarnings = warnings.filter((w) => w.code.startsWith("a11y"));
    expect(a11yWarnings).toEqual([]);
  });

  it("renders role=tree with aria-activedescendant, header outside tree, and valid treeitem attributes", () => {
    const items: SampleNode[] = [
      { id: "node-root", label: "src", level: 1, expanded: true },
      { id: "node-leaf", label: "index.ts", level: 2 },
    ];
    const header = createRawSnippet(() => ({
      render: () => `<div data-testid="tree-header"><input aria-label="Filter" /></div>`,
    }));
    const row = createRawSnippet<[SampleNode, number, Record<string, unknown>]>(
      (getItem, _getIndex, getAttrs) => ({
        render: () => {
          const item = getItem();
          const attrs = getAttrs();
          const expandedAttr =
            attrs["aria-expanded"] === undefined ? "" : ` aria-expanded="${String(attrs["aria-expanded"])}"`;
          return (
            `<div id="${String(attrs.id)}" role="${String(attrs.role)}" tabindex="${String(attrs.tabindex)}"` +
            ` aria-level="${String(attrs["aria-level"])}" aria-setsize="${String(attrs["aria-setsize"])}"` +
            ` aria-posinset="${String(attrs["aria-posinset"])}" aria-selected="${String(attrs["aria-selected"])}"` +
            `${expandedAttr}>${item.label}</div>`
          );
        },
      }),
    );

    const { body } = render(AccessibleTree<SampleNode>, {
      props: {
        items,
        ariaLabel: "Sample tree",
        activeItemId: "node-root",
        rowHeight: 24,
        scrollCue: true,
        header,
        itemMeta: (item, index) => ({
          id: item.id,
          level: item.level,
          setSize: items.length,
          posInSet: index + 1,
          selected: index === 0,
          expanded: item.expanded,
        }),
        row,
      },
    });

    // Header renders BEFORE role="tree", never inside it.
    const headerIdx = body.indexOf('data-testid="tree-header"');
    const treeIdx = body.indexOf('role="tree"');
    expect(headerIdx).toBeGreaterThan(-1);
    expect(treeIdx).toBeGreaterThan(headerIdx);

    expect(body).toContain('aria-label="Sample tree"');
    expect(body).toContain('aria-activedescendant="node-root"');
    expect(body).toContain('tabindex="0"');
  });

  it("renders loading, error, and empty states outside role=tree", () => {
    const empty = createRawSnippet(() => ({
      render: () => `<div data-testid="tree-empty">Nothing here</div>`,
    }));
    const error = createRawSnippet(() => ({
      render: () => `<div data-testid="tree-error"><button type="button">Retry</button></div>`,
    }));
    const row = createRawSnippet<[SampleNode, number, Record<string, unknown>]>(() => ({
      render: () => `<div>unused</div>`,
    }));

    const emptyRender = render(AccessibleTree<SampleNode>, {
      props: {
        items: [],
        ariaLabel: "Empty tree",
        empty,
        itemMeta: (item, index) => ({
          id: item.id,
          level: 1,
          setSize: 0,
          posInSet: index + 1,
          selected: false,
        }),
        row,
      },
    });
    expect(emptyRender.body).toContain('data-testid="tree-empty"');
    expect(emptyRender.body).not.toContain('role="tree"');

    const errorRender = render(AccessibleTree<SampleNode>, {
      props: {
        items: [],
        ariaLabel: "Errored tree",
        isError: true,
        error,
        itemMeta: (item, index) => ({
          id: item.id,
          level: 1,
          setSize: 0,
          posInSet: index + 1,
          selected: false,
        }),
        row,
      },
    });
    expect(errorRender.body).toContain('data-testid="tree-error"');
    expect(errorRender.body).not.toContain('role="tree"');
  });

  it("keeps ScrollCue as a sibling outside VirtualList's scroller role=tree", () => {
    // The scroller takes the caller's role, or `region` when it is only focusable.
    const scrollerRoleIdx = virtualListSource.indexOf("role={scrollerRole ?? ");
    const scrollerCloseIdx = virtualListSource.indexOf("</div>", scrollerRoleIdx);
    const scrollCueIdx = virtualListSource.indexOf("<ScrollCue target={scrollerEl}");
    expect(scrollerRoleIdx).toBeGreaterThan(-1);
    expect(scrollCueIdx).toBeGreaterThan(scrollerCloseIdx);
  });

  it("renders variable-height trees with rowHeights and aria-activedescendant", () => {
    const items: SampleNode[] = [
      { id: "hdr", label: "Local", level: 1, expanded: true },
      { id: "br", label: "main", level: 2 },
    ];
    const row = createRawSnippet<[SampleNode, number, Record<string, unknown>]>(
      (getItem, _getIndex, getAttrs) => ({
        render: () => {
          const item = getItem();
          const attrs = getAttrs();
          return `<div id="${String(attrs.id)}" role="${String(attrs.role)}" aria-level="${String(attrs["aria-level"])}">${item.label}</div>`;
        },
      }),
    );

    const { body } = render(AccessibleTree<SampleNode>, {
      props: {
        items,
        ariaLabel: "Branches",
        activeItemId: "br",
        rowHeights: [30, 62],
        scrollCue: true,
        itemMeta: (item, index) => ({
          id: item.id,
          level: item.level,
          setSize: items.length,
          posInSet: index + 1,
          selected: item.id === "br",
          expanded: item.expanded,
        }),
        row,
      },
    });

    expect(body).toContain('role="tree"');
    expect(body).toContain('aria-label="Branches"');
    expect(body).toContain('aria-activedescendant="br"');
    expect(body).toContain("height: 92px;");
  });
});
