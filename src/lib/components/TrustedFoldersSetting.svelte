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
    TRUSTED_FOLDER_TRADE,
    folderSource,
    removedFolderMessage,
    type FolderListing,
    type FolderPreview,
  } from "../repos/trustedFolders";

  let { active = false }: { active?: boolean } = $props();

  /** The listing is empty only once it has loaded; before that, or after a failed load, it is not. */
  type Listing = "loading" | "loaded" | "failed";
  let listing = $state<Listing>("loading");
  let folders = $state<FolderListing[]>([]);
  /** Why the listing could not be read, apart from what the last add or remove said. */
  let listError = $state<string | null>(null);
  let message = $state<string | null>(null);
  let failed = $state(false);
  let busy = $state(false);

  async function refresh() {
    try {
      folders = await invoke<FolderListing[]>("cmd_list_trusted_folders");
      listing = "loaded";
      listError = null;
    } catch (cause) {
      listing = "failed";
      listError = describeError(cause, "trusted folders");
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
        // The backend's reason already reads as a sentence about the folder.
        message = `${preview.path}: ${preview.refused}.`;
        return;
      }
      if (preview.trusted) {
        message = `${preview.path} is already a trusted folder.`;
        return;
      }
      const granted = await invoke<boolean>("cmd_grant_trusted_folder", {
        path: preview.path,
        expectedIdentity: preview.identity,
      });
      // Closing the confirmation is an answer, not a failure: nothing was trusted.
      message = granted ? `Trusted ${preview.path}.` : `Nothing was trusted: ${preview.path} was not confirmed.`;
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
      message = removedFolderMessage(folder.folder);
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
  {#if listing === "loading"}
    <p class="text-textMuted text-micro" role="status" data-testid="trusted-folders-loading">Loading trusted folders…</p>
  {:else if listing === "failed"}
    <p class="text-danger text-micro" role="alert" data-testid="trusted-folders-load-failed">
      Couldn't read the list of trusted folders{listError ? `: ${listError}` : "."}
    </p>
  {:else if folders.length === 0}
    <p class="text-textMuted text-micro" data-testid="trusted-folders-empty">No trusted folders.</p>
  {/if}
  {#if folders.length > 0}
    <ul class="flex flex-col gap-1" data-testid="trusted-folders-list">
      {#each folders as folder (folder.folder)}
        <li class="flex items-center gap-2">
          <span class="font-mono truncate flex-1" title={folder.folder}>{folder.folder}</span>
          <span class="text-textMuted text-micro">
            {folder.live
              ? folderSource(folder.granted_by)
              : "Missing or replaced: trusts nothing. Remove it, and add the folder again if you still trust it."}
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
