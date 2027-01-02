// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import CommitTable from "./CommitTable.svelte";
import { scrollTopForSteppedCommit } from "../graph/currentCommit";

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "CommitTable.svelte"),
  "utf8",
);

describe("CommitTable graph node hover", () => {
  it("does not put a title on the graph viewport that would steal node tooltips", () => {
    // The global Tooltip upgrades every title= via closest(). A layout hint
    // on the gutter would replace GraphNodeTooltip on every branch-lane hover.
    expect(source).not.toMatch(/title=\{graphLayout\.isHorizontallyScrollable/);
    expect(source).not.toContain("Wide graph — scroll horizontally to see more lanes");
  });

  it("portals the node tooltip to body so gp-pane paint containment cannot clip it", () => {
    expect(source).toContain('use:portal={"body"}');
    expect(source).toContain("LAYERS.TOOLTIP");
    expect(source).toContain("position.left + rootRect.left");
  });

  it("hit-tests in content space, including horizontal gutter pan", () => {
    expect(source).toContain("bind:this={graphViewport}");
    expect(source).toContain("canvasPointFromClient");
    expect(source).toContain("graphViewport.scrollLeft");
    expect(source).toContain("onscroll={handleGraphScroll}");
  });

  it("does not let $state-proxied scrollLeft retrigger the clamp effect", () => {
    const effect = source.slice(
      source.indexOf("graphViewportWidth;\n    graphContentWidth;"),
      source.indexOf("$effect(() => {\n    filteredRows;"),
    );
    expect(effect).toContain("untrack(() => {");
    expect(effect).toContain("viewport.scrollLeft = next");
    expect(effect.indexOf("untrack(() => {")).toBeLessThan(effect.indexOf("viewport.scrollLeft = next"));
  });
});

describe("CommitTable keyboard parity for graph context", () => {
  it("shows the same tooltip card on keyboard row focus, not only on pointer hover", () => {
    expect(source).toContain("handleListboxFocus");
    expect(source).toContain("handleListboxBlur");
    expect(source).toContain("handleRowFocus");
    expect(source).toContain('tooltipSource = "focus"');
  });

  it("announces the focused commit's graph context through a live region", () => {
    expect(source).toContain('aria-live="polite"');
    const { body } = render(CommitTable);
    expect(body).toContain('aria-live="polite"');
  });

  it("exposes the focus card to assistive tech while pointer cards stay hidden", () => {
    // aria-hidden must be conditional on the tooltip's source: a keyboard
    // user's card is their UI, not a duplicate of something they can see.
    expect(source).toMatch(/aria-hidden=\{tooltipSource/);
  });

  it("exposes the active row's merge destination in the accessible path", () => {
    expect(source).toContain("closeTargetById");
    expect(source).toContain("closeTargetById.get(activeRow.id)");
    expect(source).toContain("Merges into {activeMergeTarget.id.slice(0, 7)}");
  });

  it("names the pinned mainline and explains fading stubs in both the card and the announcement", () => {
    // The tooltip and the live region must say the same things: which
    // branch the straight rail is, and that a stub means the parent is past
    // the loaded window (with the load-more hint when older history exists).
    // Filters never cause stubs: every term runs in the backend, which
    // relinks survivors to their nearest kept ancestors.
    expect(source).toContain("mainlineName={$graphStore.mainlineName}");
    expect(source).toContain("the first-parent line");
    expect(source).toContain("hasMore={$graphStore.hasMore}");
    expect(source).toContain("outside the loaded history");
    expect(source).not.toContain("hidden by the current filter");
  });

  it("renders the backend's rows as-is: no client-side re-filtering", () => {
    // A second filter implementation on the client drifted from the
    // backend's and dropped rows AFTER lanes were solved, leaving every
    // survivor's edges as stubs. The payload is the view.
    expect(source).toContain("let filteredRows = $derived($graphStore.rows);");
    expect(source).not.toMatch(/filter\/(queryMemo|parseQuery)/);
    expect(source).not.toContain("createRowFilterMemo");
  });
});

describe("CommitTable graph horizontal overflow", () => {
  it("caps the gutter as a flex item so extra lanes overflow instead of shoving commits", () => {
    // Flex items default to min-width:auto, which is the canvas content
    // width. Without an explicit 0-floor and a max-width lock, a 40-lane
    // graph grows the column and the commit list disappears off the right.
    expect(source).toContain("graphViewportBoxStyle");
    expect(source).toContain("graphContentBoxStyle");
    expect(source).toContain("min-w-0");
    expect(source).toContain("applyGraphGutterWheel");
    expect(source).toContain("panGraphHorizontally");
  });

  it("does not GPU-promote the scroll container (transform kills overflow in WKWebView)", () => {
    const classMatch = source.match(
      /bind:this=\{graphViewport\}\s+class="([^"]+)"/,
    );
    expect(classMatch?.[1]).toContain("overflow-x-auto");
    expect(classMatch?.[1]).not.toContain("gp-gpu");
  });

  it("renders the capped gutter as a horizontally scrollable pane", () => {
    const { body } = render(CommitTable);
    expect(body).toContain("gp-graph-hscroll");
    expect(body).toContain("overflow-x-auto");
    expect(body).toContain("min-width:0px");
    expect(body).toContain("max-width:");
    expect(body).toContain("flex-basis:");
  });

  it("advertises horizontal overflow with the shared chevron cue, not a title", () => {
    expect(source).toContain("ScrollCue");
    expect(source).toContain("hint={graphOverflow}");
    expect(source).not.toContain("showStartFade");
    expect(source).not.toContain("gp-edge-fade-start");
  });
});

