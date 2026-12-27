<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** JSON, JSON with comments and JSON Lines as a collapsible tree. */
  import { untrack } from "svelte";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Copy from "@lucide/svelte/icons/copy";
  import { copyText } from "../../../desktop/clipboard";
  import { isJsonLines, previewExtension } from "../../../files/preview/formats";
  import {
    carryCollapsed,
    collapseAll,
    initialCollapsed,
    isExpandable,
    jsonPath,
    jsonRowSummary,
    jsonValueText,
    MAX_JSON_BAD_LINES,
    MAX_JSON_NODES,
    parseJsonDocument,
    positionOf,
    visibleJsonNodes,
    type JsonKind,
  } from "../../../files/preview/jsonTree";
  import { densityStore } from "../../../stores/densityStore";
  import { toastStore } from "../../../stores/toastStore";
  import { rowHeight } from "../../../ui/density";
  import ScrollCue from "../../ScrollCue.svelte";
  import VirtualList from "../../VirtualList.svelte";

  let {
    filePath,
    repoPath,
    text,
    onGoToLine,
  }: {
    filePath: string;
    repoPath: string | null;
    /** The unsaved draft when there is one: the tree shows what is being edited. */
    text: string;
    onGoToLine: (line: number, column: number) => void;
  } = $props();

  const uid = $props.id();
  const REPARSE_DELAY_MS = 150;
  const MAX_INDENT_DEPTH = 24;

  const parse = (path: string, source: string) => parseJsonDocument(source, { lines: isJsonLines(path) });
  const fileKey = $derived(`${repoPath ?? ""}\0${filePath}`);

  let doc = $state.raw(untrack(() => parse(filePath, text)));
  let collapsed = $state.raw<ReadonlySet<number>>(untrack(() => initialCollapsed(doc)));
  let selected = $state(0);
  let scrollTop = $state(0);
  let bar: HTMLDivElement | undefined = $state();
  let host: HTMLDivElement | undefined = $state();
  let shownKey = untrack(() => fileKey);

  // Another file is read at once. The same file re-reads after typing pauses,
  // and keeps what was folded.
  $effect(() => {
    const key = fileKey;
    const path = filePath;
    const source = text;
    return untrack(() => {
      if (key !== shownKey) {
        shownKey = key;
        doc = parse(path, source);
        collapsed = initialCollapsed(doc);
        selected = 0;
        scrollTop = 0;
        return;
      }
      if (source === doc.text) return;
      const timer = setTimeout(() => {
        const next = parse(path, source);
        collapsed = carryCollapsed(doc, collapsed, next);
        doc = next;
        selected = 0;
      }, REPARSE_DELAY_MS);
      return () => clearTimeout(timer);
    });
  });

  const ROW = $derived(rowHeight("fileTree", $densityStore));
  const rows = $derived(visibleJsonNodes(doc, collapsed));
  const strict = $derived(previewExtension(filePath) !== "jsonc" && previewExtension(filePath) !== "code-workspace");

  const INK: Record<JsonKind, string> = {
    object: "text-textMuted",
    array: "text-textMuted",
    lines: "text-textMuted",
    string: "text-syntax-string",
    number: "text-syntax-number",
    boolean: "text-syntax-keyword",
    null: "text-syntax-keyword",
  };

  function toggle(index: number) {
    if (!isExpandable(doc.nodes[index])) return;
    const next = new Set(collapsed);
    if (!next.delete(index)) next.add(index);
    collapsed = next;
  }

  function select(index: number) {
    selected = index;
    const position = rows.indexOf(index);
    const height = host?.clientHeight ?? 0;
    if (position < 0 || !height) return;
    if (position * ROW < scrollTop) scrollTop = position * ROW;
    else if ((position + 1) * ROW > scrollTop + height) scrollTop = (position + 1) * ROW - height;
  }

  function onKeydown(event: KeyboardEvent) {
    const node = doc.nodes[selected];
    if (!node || event.altKey) return;
    if (event.metaKey || event.ctrlKey) {
      if (event.key.toLowerCase() !== "c" || window.getSelection()?.toString()) return;
      event.preventDefault();
      void copy(event.shiftKey ? "path" : "value");
      return;
    }
    const position = rows.indexOf(selected);
    const open = isExpandable(node) && !collapsed.has(selected);
    if (event.key === "ArrowDown") select(rows[Math.min(rows.length - 1, position + 1)]);
    else if (event.key === "ArrowUp") select(rows[Math.max(0, position - 1)]);
    else if (event.key === "Home") select(rows[0]);
    else if (event.key === "End") select(rows[rows.length - 1]);
    else if (event.key === "ArrowRight") {
      if (open) select(selected + 1);
      else toggle(selected);
    } else if (event.key === "ArrowLeft") {
      if (open) toggle(selected);
      else if (node.parent >= 0) select(node.parent);
    } else if (event.key === "Enter" || event.key === " ") toggle(selected);
    else return;
    event.preventDefault();
  }

  function onClick(event: MouseEvent) {
    const target = event.target as Element;
    const row = target.closest<HTMLElement>("[data-node]");
    if (!row) return;
    const index = Number(row.dataset.node);
    selected = index;
    if (target.closest("[data-chevron]") || event.detail === 2) toggle(index);
  }

  async function copy(what: "path" | "value") {
    const value = what === "path" ? jsonPath(doc, selected) : jsonValueText(doc, selected);
    if (!value) {
      toastStore.info("This value is empty.");
      return;
    }
    if (!(await copyText(value))) toastStore.error("Couldn't copy to clipboard");
  }

  function goToSelected() {
    const { line, column } = positionOf(doc.text, doc.nodes[selected].start);
    onGoToLine(line, column);
  }
