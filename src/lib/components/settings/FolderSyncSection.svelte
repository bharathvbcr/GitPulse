<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import FolderSync from "@lucide/svelte/icons/folder-sync";
  import { isTauri } from "../../platform";
  import { describeSetting, settingLabel } from "../../settings/folderSyncText";
  import { folderSync } from "../../settings/folderSyncLive";

  let { desktop = isTauri() }: { desktop?: boolean } = $props();

  const { folder, conflicts, notUsed, problem, missing, busy, lastSyncedAt } = $derived($folderSync);
</script>

<section class="gp-card p-4 flex flex-col gap-3">
  <h3 class="gp-label">Sync Settings Through a Folder</h3>
  <p class="text-micro text-textMuted leading-snug">
    Keeps appearance, layout, features and shortcuts in <code>waylode-settings.json</code>, in a folder you
    choose: one your own sync app keeps, or a dotfiles repository. Waylode only reads and writes that file; it
    sends nothing anywhere itself. Waylode never puts secrets, trusted repositories, approvals or protection modes in it.
  </p>

  {#if !desktop}
    <p class="text-xs text-textMuted">Available in the desktop app.</p>
  {:else}
    {#if folder}
      <p class="text-xs text-textPrimary break-all">Folder: <code>{folder}</code></p>
    {/if}
    <div class="flex flex-wrap items-center gap-2">
      <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void folderSync.chooseFolder()}>
        <FolderSync size={12} />
        <span>{folder ? "Change folder…" : "Choose folder…"}</span>
      </button>
      {#if folder}
        <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void folderSync.sync()}>
          Sync now
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy}
          title="Leaves the file where it is and your settings as they are"
          onclick={() => void folderSync.stop()}
        >
          Stop syncing
        </button>
      {/if}
    </div>

    {#if missing}
      <div class="rounded-lg border border-warn bg-warn/10 p-2.5 flex flex-wrap items-center justify-between gap-3">
        <p role="alert" class="text-xs text-textPrimary">
          The settings file is no longer in this folder. Nothing was changed here.
        </p>
        <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void folderSync.writeAgain()}>
          Write it again
        </button>
      </div>
    {/if}

    {#if conflicts.length > 0}
      <div class="rounded-lg border border-warn bg-warn/10 p-2.5 flex flex-col gap-2.5">
        <p role="alert" class="text-xs text-textPrimary">
          {conflicts.length === 1 ? "One setting differs" : `${conflicts.length} settings differ`} between this computer
          and the folder. Neither was changed. Choose which to keep. Shortcuts, and
          features the folder would turn back on, are never taken without asking.
        </p>
        <ul class="flex flex-col gap-2.5">
          {#each conflicts as conflict (conflict.key)}
            <li class="flex flex-col gap-1" data-conflict={conflict.key}>
              <span class="text-xs font-medium text-textPrimary">
                {settingLabel(conflict.key)}{conflict.onlyFile ? ": changed on another computer" : ""}
              </span>
              <!-- Justified: a scrollable region must be focusable so the keyboard can scroll it. -->
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <div class="max-h-40 overflow-y-auto" tabindex="0" role="group" aria-label="{settingLabel(conflict.key)} differences">
                <table class="w-full text-micro text-textPrimary">
                  <thead class="text-left text-textMuted">
                    <tr><th scope="col"></th><th scope="col">This computer</th><th scope="col">The folder</th></tr>
                  </thead>
                  <tbody>
                    {#each describeSetting(conflict) as difference (difference.name)}
                      <tr>
                        <th scope="row" class="pr-2 text-left font-normal text-textMuted break-all">{difference.name}</th>
                        <td class="pr-2 break-all">{difference.local}</td>
                        <td class="break-all">{difference.file}</td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
              </div>
              <div class="flex flex-wrap gap-2">
                <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void folderSync.resolve([conflict], "local")}>
                  Keep this computer's
                </button>
                <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void folderSync.resolve([conflict], "file")}>
                  Use the folder's
                </button>
              </div>
            </li>
          {/each}
        </ul>
        {#if conflicts.length > 1}
          <div class="flex flex-wrap gap-2 pt-2">
            <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void folderSync.resolve(conflicts, "local")}>
              Keep all from this computer
            </button>
            <button type="button" class="gp-btn" data-size="sm" disabled={busy} onclick={() => void folderSync.resolve(conflicts, "file")}>
              Use all from the folder
            </button>
          </div>
        {/if}
      </div>
    {/if}

    {#if notUsed.length > 0}
      <p class="text-micro text-textMuted">
        Not used on this computer, and left in the file: {notUsed.join("; ")}.
      </p>
    {/if}
    {#if problem}
      <div role="alert" class="text-micro text-danger">Not everything is syncing: {problem}</div>
    {:else if folder && !missing && conflicts.length === 0 && lastSyncedAt !== null}
      <div role="status" class="text-micro text-ok">
        In step with the folder at {new Date(lastSyncedAt).toLocaleTimeString()}.
      </div>
    {/if}
  {/if}
</section>