describe("tag standing on graph chips", () => {
  it("reuses the loaded tag listing instead of asking git again", () => {
    // The graph reloads on every repo switch; a second command here would be a
    // per-load cost for a chip. repoStore.tags already carries the comparison.
    // How the standing attaches is graph/graphDecorations' (tested there).
    // Both inputs are strictly-equal deriveds: the map is rebuilt when the
    // refs or tags change, not on every commit-message keystroke.
    expect(source).toContain("const graphRefs = $derived($graphStore.refs);");
    expect(source).toContain("const repoTags = $derived($repoStore.tags);");
    expect(source).toContain("buildRefsByCommit(graphRefs, repoTags)");
    expect(source).not.toContain("cmd_tag_cleanup_plan");
    expect(source).not.toContain("cmd_list_tags");
  });
});

describe("CommitTable palette invalidation", () => {
  it("drops cached graph tiles only when the theme or accent changes", () => {
    // interfaceStore publishes a fresh object per preference write, so
    // `$interfaceStore.accent` inside the effect invalidated every tile on
    // unrelated emissions. The accent is read through a strictly-equal derived.
    expect(source).toContain("const graphAccent = $derived($interfaceStore.accent);");
    const marker = source.indexOf("    graphAccent;\n");
    expect(marker).toBeGreaterThan(-1);
    const start = source.lastIndexOf("$effect(() => {", marker);
    const effect = source.slice(start, source.indexOf("\n  });\n", marker));
    expect(effect).toContain("$themeStore;");
    expect(effect).toContain("graphCache.invalidate();");
    expect(effect).not.toContain("$interfaceStore");
  });

  it("repaints both commit graphs when a custom accent or theme changes", () => {
    // Switching between two dark themes rewrites the tokens the palette was
    // read from without touching the theme class or the accent id.
    const rail = readFileSync(new URL("./DiffHistoryGraph.svelte", import.meta.url), "utf8");
    for (const [file, text, prefix] of [
      ["CommitTable", source, "graphC"],
      ["DiffHistoryGraph", rail, "c"],
    ] as const) {
      const marker = text.indexOf(`    ${prefix}ustomTheme;\n`);
      expect(marker, file).toBeGreaterThan(-1);
      const effect = text.slice(text.lastIndexOf("$effect(() => {", marker), text.indexOf("\n  });\n", marker));
      expect(effect, file).toContain("cachedTheme = null;");
      expect(effect, file).not.toContain("$interfaceStore");
      for (const field of ["customAccent", "customTheme", "customThemeByAppearance"]) {
        const name = `${prefix}${field.slice(1)}`;
        expect(text, file).toContain(`const ${name} = $derived($interfaceStore.${field});`);
        expect(effect, file).toContain(`    ${name};\n`);
      }
    }
  });
});

