<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The table itself. Rows and columns are both windowed: a data file can be
   * long, wide or both, and only what is on screen is drawn. The header row
   * lives in the same scroller, so it cannot drift from the columns under it.
   */
  import { untrack } from "svelte";
  import ArrowDown from "@lucide/svelte/icons/arrow-down";
  import ArrowUp from "@lucide/svelte/icons/arrow-up";
  import Copy from "@lucide/svelte/icons/copy";
  import { copyText } from "../../../desktop/clipboard";
  import { observeResize } from "../../../dom/observeResize";
  import { clampScrollTop, computeWindow, ensureNonEmptyWindow } from "../../../dom/virtualWindow";
  import {
    clampColumnWidth,
    columnLabel,
    columnOffsets,
    columnWindow,
    delimitedRow,
    initialColumnWidths,
    MAX_CELL_CHARS,
    MAX_COLUMN_WIDTH,
    MIN_COLUMN_WIDTH,
    nextSort,
    tableColumnCount,
    tableRecords,
    tableView,
    type TableSort,
  } from "../../../files/preview/tableModel";
  import type { TablePreview } from "../../../files/preview/types";
  import { densityStore } from "../../../stores/densityStore";
  import { toastStore } from "../../../stores/toastStore";
  import { rowHeight } from "../../../ui/density";
  import { LAYERS } from "../../../ui/layers";
  import ScrollCue from "../../ScrollCue.svelte";

  let { table, name }: { table: TablePreview; name: string } = $props();

  const HEADER_HEIGHT = 28;
  const NUMBER_WIDTH = 64;
  const OVERSCAN = 8;
  const uid = $props.id();

  let headerRow = $state(true);
  let filter = $state("");
  let sort = $state<TableSort | null>(null);
  /** `record` indexes the records, not the rows on screen, so it survives a sort. */
  let selected = $state<{ record: number; column: number } | null>(null);
  let scroller: HTMLDivElement | undefined = $state();
  let bar: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);
  let scrollLeft = $state(0);
  let viewport = $state({ width: 0, height: 0 });

  const ROW = $derived(rowHeight("fileTree", $densityStore));
  const records = $derived(tableRecords(table, headerRow));
  const view = $derived(tableView(records, filter, sort));
  const columns = $derived(tableColumnCount(table));
  let widths = $state(untrack(() => initialColumnWidths(table, tableColumnCount(table))));
  // Widths someone set stay through a refresh; only a new number of columns starts over.
  $effect.pre(() => {
    if (columns !== untrack(() => widths.length)) widths = initialColumnWidths(table, columns);
  });
  const offsets = $derived(columnOffsets(widths));
  const totalWidth = $derived(NUMBER_WIDTH + offsets[offsets.length - 1]);

  const bodyHeight = $derived(Math.max(0, viewport.height - HEADER_HEIGHT));
  const rows = $derived(
    ensureNonEmptyWindow(
      computeWindow(clampScrollTop(scrollTop, view.length, ROW, bodyHeight), bodyHeight, view.length, ROW, OVERSCAN),
      view.length,
      ROW,
      bodyHeight,
    ),
  );
  const cols = $derived(columnWindow(offsets, scrollLeft, viewport.width));
  const drawnColumns = $derived(Array.from({ length: Math.max(0, cols.end - cols.start) }, (_, i) => cols.start + i));

  const current = $derived(
    selected && selected.record < records.length && selected.column < columns ? selected : null,
  );
  const currentText = $derived(current ? (records[current.record][current.column] ?? "") : "");

  /** Loaded rows against the rows in the file: the reader stops at a bound. */
  const total = $derived(table.total_rows + (headerRow || table.header.length === 0 ? 0 : 1));

  $effect(() => {
    const el = scroller;
    if (!el) return;
    return observeResize(el, (entries) => {
      const box = entries[0]?.contentRect;
      if (box) viewport = { width: box.width, height: box.height };
    });
  });

  function scrollIntoView(position: number, column: number) {
    if (!scroller) return;
    const top = position * ROW;
    if (top < scroller.scrollTop) scroller.scrollTop = top;
    else if (top + ROW > scroller.scrollTop + bodyHeight) scroller.scrollTop = top + ROW - bodyHeight;
    const left = offsets[column];
    const right = offsets[column + 1] + NUMBER_WIDTH;
    if (left < scroller.scrollLeft) scroller.scrollLeft = left;
    else if (right > scroller.scrollLeft + viewport.width) scroller.scrollLeft = right - viewport.width;
  }

  function onKeydown(event: KeyboardEvent) {
    if (!view.length || !columns) return;
    if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "c") {
      // Text dragged over in the cell strip is a copy of that text.
      if (!current || window.getSelection()?.toString()) return;
      event.preventDefault();
      void copy(event.shiftKey ? "row" : "cell");
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const at = current ? view.indexOf(current.record) : -1;
    let position = Math.max(0, at);
    let column = current?.column ?? 0;
    const page = Math.max(1, Math.floor(bodyHeight / ROW) - 1);
    if (event.key === "ArrowDown") position += at < 0 ? 0 : 1;
    else if (event.key === "ArrowUp") position -= 1;
    else if (event.key === "ArrowRight") column += 1;
    else if (event.key === "ArrowLeft") column -= 1;
    else if (event.key === "PageDown") position += page;
    else if (event.key === "PageUp") position -= page;
    else if (event.key === "Home") column = 0;
    else if (event.key === "End") column = columns - 1;
    else return;
    event.preventDefault();
    position = Math.max(0, Math.min(view.length - 1, position));
    column = Math.max(0, Math.min(columns - 1, column));
    selected = { record: view[position], column };
    scrollIntoView(position, column);
  }

  function onCellClick(event: MouseEvent) {
    const cell = (event.target as Element).closest<HTMLElement>("[data-cell]");
    if (!cell) return;
    const [record, column] = cell.dataset.cell!.split(":").map(Number);
    selected = { record, column };
  }

  async function copy(what: "cell" | "row") {
    if (!current) return;
    const text = what === "cell" ? currentText : delimitedRow(records[current.record]);
    // The clipboard helper reports an empty string as a failure; there is nothing to copy.
    if (!text) {
      toastStore.info(what === "cell" ? "This cell is empty." : "This row is empty.");
      return;
    }
    if (!(await copyText(text))) toastStore.error("Couldn't copy to clipboard");
  }

  let stopResize: (() => void) | null = null;
  $effect(() => () => stopResize?.());

  function startResize(event: PointerEvent, column: number) {
    if (event.button !== 0) return;
    event.preventDefault();
    stopResize?.();
    const from = event.clientX;
    const width = widths[column];
    const move = (e: PointerEvent) => (widths[column] = clampColumnWidth(width + e.clientX - from));
    const stop = () => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", stop);
      window.removeEventListener("pointercancel", stop);
      stopResize = null;
    };
    stopResize = stop;
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", stop);
    window.addEventListener("pointercancel", stop);
  }

  function resizeKey(event: KeyboardEvent, column: number) {
    const step = event.key === "ArrowLeft" ? -16 : event.key === "ArrowRight" ? 16 : 0;
    if (!step) return;
    event.preventDefault();
    event.stopPropagation();
    widths[column] = clampColumnWidth(widths[column] + step);
  }

  function toggleHeader() {
    // The header record becomes record 0, so every other record moves by one.
    const shift = headerRow ? 1 : -1;
    headerRow = !headerRow;
    if (selected && table.header.length) {
      const record = selected.record + shift;
      selected = record < 0 ? null : { ...selected, record };
    }
  }

  function drawn(text: string | undefined): string {
    if (!text) return "";
    // One line per row: a line break is marked here and kept in the strip below and in a copy.
    text = text.slice(0, MAX_CELL_CHARS + 2).replace(/\r\n|\r|\n/g, "↵");
    return text.length > MAX_CELL_CHARS ? `${text.slice(0, MAX_CELL_CHARS)}…` : text;
  }
