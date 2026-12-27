<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Every byte of a file: offsets, hex and ASCII, with a jump, a search and
   * the selected byte read as each number type.
   */
  import { untrack } from "svelte";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronUp from "@lucide/svelte/icons/chevron-up";
  import {
    asciiChar,
    findBytes,
    HEX_ROW_BYTES,
    hexByte,
    hexOffset,
    inspectBytes,
    parseHexBytes,
    parseOffset,
  } from "../../../files/hexDump";
  import { densityStore } from "../../../stores/densityStore";
  import { rowHeight } from "../../../ui/density";
  import ScrollCue from "../../ScrollCue.svelte";
  import VirtualList from "../../VirtualList.svelte";

  let { bytes, name }: { bytes: Uint8Array; name: string } = $props();

  const uid = $props.id();
  const columns = Array.from({ length: HEX_ROW_BYTES }, (_, i) => i);

  let selected = $state(0);
  let scrollTop = $state(0);
  let offsetText = $state("");
  let query = $state("");
  let searchHex = $state(true);
  /** The match last stepped to; -1 before the first step. */
  let match = $state(-1);
  let bar: HTMLDivElement | undefined = $state();
  let host: HTMLDivElement | undefined = $state();

  const ROW = $derived(rowHeight("code", $densityStore));
  const rowCount = $derived(Math.ceil(bytes.length / HEX_ROW_BYTES));
  const cursor = $derived(Math.max(0, Math.min(selected, bytes.length - 1)));
  const inspected = $derived(bytes.length ? inspectBytes(bytes, cursor) : []);

  const badOffset = $derived(offsetText.trim() !== "" && parseOffset(offsetText, bytes.length) === null);
  const needle = $derived(
    !query ? null : searchHex ? parseHexBytes(query) : new TextEncoder().encode(query),
  );
  const matches = $derived(needle ? findBytes(bytes, needle) : { offsets: [], truncated: false });
  const searchStatus = $derived.by(() => {
    if (!query) return "";
    if (!needle) return "Enter whole bytes, such as 4D 5A";
    if (!matches.offsets.length) return "No matches";
    const total = `${matches.offsets.length.toLocaleString()}${matches.truncated ? "+" : ""}`;
    return match < 0 ? `${total} ${matches.offsets.length === 1 ? "match" : "matches"}` : `${(match + 1).toLocaleString()} of ${total}`;
  });

  // Another file starts at its top. By value: every parent update invalidates
  // the prop itself, and that must not move the reader.
  const shownBytes = $derived(bytes);
  $effect.pre(() => {
    void shownBytes;
    untrack(() => {
      selected = 0;
      scrollTop = 0;
      match = -1;
    });
  });

  const matchLength = $derived(match >= 0 && needle ? needle.length : 0);
  const matchStart = $derived(match >= 0 ? (matches.offsets[match] ?? -1) : -1);
  const inMatch = (at: number) => matchStart >= 0 && at >= matchStart && at < matchStart + matchLength;

  function show(offset: number, center = false) {
    selected = offset;
    const height = host?.clientHeight ?? 0;
    const top = Math.floor(offset / HEX_ROW_BYTES) * ROW;
    if (top >= scrollTop && top + ROW <= scrollTop + height) return;
    if (center) scrollTop = Math.max(0, top - Math.floor(height / 2));
    else scrollTop = top < scrollTop ? top : top + ROW - height;
  }

  function jump(event: SubmitEvent) {
    event.preventDefault();
    const offset = parseOffset(offsetText, bytes.length);
    if (offset !== null) show(offset, true);
  }

  function step(direction: 1 | -1) {
    const { offsets } = matches;
    if (!offsets.length) return;
    if (match < 0) {
      // The first step goes to the match nearest the selected byte in that direction.
      if (direction === 1) {
        const after = offsets.findIndex((offset) => offset >= cursor);
        match = after === -1 ? 0 : after;
      } else {
        const before = offsets.findLastIndex((offset) => offset <= cursor);
        match = before === -1 ? offsets.length - 1 : before;
      }
    } else match = (match + direction + offsets.length) % offsets.length;
    show(offsets[match], true);
  }

  function onKeydown(event: KeyboardEvent) {
    if (!bytes.length || event.metaKey || event.ctrlKey || event.altKey) return;
    const page = Math.max(1, Math.floor((host?.clientHeight ?? 0) / ROW) - 1) * HEX_ROW_BYTES;
    const moves: Record<string, number> = {
      ArrowRight: 1,
      ArrowLeft: -1,
      ArrowDown: HEX_ROW_BYTES,
      ArrowUp: -HEX_ROW_BYTES,
      PageDown: page,
      PageUp: -page,
      Home: -(cursor % HEX_ROW_BYTES),
      End: HEX_ROW_BYTES - 1 - (cursor % HEX_ROW_BYTES),
    };
    if (!Object.prototype.hasOwnProperty.call(moves, event.key)) return;
    event.preventDefault();
    show(Math.max(0, Math.min(bytes.length - 1, cursor + moves[event.key])));
  }

  function onClick(event: MouseEvent) {
    const cell = (event.target as Element).closest<HTMLElement>("[data-byte]");
    if (cell) selected = Number(cell.dataset.byte);
  }

  function ink(at: number): string {
    if (at === cursor) return "bg-accent/25 text-textPrimary outline outline-1 -outline-offset-1 outline-accent";
    if (inMatch(at)) return "bg-warn/25 text-textPrimary";
    return "";
  }
</script>

