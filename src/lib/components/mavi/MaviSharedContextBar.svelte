<script lang="ts">
  /**
   * Context shared into a thread from others, waiting beside its composer.
   * Each share can be opened to read exactly what the agent will get, and
   * removed; whatever is left goes with the next message delivered.
   */
  import { ChevronRight, Share2, X } from "@lucide/svelte";
  import { maviStore } from "../../mavi/store.svelte";
  import { sharedContextLabel } from "../../mavi/sharedContext";

  let { threadKey }: { threadKey: string } = $props();

  let shares = $derived(maviStore.sharedContext[threadKey] ?? []);

  function size(text: string): string {
    return text.length >= 1000 ? `${(text.length / 1000).toFixed(1)}k chars` : `${text.length} chars`;
  }
</script>

{#if shares.length > 0}
  <div class="mavi-lane w-full" data-testid="mavi-shared-context">
    <div class="mavi-shared flex flex-col gap-1.5">
      <span class="text-micro text-textMuted">Goes with your next message:</span>
      {#each shares as share (share.id)}
        <details class="mavi-share-entry rounded-lg">
          <summary class="flex items-center gap-1.5 text-meta text-textPrimary cursor-pointer min-w-0">
            <ChevronRight size={11} class="mavi-share-caret shrink-0 text-textMuted" aria-hidden="true" />
            <Share2 size={11} class="shrink-0 text-accent" aria-hidden="true" />
            <span class="truncate min-w-0 flex-1">
              {sharedContextLabel(share.kind)} from “{share.fromTitle}”
            </span>
            <span class="text-micro text-textMuted shrink-0">{size(share.text)}</span>
            <button
              type="button"
              class="gp-icon-btn shrink-0"
              data-size="sm"
              aria-label="Remove context from {share.fromTitle}"
              title="Remove; it will not be sent"
              onclick={(event) => {
                event.preventDefault();
                maviStore.removeSharedContext(threadKey, share.id);
              }}
            >
              <X size={11} aria-hidden="true" />
            </button>
          </summary>
          <textarea
            class="mavi-share-body w-full text-micro text-textPrimary bg-background/65 rounded p-2 resize-y"
            rows="6"
            aria-label="Edit {sharedContextLabel(share.kind)} from {share.fromTitle}"
            data-testid="mavi-shared-context-editor"
            value={share.text}
            oninput={(event) => {
              maviStore.updateSharedContext(threadKey, share.id, event.currentTarget.value);
            }}
          ></textarea>
        </details>
      {/each}
    </div>
  </div>
{/if}

<style>
  .mavi-lane {
    max-width: var(--mavi-lane-max, 52rem);
    margin: 0 auto;
    padding: 0 20px;
  }
  .mavi-shared {
    padding: 6px 0 2px;
  }
  .mavi-share-entry {
    padding: 4px 6px 4px 8px;
    border: 1px solid var(--gp-edge-soft);
    background: rgb(var(--c-surface) / 0.6);
  }
  .mavi-share-entry summary {
    list-style: none;
  }
  .mavi-share-entry summary::-webkit-details-marker {
    display: none;
  }
  .mavi-share-entry[open] :global(.mavi-share-caret) {
    transform: rotate(90deg);
  }
  .mavi-share-body {
    max-height: 14rem;
    overflow-y: auto;
    margin: 6px 0 2px;
    font-family: var(--gp-font-mono, ui-monospace, monospace);
  }
</style>