describe("CommitTable failed and loading reloads", () => {
  it("exposes the error banner and progress bar to assistive tech", () => {
    const banner = source.slice(
      source.indexOf("{#if $graphStore.error && !$graphStore.isLoading}"),
      source.indexOf("class=\"relative isolate flex min-w-0 shrink-0"),
    );
    expect(banner).toContain('role="alert"');
    const bar = source.slice(source.indexOf("{#if $graphStore.isLoading}"), source.indexOf("{#if $graphStore.error && !$graphStore.isLoading}"));
    expect(bar).toContain('role="status"');
    expect(bar).toContain('aria-label="Loading commits"');
    expect(source).toContain("aria-busy={$graphStore.isLoading}");
  });

  it("retries the failed request at its own page size", () => {
    expect(source).toContain("$graphStore.errorRequest?.limit");
    expect(source).toContain("{ forceLimit: limit }");
  });

  it("dims the previous filter's rows and says so when a refining reload failed", () => {
    expect(source).toContain("$graphStore.errorRequest?.refining === true");
    expect(source).toContain("{previousFilterShown ? 'opacity-60' : ''}");
    expect(source).toContain("Showing the previous filter's results — the new filter failed to load.");
  });
});

describe("CommitTable scroll on a new filter", () => {
  const start = source.indexOf("const listFilterSignature = $derived");
  const block = source.slice(start, source.indexOf("// Theme changes are rare"));

  it("keys the reset on the normalized query and branch, and records a repository switch without scrolling", () => {
    expect(start).toBeGreaterThan(-1);
    expect(block).toContain("normalizeGraphQuery($filterStore.searchQuery)");
    expect(block).toContain('$filterStore.selectedBranch ?? ""');
    const switchBranch = block.slice(block.indexOf("path !== landedPath"), block.indexOf("if (loading) return;"));
    expect(switchBranch).toContain("landedSignature = signature;");
    expect(switchBranch).toContain("return;");
    expect(switchBranch).not.toContain("scrollTop");
  });

  it("scrolls only when rows land under a changed signature, never mid-load or on a same-signature reload", () => {
    expect(block).toContain("if (loading) return;");
    expect(block).toContain("if (!landed || signature === landedSignature) return;");
    expect(block).toContain("scrollTopForNewFilter({");
    expect(block).toContain("container.scrollTop = next;");
    expect(block).toContain("scrollTop = next;");
    expect(block.indexOf("if (loading) return;")).toBeLessThan(block.indexOf("scrollTopForNewFilter({"));
  });
});

describe("CommitTable single current commit", () => {
  it("highlights the row from the shared resolver, not from the repo store's id alone", () => {
    expect(source).toContain("resolveCurrentCommitId");
    expect(source).toContain("aria-selected={currentId === activeRow.id");
    expect(source).not.toContain("isSelected={$repoStore.selectedCommitId === row.id}");
    const selectedIdFn = source.slice(source.indexOf("function selectedId()"), source.indexOf("function paintLiveRowsOverlay"));
    expect(selectedIdFn).toContain("return currentId;");
  });

  it("reconciles the two stores on id changes only, reading everything else untracked", () => {
    // The reconciler moved out of the table into its own component, which
    // History › Graph mounts under both lists: with Graph on HEAD's moves the
    // table is not mounted, and the diff must still follow the selection.
    const reconciler = readFileSync(new URL("./CommitReconciler.svelte", import.meta.url), "utf8");
    const history = readFileSync(new URL("./HistoryView.svelte", import.meta.url), "utf8");
    expect(source).not.toContain("planCommitReconcile(");
    expect(history).toContain("<CommitReconciler />");
    expect(history.indexOf("<CommitReconciler />")).toBeGreaterThan(history.indexOf('{#if list === "moves"}'));
    expect(history.indexOf("<CommitReconciler />")).toBeGreaterThan(history.indexOf("{/if}", history.indexOf('{#if list === "moves"}')));
    const start = reconciler.indexOf("let reconcileSeen");
    expect(start).toBeGreaterThan(-1);
    const effect = reconciler.slice(start, reconciler.indexOf("</script>"));
    expect(effect).toContain("planCommitReconcile(");
    expect(effect).toContain("untrack(() => {");
    expect(effect).toContain("get(repoStore)");
    expect(effect).toContain("graphStore.selectCommit(row)");
    expect(effect).toContain("repoStore.selectCommitDiff(plan.loadDiffId)");
    expect(effect).not.toContain("$repoStore");
    // A whole range names no file; without its kind the diff would be replaced.
    expect(effect).toContain('repo.selectionKind === "range" ||');
  });
});

