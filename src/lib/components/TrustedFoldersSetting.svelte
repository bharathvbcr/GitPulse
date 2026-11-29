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
    type TrustedFolder,
    type TrustedFolderPreview,
  } from "../repos/trustedFolders";

  let { active = false }: { active?: boolean } = $props();

  let folders = $state<TrustedFolder[]>([]);
  let message = $state<string | null>(null);
  let failed = $state(false);
  let busy = $state(false);

  async function refresh() {
    try {
      folders = await invoke<TrustedFolder[]>("cmd_list_trusted_folders");
    } catch (cause) {
      failed = true;
      message = describeError(cause, "trusted folders");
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
      const preview = await invoke<TrustedFolderPreview>("cmd_inspect_trusted_folder", { path: picked });
      if (preview.refused) {
        failed = true;
        message = `${preview.path} cannot be a trusted folder: ${preview.refused}.`;
        return;
      }
      if (preview.trusted) {
        message = `${preview.path} is already a trusted folder.`;
        return;
      }
      await invoke("cmd_grant_trusted_folder", { path: preview.path, expectedIdentity: preview.identity });
      message = `Trusted ${preview.path}.`;
    } catch (cause) {
      failed = true;
      message = describeError(cause, "trusted folders");
    } finally {
      busy = false;
      await refresh();
    }
  }

  async function remove(folder: TrustedFolder) {
    if (busy) return;
    busy = true;
    failed = false;
    message = null;
    try {
      await invoke("cmd_revoke_trusted_folder", { path: folder.folder });
      message = `Stopped trusting ${folder.folder}.`;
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
  {#if folders.length === 0}
    <p class="text-textMuted text-micro" data-testid="trusted-folders-empty">No trusted folders.</p>
  {:else}
    <ul class="flex flex-col gap-1" data-testid="trusted-folders-list">
      {#each folders as folder (folder.folder)}
        <li class="flex items-center gap-2">
          <span class="font-mono truncate flex-1" title={folder.folder}>{folder.folder}</span>
          <span class="text-textMuted text-micro">
            {folder.live ? folderSource(folder.granted_by) : "replaced: trusts nothing"}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy}
            aria-label={`Stop trusting ${folder.folder}`}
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
