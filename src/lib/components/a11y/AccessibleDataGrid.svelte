<script lang="ts" generics="T">
  /**
   * Headless accessible 2D data grid primitive enforcing strict WAI-ARIA 1.2
   * `role="grid"` -> `role="row"` -> `role="gridcell"` (and optional
   * `role="rowheader"`) ownership.
   *
   * Implements single Tab-stop entry (roving `tabindex="0"` on the active cell,
   * `tabindex="-1"` on all other cells) and 2D keyboard navigation
   * (`ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Home`, `End`,
   * `Ctrl+Home`, `Ctrl+End`) per WCAG 2.2 SC 2.1.1.
   */
  import type { Snippet } from "svelte";
  import { findFirstEnabledCell, nextGridCell, type GridCoord } from "./gridNav";

  interface Props {
    /** 2D matrix of cells: `rows[rowIndex][colIndex]`. */
    rows: readonly (readonly T[])[];
    /** Accessible name for `role="grid"`. */
    ariaLabel: string;
    /** Required accessible name builder for every `role="gridcell"`. */
    cellLabel: (cell: T, rowIndex: number, colIndex: number) => string;
    /** Optional predicate marking empty/spacer cells as non-interactive. */
    isCellDisabled?: (cell: T, rowIndex: number, colIndex: number) => boolean;
    /** Renders the visual contents inside each `role="gridcell"`. */
    cell: Snippet<[cell: T, rowIndex: number, colIndex: number, isFocused: boolean]>;
    /** Optional row header rendered as `<div role="rowheader">` at the start of each row. */
    rowHeader?: Snippet<[rowIndex: number]>;
    /** Optional class for the `role="grid"` container. */
    class?: string;
    /** Optional class for each `role="row"` element. */
    rowClass?: string;
    /** Optional class for the `role="rowheader"` element. */
    rowHeaderClass?: string;
    /**
     * Optional wrapper class around the row's cells (e.g. `flex-1 grid grid-cols-24 gap-1`).
     * Rendered with `role="presentation"` so `role="row"` -> `role="gridcell"`
     * ownership remains intact.
     */
    cellsWrapperClass?: string;
    /** Optional class or class builder for each `role="gridcell"`. */
    cellClass?: string | ((cell: T, rowIndex: number, colIndex: number) => string);
    /** Optional title/tooltip builder for each `role="gridcell"`. */
    cellTitle?: (cell: T, rowIndex: number, colIndex: number) => string | undefined;
    /** Called when a cell is activated via click, Enter, or Space. */
    onActivate?: (cell: T, rowIndex: number, colIndex: number) => void;
    /** Called when a cell receives keyboard focus or pointer hover. */
    onFocusCell?: (cell: T, rowIndex: number, colIndex: number) => void;
    /** Called when pointer leaves a cell or grid loses focus. */
    onBlurCell?: () => void;
  }

  let {
    rows,
    ariaLabel,
    cellLabel,
    isCellDisabled,
    cell,
    rowHeader,
    class: className = "",
    rowClass = "",
    rowHeaderClass = "",
    cellsWrapperClass = "",
    cellClass = "",
    cellTitle,
    onActivate,
    onFocusCell,
    onBlurCell,
  }: Props = $props();

  let gridEl: HTMLDivElement | undefined = $state();
  let rowCount = $derived(rows.length);
  let colCount = $derived(rows[0]?.length ?? 0);

  function cellDisabledAt(r: number, c: number): boolean {
    const rowData = rows[r];
    if (!rowData || c < 0 || c >= rowData.length) return true;
    return isCellDisabled ? isCellDisabled(rowData[c], r, c) : false;
  }

  let focused = $state<GridCoord>({ row: 0, col: 0 });

  // Ensure the roving tabindex always sits on a valid, enabled cell whenever
  // the grid dimensions or disabled mask change.
  let activeCoord = $derived.by<GridCoord>(() => {
    if (
      focused.row >= 0 &&
      focused.row < rowCount &&
      focused.col >= 0 &&
      focused.col < colCount &&
      !cellDisabledAt(focused.row, focused.col)
    ) {
      return focused;
    }
    return findFirstEnabledCell(rowCount, colCount, cellDisabledAt);
  });

  function resolveCellClass(item: T, r: number, c: number): string {
    return typeof cellClass === "function" ? cellClass(item, r, c) : cellClass;
  }

  function focusCellNode(coord: GridCoord) {
    const el = gridEl?.querySelector<HTMLElement>(
      `[role="gridcell"][data-grid-row="${coord.row}"][data-grid-col="${coord.col}"]`
    );
    el?.focus();
  }

  function handleCellKeydown(item: T, r: number, c: number, event: KeyboardEvent) {
    if (event.key === "Enter" || event.key === " ") {
      if (onActivate && !cellDisabledAt(r, c)) {
        event.preventDefault();
        onActivate(item, r, c);
      }
      return;
    }

    if (event.altKey || event.metaKey) return;
    const next = nextGridCell(
      { row: r, col: c },
      rowCount,
      colCount,
      event.key,
      event.ctrlKey,
      cellDisabledAt,
    );
    if (!next) return;

    event.preventDefault();
    focused = next;
    focusCellNode(next);
  }
</script>

<div
  bind:this={gridEl}
  role="grid"
  tabindex="-1"
  aria-label={ariaLabel}
  aria-rowcount={rowCount}
  aria-colcount={colCount}
  class={className}
  onmouseleave={() => onBlurCell?.()}
>
  {#each rows as rowItems, r (r)}
    <div role="row" aria-rowindex={r + 1} class={rowClass}>
      {#if rowHeader}
        <div role="rowheader" class={rowHeaderClass}>
          {@render rowHeader(r)}
        </div>
      {/if}

      {#snippet rowCells()}
        {#each rowItems as item, c (c)}
          {@const disabled = isCellDisabled ? isCellDisabled(item, r, c) : false}
          {@const isFocused = !disabled && activeCoord.row === r && activeCoord.col === c}
          <div
            role="gridcell"
            aria-colindex={c + 1}
            aria-label={cellLabel(item, r, c)}
            aria-disabled={disabled ? "true" : undefined}
            tabindex={isFocused ? 0 : -1}
            data-grid-row={r}
            data-grid-col={c}
            title={cellTitle?.(item, r, c)}
            class={resolveCellClass(item, r, c)}
            onclick={() => {
              if (!disabled) {
                focused = { row: r, col: c };
                onActivate?.(item, r, c);
              }
            }}
            onkeydown={(e) => handleCellKeydown(item, r, c, e)}
            onfocus={() => {
              if (!disabled) {
                focused = { row: r, col: c };
                onFocusCell?.(item, r, c);
              }
            }}
            onmouseenter={() => {
              if (!disabled) onFocusCell?.(item, r, c);
            }}
          >
            {@render cell(item, r, c, isFocused)}
          </div>
        {/each}
      {/snippet}

      {#if cellsWrapperClass}
        <div role="presentation" class={cellsWrapperClass}>
          {@render rowCells()}
        </div>
      {:else}
        {@render rowCells()}
      {/if}
    </div>
  {/each}
</div>