</script>

<div class="flex-1 min-h-0 flex flex-col" data-testid="table-view">
  <div class="relative shrink-0" data-tip-place="above">
    <div bind:this={bar} class="gp-header-scroll">
      <div class="flex items-center gap-2 px-3 pb-1.5 min-w-max w-full">
        <input
          class="gp-field w-48"
          data-size="sm"
          type="search"
          placeholder="Filter rows"
          aria-label="Filter rows"
          data-preview-filter
          bind:value={filter}
        />
        <button
          type="button"
          class="gp-btn text-meta {headerRow ? 'border-accent/65 bg-accent/15 text-accent' : ''}"
          data-size="sm"
          aria-pressed={headerRow}
          title="Use the first row as column names"
          onclick={toggleHeader}
        >
          Header row
        </button>
        <span class="text-textMuted text-meta tabular-nums" role="status" data-testid="table-count">
          {filter.trim() ? `${view.length.toLocaleString()} of ` : ""}{records.length.toLocaleString()}
          {records.length === 1 ? "row" : "rows"}, {columns.toLocaleString()}
          {columns === 1 ? "column" : "columns"}
        </span>
        {#if table.ragged_rows > 0}
          <span class="gp-chip" data-tone="warn" title="Rows with more or fewer fields than the header">
            {table.ragged_rows.toLocaleString()} uneven {table.ragged_rows === 1 ? "row" : "rows"}
          </span>
        {/if}
        <div class="ml-auto flex items-center gap-1.5">
          <button type="button" class="gp-btn text-meta" data-size="sm" disabled={!current} onclick={() => copy("cell")}>
            <Copy size={11} /><span>Copy cell</span>
          </button>
          <button type="button" class="gp-btn text-meta" data-size="sm" disabled={!current} onclick={() => copy("row")}>
            <Copy size={11} /><span>Copy row</span>
          </button>
        </div>
      </div>
    </div>
    <ScrollCue target={bar} axis="x" />
  </div>

  {#if table.truncated}
    <div class="shrink-0 mx-3! mb-1.5! gp-notice text-meta" data-tone="warn" role="status" data-testid="table-truncated">
      <span>{#if table.rows.length < table.total_rows}
        Showing the first {records.length.toLocaleString()} of at least {total.toLocaleString()} rows. Filter and sort cover
        only the rows shown.
      {/if}
      Very long cells and columns past the limit are cut. The source has all of it.</span>
    </div>
  {/if}

  <div class="relative flex-1 min-h-0">
    <!-- The grid takes focus once and moves its active cell with the arrow keys (WAI-ARIA grid pattern). -->
    <div
      bind:this={scroller}
      class="absolute inset-0 overflow-auto gp-scroll font-mono text-meta"
      role="grid"
      tabindex="0"
      aria-label="Rows of {name}"
      aria-rowcount={view.length + 1}
      aria-colcount={columns + 1}
      aria-activedescendant={current ? `${uid}-${current.record}-${current.column}` : undefined}
      onscroll={(event) => {
        scrollTop = event.currentTarget.scrollTop;
        scrollLeft = event.currentTarget.scrollLeft;
      }}
      onkeydown={onKeydown}
      onclick={onCellClick}
      data-testid="table-scroller"
    >
      <div
        class="sticky top-0 bg-surface font-sans font-semibold text-textPrimary select-none"
        style="height: {HEADER_HEIGHT}px; width: {totalWidth}px; z-index: {LAYERS.STICKY};"
        role="row"
        aria-rowindex={1}
      >
        <div
          class="sticky left-0 bg-surface h-full flex items-center justify-end px-2 text-faint font-normal"
          style="width: {NUMBER_WIDTH}px; z-index: {LAYERS.STICKY};"
          role="columnheader"
          aria-colindex={1}
        >
          Row
        </div>
        {#each drawnColumns as column (column)}
          {@const direction = sort?.column === column ? sort.direction : null}
          <div
            class="absolute top-0 h-full flex items-stretch"
            style="left: {NUMBER_WIDTH + offsets[column]}px; width: {widths[column]}px;"
            role="columnheader"
            aria-colindex={column + 2}
            aria-sort={direction === "asc" ? "ascending" : direction === "desc" ? "descending" : "none"}
          >
            <button
              type="button"
              class="flex-1 min-w-0 flex items-center gap-1 px-2 text-left hover:text-accent"
              title="Sort by {columnLabel(table, column, headerRow)}"
              onclick={() => (sort = nextSort(sort, column))}
            >
              <span class="truncate">{drawn(columnLabel(table, column, headerRow))}</span>
              {#if direction === "asc"}<ArrowUp size={11} class="shrink-0 text-accent" />{/if}
              {#if direction === "desc"}<ArrowDown size={11} class="shrink-0 text-accent" />{/if}
            </button>
            <!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing. -->
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
            <div
              class="w-1.5 shrink-0 cursor-col-resize hover:bg-accent/50 focus-visible:bg-accent"
              role="separator"
              tabindex="0"
              aria-orientation="vertical"
              aria-label="Width of {columnLabel(table, column, headerRow)}"
              aria-valuemin={MIN_COLUMN_WIDTH}
              aria-valuemax={MAX_COLUMN_WIDTH}
              aria-valuenow={widths[column]}
              onpointerdown={(event) => startResize(event, column)}
              onkeydown={(event) => resizeKey(event, column)}
            ></div>
          </div>
        {/each}
      </div>

      <div class="relative" style="height: {view.length * ROW}px; width: {totalWidth}px;" role="rowgroup">
        {#each { length: rows.end - rows.start } as _, i}
          {@const position = rows.start + i}
          {@const record = view[position]}
          <div
            class="absolute left-0 hover:bg-surfaceHover/50 {position % 2 ? 'bg-surface/40' : ''}"
            style="top: {position * ROW}px; height: {ROW}px; width: {totalWidth}px;"
            role="row"
            aria-rowindex={position + 2}
          >
            <div
              class="sticky left-0 h-full flex items-center justify-end px-2 bg-background text-faint tabular-nums select-none"
              style="width: {NUMBER_WIDTH}px; z-index: {LAYERS.STICKY - 1};"
              role="rowheader"
              aria-colindex={1}
            >
              {record + 1}
            </div>
            {#each drawnColumns as column (column)}
              {@const active = current?.record === record && current.column === column}
              <div
                id="{uid}-{record}-{column}"
                class="absolute top-0 h-full flex items-center px-2 {active
                  ? 'bg-accent/15 outline outline-1 -outline-offset-1 outline-accent'
                  : ''}"
                style="left: {NUMBER_WIDTH + offsets[column]}px; width: {widths[column]}px;"
                role="gridcell"
                aria-colindex={column + 2}
                aria-selected={active}
                data-cell="{record}:{column}"
              >
                <span class="truncate text-textPrimary whitespace-pre">{drawn(records[record][column])}</span>
              </div>
            {/each}
          </div>
        {/each}
      </div>
      {#if !view.length}
        <p class="sticky left-0 p-6 font-sans text-textMuted" role="status">
          {filter.trim() ? "No rows match this filter." : "This file has no rows."}
        </p>
      {/if}
    </div>
    <ScrollCue target={scroller} axis="x" />
  </div>

  {#if current}
    <!-- The whole cell: the grid clips long and multi-line values. -->
    <div class="shrink-0 px-3 py-1.5 max-h-28 overflow-auto gp-scroll text-meta" data-testid="table-cell-value">
      <span class="text-textMuted">Row {current.record + 1}, {columnLabel(table, current.column, headerRow)}:</span>
      <span class="font-mono text-textPrimary whitespace-pre-wrap wrap-anywhere select-text">{currentText || "(empty)"}</span>
    </div>
  {/if}
</div>
