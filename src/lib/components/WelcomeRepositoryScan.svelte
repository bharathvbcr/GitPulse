<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Finds repositories on this computer from the welcome screen. Nothing is
   * searched until a button is pressed, and a found repository opens like any
   * other, through the usual trust prompt.
   */
  import FolderSearch from "@lucide/svelte/icons/folder-search";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import { findLocalRepositories, scanNotes, scanSummary, type LocalRepositoryScan } from "../repos/localScan";
  import { repoStore } from "../stores/repoStore";
  import { describeError } from "../ui/copy/describeFailure";

  let searching = $state(false);
  let failure = $state<string | null>(null);
  let found = $state<LocalRepositoryScan | null>(null);
  const notes = $derived(found ? scanNotes(found) : []);

  async function search(chooseFolder: boolean) {
    if (searching) return;
    searching = true;
    failure = null;
    try {
      // A closed folder dialog keeps the list that was already there.
      found = (await findLocalRepositories(chooseFolder)) ?? found;
    } catch (cause: unknown) {
      found = null;
      failure = describeError(cause, "repository search");
    } finally {
      searching = false;
    }
  }
</script>

<div class="w-full flex flex-col gap-2 text-left" data-testid="welcome-repository-scan">
  <div class="flex gap-3">
    <button
      type="button"
      class="gp-btn flex-1"
      disabled={searching}
      onclick={() => void search(false)}
      title="Looks in the usual code folders in your home folder, such as code, dev, src and Developer"
      data-testid="welcome-search-common"
    >
      {#if searching}
        <RefreshCw size={13} class="animate-spin" />
        <span>Searching…</span>
      {:else}
        <FolderSearch size={13} />
        <span>Find repositories</span>
      {/if}
    </button>
    <button
      type="button"
      class="gp-btn flex-1"
      disabled={searching}
      onclick={() => void search(true)}
      data-testid="welcome-search-folder"
    >
      <FolderSearch size={13} />
      <span>Search a folder…</span>
    </button>
  </div>

  {#if failure}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{failure}</div>
  {/if}

  {#if found}
    <p class="text-micro text-textMuted break-words" role="status">{scanSummary(found)}</p>
    {#each notes as note (note)}
      <p class="text-micro text-warn break-words">{note}</p>
    {/each}
    {#if found.repositories.length > 0}
      <ul class="space-y-1.5 max-h-48 overflow-y-auto" aria-label="Repositories found">
        {#each found.repositories as repo (repo.path)}
          <li>
            <button
              type="button"
              onclick={() => repoStore.openRepo(repo.path)}
              class="w-full px-3.5 py-2 rounded-full bg-surface border border-edge hover:border-accent/65 flex items-center justify-between gap-2 text-xs text-textPrimary transition-colors text-left"
            >
              <span class="font-medium truncate">{repo.name}</span>
              <span class="text-micro text-textMuted font-mono truncate max-w-xs" title={repo.path}>{repo.path}</span>
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
</div>