describe("CommitTable keyboard navigation inside scrolled slices", () => {
  it("routes stepCommitSelection through scrollTopForSteppedCommit with sliceStart instead of local nextIndex", () => {
    const start = source.indexOf("function stepCommitSelection(");
    expect(start).toBeGreaterThan(-1);
    const body = source.slice(start, source.indexOf("\n  }\n", start) + 4);
    expect(body).toContain("scrollTopForSteppedCommit({");
    expect(body).toContain("sliceStart,");
    expect(body).toContain("nextIndex,");
    expect(body).not.toContain("const targetTop = nextIndex * rowHeight");
  });

  it("keeps j and k scrollTop anchored to (sliceStart + nextIndex) * rowHeight when sliceStart > 0", () => {
    const rowHeight = 32;
    const containerHeight = 480;
    const sliceStart = 1000;

    // Viewport is currently scrolled around absolute row 1005 (scrollTop = 32160).
    // Stepping down (j) to local nextIndex 6 (absolute row 1006, targetTop = 32192)
    // is already visible and must NOT jump back near row 0.
    const visibleScrollTop = 1005 * rowHeight;
    expect(
      scrollTopForSteppedCommit({
        sliceStart,
        nextIndex: 6,
        rowHeight,
        scrollTop: visibleScrollTop,
        containerHeight,
      }),
    ).toBeNull();

    // Stepping down (j) past the bottom edge to local nextIndex 25 (absolute row 1025)
    // scrolls to (sliceStart + nextIndex) * rowHeight - floor(containerHeight / 3).
    const nextDown = scrollTopForSteppedCommit({
      sliceStart,
      nextIndex: 25,
      rowHeight,
      scrollTop: visibleScrollTop,
      containerHeight,
    });
    expect(nextDown).toBe((sliceStart + 25) * rowHeight - Math.floor(containerHeight / 3));

    // Stepping up (k) above the top edge to local nextIndex 2 (absolute row 1002)
    // scrolls relative to (sliceStart + 2) * rowHeight, never near row 0.
    const nextUp = scrollTopForSteppedCommit({
      sliceStart,
      nextIndex: 2,
      rowHeight,
      scrollTop: visibleScrollTop,
      containerHeight,
    });
    expect(nextUp).toBe((sliceStart + 2) * rowHeight - Math.floor(containerHeight / 3));
    expect(nextUp!).toBeGreaterThan(sliceStart * rowHeight - containerHeight);
  });
});

describe("CommitTable multi-commit selection and batch replay", () => {
  it("tracks multi-selection state while preserving single-commit isSelected highlighting", () => {
    expect(source).toContain("const isSelected = curSel === row.id;");
    expect(source).toContain("applyCommitSelection");
    expect(source).toContain("orderedReplayCommitIds");
    expect(source).toContain("pruneCommitSelection");
    expect(source).toContain("const isMultiSelected = multiCount > 1 && selectedCommitIds.has(row.id);");
    expect(source).toContain("batchReplayCommitIds={selectedCommitIds.size > 1 && selectedCommitIds.has(contextMenuState.row.id) ? orderedSelectedCommitIds : []}");
  });

  it("clears multi-selection on Escape and when the repository or filter changes", () => {
    expect(source).toContain('event.key === "Escape" && selectedCommitIds.size > 1');
    expect(source).toContain("clearMultiSelection()");
    expect(source).toContain("path !== selectionRepoPath || signature !== selectionFilterSignature");
  });
});

