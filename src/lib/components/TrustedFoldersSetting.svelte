<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Trusted folders: one approval for every repository inside a folder,
   * including ones that are added to it later.
   *
   * The approval itself is raised in Rust behind the system dialog
   * (`cmd_grant_trusted_folder`), so nothing here can grant on its own: this
   * panel picks a folder, shows what the backend says about it, and asks.
   */
  import { invoke } from "../ipc/invoke";
  import { describeError } from "../ui/copy/describeFailure";
  import {
    FOLDER_NOT_CONFIRMED,
    FOLDER_NOT_LIVE_NOTE,
    TRUSTED_FOLDER_TRADE,
    folderListNotice,
    folderRemovedMessage,
    folderSource,
    refusedFolderMessage,
    type FolderList,
    type FolderListing,
    type FolderPreview,
  } from "../repos/trustedFolders";

  let { active = false }: { active?: boolean } = $props();

  // "No trusted folders." is an answer, so it is given only after the list was
  // read. Before the first answer the panel is loading, and a list that could
  // not be read is an error, never an empty list.
  let loadState = $state<"loading" | "loaded" | "failed">("loading");
  let folders = $state<FolderListing[]>([]);
  let truncated = $state(false);
  let unreadable = $state(0);
  // Why the latest read failed, apart from the status of an add or a remove, so
  // a later success clears it and never wipes what the last action said.
  let listError = $state<string | null>(null);
  let message = $state<string | null>(null);
  let failed = $state(false);
  let busy = $state(false);

  const notice = $derived(folderListNotice({ truncated, unreadable }));

  async function refresh() {
    try {
      const list = await invoke<FolderList>("cmd_list_trusted_folders");
      folders = list.folders;
      truncated = list.truncated;
      unreadable = list.unreadable;
      listError = null;
      loadState = "loaded";
    } catch (cause) {
      listError = describeError(cause, "trusted folders");
      // A list read earlier stays, marked as possibly out of date below.
      if (loadState !== "loaded") loadState = "failed";
    }
  }

  $effect(() => {
    if (active) void refresh();
  });

  async function add() {
    if (busy) return;
    busy = true;
    failed = false;
    message = null;
    try {
      const picked = await invoke<string | null>("cmd_pick_folder");
      if (!picked) return;
      const preview = await invoke<FolderPreview>("cmd_inspect_trusted_folder", { path: picked });
      if (preview.refused) {
        failed = true;
        message = refusedFolderMessage(preview.path, preview.refused);
        return;
      }
      if (preview.trusted) {
        message = `${preview.path} is already a trusted folder.`;
        return;
      }
      // false is the person (or an undrawable dialog) not confirming: nothing
      // was granted, which is an answer rather than a fault.
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", { path: preview.path, expectedIdentity: preview.identity });
      message = granted ? `Trusted ${preview.path}.` : FOLDER_NOT_CONFIRMED;
    } catch (cause) {
      failed = true;
      message = describeError(cause, "trusted folders");
    } finally {
      busy = false;
      await refresh();
    }
  }

  async function remove(folder: FolderListing) {
    if (busy) return;
    busy = true;
    failed = false;
    message = null;
    try {
      await invoke("cmd_revoke_trusted_folder", { path: folder.folder });
      message = folderRemovedMessage(folder.folder);
    } catch (cause) {
      failed = true;
      message = describeError(cause, "trusted folders");
    } finally {
      busy = false;
      await refresh();
    }
  }
</script>

<div class="flex flex-col gap-2 text-meta" data-testid="trusted-folders-setting">
  <h3 class="gp-label">Trusted folders</h3>
  <p class="text-textMuted text-micro">{TRUSTED_FOLDER_TRADE}</p>
  {#if loadState === "loading"}
    <p class="text-textMuted text-micro" role="status" data-testid="trusted-folders-loading">Loading trusted folders…</p>
  {:else if loadState === "failed"}
    <p class="text-danger text-micro" role="alert" data-testid="trusted-folders-load-error">
      Couldn't read the trusted folders: {listError}
    </p>
    <div>
      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={refresh}>Try again</button>
    </div>
  {:else}
    {#if listError}
      <p class="text-warn text-micro" role="status" data-testid="trusted-folders-stale">
        This list may be out of date: it couldn't be refreshed. {listError}
      </p>
    {/if}
    {#if notice}
      <p class="text-warn text-micro" role="status" data-testid="trusted-folders-incomplete">{notice}</p>
    {/if}
    {#if folders.length === 0}
      {#if !notice}
        <p class="text-textMuted text-micro" data-testid="trusted-folders-empty">No trusted folders.</p>
      {/if}
    {:else}
      <ul class="flex flex-col gap-1" data-testid="trusted-folders-list">
        {#each folders as folder (folder.folder)}
          <li class="flex items-center gap-2">
            <span class="font-mono truncate flex-1" title={folder.folder}>{folder.folder}</span>
            <span class="text-textMuted text-micro" data-testid="trusted-folder-status">
              {folder.live ? folderSource(folder.granted_by) : FOLDER_NOT_LIVE_NOTE}
            </span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy}
              aria-label={`Remove ${folder.folder}`}
              onclick={() => remove(folder)}
            >
              Remove
            </button>
          </li>
        {/each}
      </ul>
    {/if}
  {/if}
  <div>
    <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={add}>Add folder…</button>
  </div>
  {#if message}
    <p
      class={failed ? "text-danger text-micro" : "text-textMuted text-micro"}
      role={failed ? "alert" : "status"}
      data-testid="trusted-folders-message"
    >
      {message}
    </p>
  {/if}
</div>
