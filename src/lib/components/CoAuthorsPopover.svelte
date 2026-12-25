<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Check from "@lucide/svelte/icons/check";
  import { graphStore } from "../stores/graphStore";
  import {
    appendCoAuthorTrailer,
    extractRecentCoAuthors,
    formatCoAuthorTrailer,
    hasCoAuthorTrailer,
    parseCoAuthorInput,
  } from "../commit/coAuthors";

  interface Props {
    commitMessage: string;
    onUpdateMessage: (next: string) => void;
    onClose: () => void;
  }

  let { commitMessage, onUpdateMessage, onClose }: Props = $props();

  let customCoAuthor = $state("");
  let customCoAuthorError = $state<string | null>(null);
  let recentCoAuthors = $derived(extractRecentCoAuthors($graphStore.commits));

  function insertCoAuthor(name: string, email: string) {
    const formatted = formatCoAuthorTrailer(name, email);
    if (!formatted.ok) {
      customCoAuthorError = formatted.error;
      return;
    }
    onUpdateMessage(appendCoAuthorTrailer(commitMessage, formatted.trailer));
    customCoAuthorError = null;
  }

  function addCustomCoAuthor() {
    const parsed = parseCoAuthorInput(customCoAuthor);
    if (!parsed.ok) {
      customCoAuthorError = parsed.error;
      return;
    }
    onUpdateMessage(appendCoAuthorTrailer(commitMessage, parsed.trailer));
    customCoAuthor = "";
    customCoAuthorError = null;
  }
</script>

<div
  class="flex flex-col gap-1.5 rounded-lg bg-background p-2"
  data-testid="co-authors-popover"
>
  <div class="flex items-center justify-between gap-2">
    <span class="gp-label">Co-authored-by</span>
    <button
      type="button"
      class="text-micro text-textMuted hover:text-textPrimary"
      onclick={onClose}
    >
      Close
    </button>
  </div>
  {#if recentCoAuthors.length > 0}
    <ul class="flex max-h-28 flex-col gap-0.5 overflow-y-auto gp-scroll">
      {#each recentCoAuthors as author (author.email.toLowerCase())}
        {@const trailer = `Co-authored-by: ${author.name} <${author.email}>`}
        {@const alreadyAdded = hasCoAuthorTrailer(commitMessage, trailer)}
        <li>
          <button
            type="button"
            onclick={() => insertCoAuthor(author.name, author.email)}
            disabled={alreadyAdded}
            class="flex w-full items-center justify-between gap-2 rounded px-1.5 py-1 text-left text-micro hover:bg-surfaceHover/60 disabled:opacity-50"
          >
            <span class="min-w-0 truncate text-textPrimary">{author.name}</span>
            <span class="min-w-0 shrink truncate font-mono text-textMuted">{author.email}</span>
            {#if alreadyAdded}
              <Check size={11} class="shrink-0 text-ok" />
            {/if}
          </button>
        </li>
      {/each}
    </ul>
  {:else}
    <p class="text-micro text-textMuted">No recent repository authors loaded yet.</p>
  {/if}
  <div class="flex items-center gap-1.5">
    <input
      type="text"
      value={customCoAuthor}
      oninput={(e) => {
        customCoAuthor = (e.currentTarget as HTMLInputElement).value;
        customCoAuthorError = null;
      }}
      onkeydown={(e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          addCustomCoAuthor();
        }
      }}
      placeholder="Name <email@domain>"
      aria-label="Custom co-author"
      data-testid="co-author-custom-input"
      class="gp-field min-w-0 flex-1 font-mono text-micro"
    />
    <button
      type="button"
      class="gp-btn shrink-0"
      data-size="sm"
      onclick={addCustomCoAuthor}
      data-testid="co-author-custom-add"
    >
      Add
    </button>
  </div>
  {#if customCoAuthorError}
    <div role="alert" class="text-micro text-danger" data-testid="co-author-error">
      {customCoAuthorError}
    </div>
  {/if}
</div>