<div class="flex-1 min-h-0 flex flex-col text-xs" data-testid="hex-view">
  <div class="relative shrink-0" data-tip-place="above">
    <div bind:this={bar} class="gp-header-scroll">
      <div class="flex items-center gap-3 px-3 pb-1.5 min-w-max w-full">
        <form class="flex items-center gap-1.5" onsubmit={jump}>
          <input
            class="gp-field w-40 font-mono"
            data-size="sm"
            type="text"
            placeholder="Offset, such as 1F0"
            aria-label="Go to offset, in hexadecimal"
            title="Hexadecimal. Put # in front for a decimal offset."
            aria-invalid={badOffset}
            bind:value={offsetText}
          />
          <button type="submit" class="gp-btn text-meta" data-size="sm" disabled={!offsetText.trim() || badOffset}>Go</button>
          {#if badOffset}<span class="text-danger text-meta" role="status">Not an offset in this file</span>{/if}
        </form>
        <div class="flex items-center gap-1.5">
          <input
            class="gp-field w-48 font-mono"
            data-size="sm"
            type="search"
            placeholder={searchHex ? "Find bytes, such as 4D 5A" : "Find text"}
            aria-label={searchHex ? "Find bytes" : "Find text"}
            aria-invalid={Boolean(query) && !needle}
            data-preview-filter
            bind:value={query}
            oninput={() => (match = -1)}
            onkeydown={(event) => {
              if (event.key !== "Enter") return;
              event.preventDefault();
              step(event.shiftKey ? -1 : 1);
            }}
          />
          <div class="gp-segmented" role="group" aria-label="Search as">
            <button type="button" class="gp-seg-btn" aria-pressed={searchHex} data-active={searchHex} onclick={() => { searchHex = true; match = -1; }}>Hex</button>
            <button type="button" class="gp-seg-btn" aria-pressed={!searchHex} data-active={!searchHex} onclick={() => { searchHex = false; match = -1; }}>Text</button>
          </div>
          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Previous match" disabled={!matches.offsets.length} onclick={() => step(-1)}><ChevronUp size={12} /></button>
          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Next match" disabled={!matches.offsets.length} onclick={() => step(1)}><ChevronDown size={12} /></button>
          <span class="text-meta text-textMuted tabular-nums" role="status" data-testid="hex-search-status">{searchStatus}</span>
        </div>
      </div>
    </div>
    <ScrollCue target={bar} axis="x" />
  </div>

  {#if bytes.length === 0}
    <p class="p-6 text-textMuted" role="status">This file is empty.</p>
  {:else}
    <!-- One focus stop; the arrow keys move the selected byte (WAI-ARIA grid pattern). -->
    <div
      bind:this={host}
      class="flex-1 min-h-0 flex flex-col font-mono text-meta"
      role="grid"
      tabindex="0"
      aria-label="Bytes of {name}"
      aria-rowcount={rowCount}
      aria-colcount={HEX_ROW_BYTES}
      aria-activedescendant="{uid}-{cursor}"
      onkeydown={onKeydown}
      onclick={onClick}
    >
      <VirtualList itemCount={rowCount} rowHeight={ROW} bind:scrollTop contentWidth class="flex-1 min-h-0">
        {#snippet row(_: unknown, index: number)}
          {@const start = index * HEX_ROW_BYTES}
          <div class="flex items-center gap-4 px-3 whitespace-pre" style="height: {ROW}px;" role="row" aria-rowindex={index + 1}>
            <span class="text-accent select-none" role="rowheader">{hexOffset(start)}</span>
            <span class="flex" role="presentation">
              {#each columns as column (column)}
                {@const at = start + column}
                {#if at < bytes.length}
                  <span
                    id="{uid}-{at}"
                    class="w-6 text-center rounded-xs {column === 8 ? 'ml-2' : ''} {ink(at) || 'text-textPrimary'}"
                    role="gridcell"
                    aria-colindex={column + 1}
                    aria-selected={at === cursor}
                    data-byte={at}>{hexByte(bytes[at])}</span
                  >
                {:else}
                  <span class="w-6 {column === 8 ? 'ml-2' : ''}" role="presentation"></span>
                {/if}
              {/each}
            </span>
            <span class="flex" aria-hidden="true">
              {#each columns as column (column)}
                {@const at = start + column}
                {#if at < bytes.length}
                  <span class="rounded-xs {ink(at) || 'text-ok'}" data-byte={at}>{asciiChar(bytes[at])}</span>
                {/if}
              {/each}
            </span>
          </div>
        {/snippet}
      </VirtualList>
    </div>

    <div class="shrink-0 px-3 py-2 max-h-56 overflow-auto gp-scroll text-meta" data-testid="hex-inspector">
      <div class="mb-1 text-textMuted">
        Offset <span class="font-mono text-textPrimary">0x{hexOffset(cursor)}</span> ({cursor.toLocaleString()}), byte
        <span class="font-mono text-textPrimary">0x{hexByte(bytes[cursor])}</span>
      </div>
      <table class="font-mono tabular-nums select-text">
        <thead>
          <tr class="text-left text-textMuted font-sans">
            <th class="pr-6 font-medium" scope="col">Type</th>
            <th class="pr-6 font-medium" scope="col">Little-endian</th>
            <th class="font-medium" scope="col">Big-endian</th>
          </tr>
        </thead>
        <tbody>
          {#each inspected as value (value.label)}
            <tr>
              <th class="pr-6 text-left font-normal text-textMuted" scope="row">{value.label}</th>
              <td class="pr-6 text-textPrimary">{value.little ?? "Past the end"}</td>
              <td class="text-textPrimary">{value.big ?? "Past the end"}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</div>