describe("CommitTable store publishes", () => {
  // graphStore, repoStore and interfaceStore publish a fresh object per
  // emission; repoStore does so on every commit-message keystroke and status
  // poll. A bare `$store.field` inside an effect tracks the whole store.
  function effectAround(marker: string): string {
    const at = source.indexOf(marker);
    expect(at).toBeGreaterThan(-1);
    const start = source.lastIndexOf("$effect(() => {", at);
    return source.slice(start, source.indexOf("\n  });\n", at));
  }

  it("repaints the canvas only when a painted input changes and decouples scroll from effects", () => {
    const dataEffect = effectAround("    graphCrossingEdges;\n");
    expect(dataEffect).toContain("schedulePaint();");
    expect(dataEffect).not.toMatch(/\$(graphStore|interfaceStore|repoStore)\b/);
    expect(dataEffect).not.toContain("startIndex");
    expect(dataEffect).not.toContain("endIndex");
    expect(dataEffect).not.toContain("scrollTop");

    const densityEffect = effectAround("renderer.setGlobalDensity(uiDensity);");
    expect(densityEffect).toContain("schedulePaint();");
    expect(densityEffect).not.toContain("startIndex");
    expect(densityEffect).not.toContain("endIndex");
    expect(densityEffect).not.toContain("scrollTop");
  });

  it("renders commit rows on the unified canvas with zero CommitRow mounts and an ARIA listbox overlay", () => {
    expect(source).not.toContain("<CommitRow");
    expect(source).not.toContain("./CommitRow.svelte");
    expect(source).not.toContain("wrappedChildren");
    expect(source).toContain("resolveGraphRowAt");
    expect(source).toContain("paintCommitRowStatic");
    expect(source).toContain("paintCommitRowOverlay");
    expect(source).toContain("paintCommitSkeletonRow");
    expect(source).toContain('role="listbox"');
    expect(source).toContain("aria-activedescendant");
    expect(source).toContain('data-commit-row-dom-count="0"');
  });

  it("asks for a viewport slice only when the handle, repository or window moves", () => {
    const effect = effectAround("void graphStore.requestViewportRange(");
    expect(effect).toContain("const handle = graphHandle;");
    expect(effect).not.toMatch(/\$(graphStore|interfaceStore|repoStore)\b/);
    expect(source).toContain("const graphHandle = $derived($graphStore.graphHandle);");
    // A same-handle reload resets the window to slice 0: the rows' identity
    // keeps that re-request, which the whole-store read used to do by accident.
    expect(effect).toContain("void filteredRows;");
    // A load aborts the slice in flight, and an unchanged reload keeps every
    // row identity: the load settling is what re-asks for the aborted range.
    expect(effect).toContain("void graphLoading;");
  });

  it("re-measures the lane gutter and scroll landing from strictly-equal inputs", () => {
    expect(source).toContain("renderer.measureWidth(filteredRows, graphMaxLane)");
    expect(source).toContain("widthMode: graphWidthMode,");
    const landing = effectAround("const loading = graphLoading;");
    expect(landing).not.toMatch(/\$(graphStore|interfaceStore|repoStore)\b/);
  });

  it("hands every row a strictly-equal timestamp style", () => {
    expect(source).toContain("const timestampStyle = $derived($interfaceStore.timestampStyle);");
    expect(source).not.toContain("timestampStyle={$interfaceStore.timestampStyle}");
  });
});

describe("CommitTable keyboard stepping", () => {
  it("scrolls and scopes the shortcut through the bound list container", () => {
    // `scrollEl` was never declared: stepping kept the selection but never
    // scrolled the row into view, and the shortcut guard saw no surface.
    expect(source).not.toMatch(/\bscrollEl\b/);
    const step = source.slice(source.indexOf("function stepCommitSelection"), source.indexOf("return true;\n  }", source.indexOf("function stepCommitSelection")));
    expect(step).toContain("scrollTop: container.scrollTop,");
    expect(step).toContain("container.scrollTop = nextScrollTop;");
    expect(source).toContain("!isSurfaceShortcutVisible(container)");
  });
});

describe("CommitTable filtered to nothing", () => {
  it("offers a Clear filters button the pointer can reach", () => {
    // The overlay is pointer-events-none, so a button in it is inert unless
    // its own wrapper takes the pointer back.
    const start = source.indexOf("{#if totalCommits === 0 && !$graphStore.isLoading");
    const block = source.slice(start, source.indexOf("{#if $graphStore.hasMore}", start));
    const filtered = block.slice(block.indexOf("{:else}"));
    expect(filtered).toMatch(/pointer-events-auto[\s\S]*No commits match the filters/);
    expect(filtered).toContain('label: "Clear filters", onClick: () => filterStore.clear()');
  });
});
