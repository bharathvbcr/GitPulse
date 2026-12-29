<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * A list of hunks as a unified diff. Line numbers show when the agent
   * reported them (`structuredPatch`, `git diff`); a proposed edit built from
   * a request has none yet, and says so in its header instead of inventing
   * them. Signs are printed, so the diff never relies on colour alone.
   * A character nobody can see is written out, with one warning above, unless
   * the owner of the diff warns for all of what it shows. Lines not drawn are
   * counted, the ones a hunk was built without included.
   */
  import type { MaviHunk } from "../../mavi/types";
  import { unseenNotice, withoutLineEnd, writtenOut } from "../../text/unseenCharacters";

  let {
    hunks,
    numbered = true,
    maxLines = 600,
    warnUnseen = true,
  }: {
    hunks: readonly MaviHunk[];
    numbered?: boolean;
    maxLines?: number;
    warnUnseen?: boolean;
  } = $props();

  type Line = { sign: "+" | "-" | " "; text: string; old: number | null; new: number | null };

  let blocks = $derived.by(() => {
    let budget = maxLines;
    let hidden = 0;
    const out: { header: string; lines: Line[]; endBreak: MaviHunk["endBreak"] }[] = [];
    for (const hunk of hunks) {
      let o = hunk.oldStart;
      let n = hunk.newStart;
      const lines: Line[] = [];
      if (hunk.dropped) hidden += hunk.dropped.context + hunk.dropped.removed + hunk.dropped.added;
      for (const raw of hunk.lines) {
        const sign = (raw[0] === "+" || raw[0] === "-" ? raw[0] : " ") as Line["sign"];
        const text = withoutLineEnd(raw.length ? raw.slice(1) : "");
        const line: Line = {
          sign,
          text,
          old: numbered && sign !== "+" ? o : null,
          new: numbered && sign !== "-" ? n : null,
        };
        if (sign !== "+") o += 1;
        if (sign !== "-") n += 1;
        if (budget > 0) {
          lines.push(line);
          budget -= 1;
        } else {
          hidden += 1;
        }
      }
      const header = numbered
        ? `@@ −${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines}`
        : "Proposed: line numbers are known once it is applied";
      if (lines.length) out.push({ header, lines, endBreak: hunk.endBreak });
    }
    return { out, hidden };
  });
  let unseen = $derived(warnUnseen ? unseenNotice(blocks.out.flatMap((block) => block.lines.map((line) => line.text))) : null);
</script>

<div class="mavi-hunks font-mono text-meta select-text">
  {#if unseen}
    <p class="m-0 px-2.5 py-1.5 font-sans text-meta text-warn" role="note" data-unseen-warning>{unseen}</p>
  {/if}
  {#if blocks.out.length > 0}
    <table class="w-full border-collapse table-fixed" aria-label="Changes">
      <colgroup>
        {#if numbered}
          <col class="mavi-col-num" />
          <col class="mavi-col-num" />
        {/if}
        <col class="mavi-col-sign" />
        <col />
      </colgroup>
      <!-- Not selectable: copied code must not start with the column names. -->
      <thead class="sr-only select-none">
        <tr>
          {#if numbered}
            <th scope="col">Old line</th>
            <th scope="col">New line</th>
          {/if}
          <th scope="col">Change</th>
          <th scope="col">Code</th>
        </tr>
      </thead>
      {#each blocks.out as block, b (b)}
        <tbody>
          <tr class="mavi-hunk-head">
            <th
              scope="rowgroup"
              colspan={numbered ? 4 : 2}
              class="px-2.5 py-1 text-micro text-textMuted font-normal text-left"
            >{block.header}</th>
          </tr>
          {#each block.lines as line, i (i)}
            {@const signLabel = line.sign === "+" ? "added" : line.sign === "-" ? "removed" : "context"}
            <tr
              class="mavi-line"
              class:bg-ok-tint={line.sign === "+"}
              class:bg-danger-tint={line.sign === "-"}
            >
              {#if numbered}
                <td class="mavi-num text-faint tabular-nums">{line.old ?? ""}</td>
                <td class="mavi-num text-faint tabular-nums">{line.new ?? ""}</td>
              {/if}
              <td
                class="mavi-sign"
                class:text-ok={line.sign === "+"}
                class:text-danger={line.sign === "-"}
              ><span aria-hidden="true">{line.sign}</span><span class="sr-only">{signLabel}</span></td>
              <td class="mavi-code whitespace-pre-wrap break-all text-textPrimary">{writtenOut(line.text) || " "}</td>
            </tr>
          {/each}
          {#if block.endBreak}
            <tr data-end-break={block.endBreak}>
              <td colspan={numbered ? 4 : 2} class="px-2.5 py-1 font-sans text-meta text-warn select-none">
                {block.endBreak === "added" ? "Adds a line break at the end of this text." : "Removes the line break at the end of this text."}
              </td>
            </tr>
          {/if}
        </tbody>
      {/each}
    </table>
  {/if}
  {#if blocks.hidden > 0}
    <p class="m-0 px-2.5 py-1.5 text-micro text-textMuted">{blocks.hidden.toLocaleString()} more {blocks.hidden === 1 ? "line" : "lines"} not shown</p>
  {/if}
</div>

<style>
  .mavi-hunks {
    /* Holds the visually hidden header, which is positioned. */
    position: relative;
    border-radius: var(--gp-r-sm);
    overflow: hidden;
    border: 1px solid var(--gp-edge);
  }
  .mavi-col-num {
    width: 3.25em;
  }
  .mavi-col-sign {
    width: 1.35em;
  }
  .mavi-hunk-head {
    background: rgb(var(--c-surface-hover) / 0.65);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-line {
    line-height: 1.55;
  }
  .mavi-num,
  .mavi-sign,
  .mavi-code {
    padding: 0;
    vertical-align: top;
  }
  .mavi-num {
    width: 3.25em;
    padding-right: 0.5em;
    text-align: right;
    user-select: none;
  }
  .mavi-sign {
    position: relative;
    width: 1.35em;
    text-align: center;
    user-select: none;
  }
  .mavi-code {
    padding-right: 8px;
  }
  .bg-ok-tint {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .bg-danger-tint {
    background-color: rgb(var(--c-danger) / 0.1);
  }
</style>