</script>

<div class="flex-1 min-h-0 flex flex-col" data-testid="json-tree-view">
  <div class="relative shrink-0" data-tip-place="above">
    <div bind:this={bar} class="gp-header-scroll">
      <div class="flex items-center gap-1.5 px-3 pb-1.5 min-w-max w-full">
        <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => (collapsed = new Set())}>Expand all</button>
        <button
          type="button"
          class="gp-btn text-meta"
          data-size="sm"
          onclick={() => {
            collapsed = collapseAll(doc);
            selected = 0;
            scrollTop = 0;
          }}>Collapse all</button
        >
        {#if doc.nodes[selected]}
          <span class="font-mono text-meta text-textMuted max-w-96 truncate" data-testid="json-path">{jsonPath(doc, selected)}</span>
          <div class="ml-auto flex items-center gap-1.5">
            <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => copy("path")}>
              <Copy size={11} /><span>Copy path</span>
            </button>
            <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => copy("value")}>
              <Copy size={11} /><span>Copy value</span>
            </button>
            <button type="button" class="gp-btn text-meta" data-size="sm" onclick={goToSelected}>Show in source</button>
          </div>
        {/if}
      </div>
    </div>
    <ScrollCue target={bar} axis="x" />
  </div>

  {#if doc.problemCount > 0}
    <div class="shrink-0 mx-3! mb-1.5! gp-notice text-meta flex-col! gap-0.5! max-h-32 overflow-auto gp-scroll" data-tone="danger" role="status" data-testid="json-problems">
      {#each doc.problems as problem, i (i)}
        <div class="flex items-center gap-2">
          <button type="button" class="font-mono underline shrink-0" onclick={() => onGoToLine(problem.line, problem.column)}>
            Line {problem.line}, column {problem.column}
          </button>
          <span>{problem.message}.</span>
        </div>
      {/each}
      {#if doc.problemCount > doc.problems.length}
        <div>And {(doc.problemCount - doc.problems.length).toLocaleString()} more problems.</div>
      {/if}
      {#if doc.nodes.length > 0}
        <div>The tree shows what could be read.</div>
      {/if}
    </div>
  {/if}
  {#if doc.truncated}
    <div class="shrink-0 mx-3! mb-1.5! gp-notice text-meta" data-tone="warn" role="status" data-testid="json-truncated">
      {#if doc.tooManyBadLines}
        Stopped after {MAX_JSON_BAD_LINES.toLocaleString()} lines that couldn't be read. Later lines are not included.
      {:else}
        Showing the first {MAX_JSON_NODES.toLocaleString()} values. Counts and values after that are not included.
      {/if}
    </div>
  {/if}
  {#if doc.relaxed && strict}
    <div class="shrink-0 mx-3 mb-1.5 text-meta text-textMuted" role="status" data-testid="json-relaxed">
      This file has comments or trailing commas, which strict JSON does not allow.
    </div>
  {/if}

  <!-- One focus stop; the arrow keys move the active row (WAI-ARIA tree pattern). -->
  <div
    bind:this={host}
    class="flex-1 min-h-0 flex flex-col font-mono text-meta"
    role="tree"
    tabindex="0"
    aria-label="Contents of {filePath}"
    aria-activedescendant={doc.nodes[selected] ? `${uid}-${selected}` : undefined}
    onkeydown={onKeydown}
    onclick={onClick}
  >
    <VirtualList items={rows} rowHeight={ROW} bind:scrollTop contentWidth class="flex-1 min-h-0">
      {#snippet row(index: number | undefined)}
        {#if index !== undefined && doc.nodes[index]}
          {@const node = doc.nodes[index]}
          {@const expandable = isExpandable(node)}
          <div
            id="{uid}-{index}"
            class="flex items-center gap-1 pr-4 whitespace-pre cursor-default {index === selected
              ? 'bg-accent/15'
              : 'hover:bg-surfaceHover/50'}"
            style="height: {ROW}px; padding-left: {12 + Math.min(node.depth, MAX_INDENT_DEPTH) * 16}px;"
            role="treeitem"
            aria-level={node.depth + 1}
            aria-selected={index === selected}
            aria-expanded={expandable ? !collapsed.has(index) : undefined}
            data-node={index}
          >
            <span class="w-4 shrink-0 text-faint" data-chevron aria-hidden="true">
              {#if expandable}
                {#if collapsed.has(index)}<ChevronRight size={12} />{:else}<ChevronDown size={12} />{/if}
              {/if}
            </span>
            {#if node.key !== null}
              <span class="text-syntax-property">{typeof node.key === "string" && node.key.length > 200 ? `${node.key.slice(0, 200)}…` : node.key}</span><span class="text-textMuted">:</span>
            {/if}
            <span class={INK[node.kind]}>{jsonRowSummary(doc, index)}</span>
          </div>
        {/if}
      {/snippet}
    </VirtualList>
  </div>
</div>
