<script lang="ts">
  import type { ConflictChunk, ConflictLineOrigin, ConflictResolutionChoice } from "../diff/conflict";
  import { conflictThreeWayRows } from "../diff/conflictPresentation";
  let { chunk, disabled, choose }: { chunk: ConflictChunk; disabled: boolean; choose: (choice: ConflictResolutionChoice) => void } = $props();
  const hasBase = $derived(chunk.base_content !== null && chunk.base_content !== undefined);
  const rows = $derived(conflictThreeWayRows(chunk));
  let oursPane = $state<HTMLDivElement>();
  let basePane = $state<HTMLDivElement>();
  let theirsPane = $state<HTMLDivElement>();
  function synchronize(from: HTMLDivElement, targets: Array<HTMLDivElement | undefined>) {
    const ratio = from.scrollTop / Math.max(1, from.scrollHeight - from.clientHeight);
    for (const to of targets) {
      if (!to) continue;
      const top = ratio * Math.max(0, to.scrollHeight - to.clientHeight);
      if (Math.abs(to.scrollTop - top) > 1) to.scrollTop = top;
      if (Math.abs(to.scrollLeft - from.scrollLeft) > 1) to.scrollLeft = from.scrollLeft;
    }
  }
  function originClass(origin: ConflictLineOrigin): string {
    switch (origin) {
      case "Ours": return "origin-ours";
      case "Theirs": return "origin-theirs";
      case "Both": return "origin-both";
      case "Unchanged": return "origin-unchanged";
    }
  }
  type PaneKind = "ours" | "base" | "theirs";
  const panes = $derived<PaneKind[]>(hasBase ? ["ours", "base", "theirs"] : ["ours", "theirs"]);
</script>

<div class="comparison" class:three-way={hasBase}>
  {#each panes as pane (pane)}
    {@const isOurs = pane === "ours"}
    {@const isBase = pane === "base"}
    {@const content = isOurs ? chunk.ours_content : isBase ? (chunk.base_content ?? "") : chunk.theirs_content}
    {@const crlfLen = isOurs ? chunk.ours_crlf.length : isBase ? (chunk.base_crlf?.length ?? 0) : chunk.theirs_crlf.length}
    {@const label = isOurs ? chunk.ours_label : isBase ? "Common ancestor" : chunk.theirs_label}
    {@const accept = isOurs ? "AcceptOurs" : isBase ? "AcceptBase" : "AcceptTheirs"}
    {@const both = isOurs ? "AcceptBothOursFirst" : "AcceptBothTheirsFirst"}
    <div class="side" class:incoming={pane === "theirs"} class:ancestor={isBase}>
      <div class="side-heading">
        <strong>{isOurs ? "Current" : isBase ? "Base" : "Incoming"} <span>{isOurs ? "ours" : isBase ? "ancestor" : "theirs"}</span></strong>
        <code title={label}>{label || (isOurs ? "HEAD" : isBase ? "base" : "Incoming")}</code>
      </div>
      {#snippet source()}
        {#if content === "" && !crlfLen}<pre class="empty-side">{isBase ? "(Empty ancestor)" : "(No content on this side)"}</pre>
        {:else if rows}<div class="code-lines">{#each rows as row, index (index)}
          {@const rowOrigin = isOurs ? row.oursOrigin : isBase ? row.baseOrigin : row.theirsOrigin}
          {@const parts = isOurs ? row.ours : isBase ? (row.base ?? []) : row.theirs}
          <div class={`code-line ${originClass(rowOrigin)}`} data-origin={rowOrigin}><span class="line-number" aria-hidden="true">{index + 1}</span><code>{#each parts as part, partIndex (partIndex)}<span class:changed={part.kind !== "Equal"}>{part.text}</span>{/each}{"\n"}</code></div>
        {/each}</div>
        {:else}<pre class="plain-code">{content}</pre>{/if}
      {/snippet}
      {#if isOurs}<div class="source-scroll" bind:this={oursPane} onscroll={(event) => synchronize(event.currentTarget, [basePane, theirsPane])} tabindex="0" role="textbox" aria-readonly="true" aria-multiline="true" aria-label="Current conflict source">{@render source()}</div>
      {:else if isBase}<div class="source-scroll" bind:this={basePane} onscroll={(event) => synchronize(event.currentTarget, [oursPane, theirsPane])} tabindex="0" role="textbox" aria-readonly="true" aria-multiline="true" aria-label="Base conflict source">{@render source()}</div>
      {:else}<div class="source-scroll" bind:this={theirsPane} onscroll={(event) => synchronize(event.currentTarget, [oursPane, basePane])} tabindex="0" role="textbox" aria-readonly="true" aria-multiline="true" aria-label="Incoming conflict source">{@render source()}</div>{/if}
      {#if !rows}<small class="plain-note">Complete plain text · {content.split("\n").length} lines. Word highlighting is limited to smaller blocks.</small>{/if}
      <div class="side-actions">
        {#if isBase}
          <button {disabled} aria-pressed={chunk.resolution === "AcceptBase"} class="gp-btn" data-size="sm" onclick={() => choose("AcceptBase")}>Accept base</button>
        {:else}
          <button {disabled} aria-pressed={chunk.resolution === accept} class="gp-btn" data-size="sm" onclick={() => choose(accept)}>Accept {isOurs ? "ours" : "theirs"}</button>
          <button {disabled} aria-pressed={chunk.resolution === both} class="gp-btn" data-size="sm" onclick={() => choose(both)}>Both ({isOurs ? "ours" : "theirs"} first)</button>
        {/if}
      </div>
    </div>
  {/each}
</div>

<style>
  .comparison { display: grid; grid-template-columns: minmax(0, 1fr) minmax(0, 1fr); gap: 8px; }
  .comparison.three-way { grid-template-columns: minmax(0, 1fr) minmax(0, 1fr) minmax(0, 1fr); }
  .side {
    --side-color: var(--c-accent);
    min-width: 0; display: flex; flex-direction: column;
  }
  .side.ancestor { --side-color: var(--c-warn); }
  .side.incoming { --side-color: var(--c-info); }
  .side-heading { display: flex; flex-wrap: wrap; justify-content: space-between; gap: 6px; padding: 11px 12px 8px; color: rgb(var(--side-color)); }
  .side-heading strong { font-size: var(--text-meta); font-weight: 600; }
  .side-heading strong span { font-size: var(--text-micro); opacity: .8; font-weight: 400; margin-left: 4px; }
  .side-heading code { max-width: 100%; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; font-size: var(--text-micro); color: rgb(var(--c-text-muted)); }
  .source-scroll { flex: 1; overflow: auto; min-height: 75px; max-height: 320px; background: rgb(var(--side-color) / .045); user-select: text; }
  .code-lines, .plain-code, .empty-side { min-width: max-content; margin: 0; padding: 10px 0; font: var(--text-meta)/1.8 ui-monospace, SFMono-Regular, Menlo, monospace; white-space: pre; }
  .plain-code, .empty-side { padding: 10px 12px; }
  .code-line { display: flex; min-height: 1.8em; }
  .code-line.origin-ours { background: rgb(var(--c-accent) / .08); }
  .code-line.origin-theirs { background: rgb(var(--c-info) / .08); }
  .code-line.origin-both { background: rgb(var(--c-warn) / .12); }
  .line-number { display: inline-block; min-width: 35px; text-align: right; padding-right: 12px; user-select: none; color: rgb(var(--c-text-muted) / .65); }
  .changed { background: rgb(var(--side-color) / .18); border-radius: calc(var(--gp-r-xs) / 2); }
  .side-actions { display: flex; gap: 5px; flex-wrap: wrap; padding: 9px; }
  button[aria-pressed="true"] { border-color: rgb(var(--side-color)); background: rgb(var(--side-color) / .15); color: rgb(var(--c-text)); }
  .source-scroll:focus-visible { outline: 2px solid rgb(var(--c-accent)); outline-offset: -2px; }
  .plain-note { padding: 6px 10px; color: rgb(var(--c-text-muted)); font-size: var(--text-micro); }
  @media (max-width: 650px) { .comparison, .comparison.three-way { grid-template-columns: 1fr; } }
</style>
