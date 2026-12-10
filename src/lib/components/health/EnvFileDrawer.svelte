<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import {
    X,
    Eye,
    EyeOff,
    Pencil,
    Check,
    Plus,
    LoaderCircle,
    AlertTriangle,
    ShieldCheck,
  } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { formatError } from "../../ui/formatError";
  import { keyedList } from "../../ui/eachKeys";
  import { LAYERS } from "../../ui/layers";
  import { toastStore } from "../../stores/toastStore";
  import type {
    EnvFileParity,
    EnvMutationResult,
    EnvRevealedValue,
  } from "../../secrets/envParityTypes";
  import {
    buildDrawerRows,
    createEmptyDrawerMemory,
    drawerFilterCounts,
    envFileKey,
    filterDrawerRows,
    gitignoreBadge,
    hideRevealedValue,
    purgeDrawerMemory,
    setRevealedValue,
    type DrawerParityFilter,
    type EnvDrawerMemory,
  } from "../../secrets/envParitySummary";

  /**
   * On-demand right-hand slide-over drawer for inspecting and editing a single
   * `.env*` file.
   *
   * Security invariant (zero plaintext caching):
   * - Every value is masked by default.
   * - Clicking Reveal calls `cmd_reveal_env_value` for that single key only.
   * - Plaintext values live strictly inside component-local `memory` state.
   * - Closing the drawer, hiding a row, switching files or repositories, or
   *   unmounting immediately purges all revealed values and edit drafts.
   */
  let {
    open = false,
    repoPath,
    file,
    onclose,
    onupdated,
  }: {
    open: boolean;
    repoPath: string;
    file: EnvFileParity | null;
    onclose: () => void;
    onupdated: (updated: EnvFileParity) => void;
  } = $props();

  let filter = $state<DrawerParityFilter>("all");
  let memory = $state<EnvDrawerMemory>(createEmptyDrawerMemory());
  let revealingKey = $state<string | null>(null);
  let savingKey = $state<string | null>(null);
  let syncingMissing = $state(false);
  let drawerError = $state<string | null>(null);

  const fileIdentity = $derived(file ? `${repoPath}\0${envFileKey(file)}` : "");
  const allRows = $derived(file ? buildDrawerRows(file) : []);
  const counts = $derived(drawerFilterCounts(allRows));
  const visibleRows = $derived(filterDrawerRows(allRows, filter));
  const badge = $derived(file ? gitignoreBadge(file) : null);

  function purgeMemoryNow() {
    memory = purgeDrawerMemory(memory);
    revealingKey = null;
    savingKey = null;
    drawerError = null;
  }

  // Purge revealed plaintext values immediately whenever the drawer closes,
  // the repository changes, or a different file is selected.
  $effect(() => {
    const active = open && Boolean(fileIdentity);
    void fileIdentity;
    untrack(() => {
      if (!active) {
        purgeMemoryNow();
        filter = "all";
      } else {
        // Switching to another file clears any previous file's revealed values.
        purgeMemoryNow();
        filter = "all";
      }
    });
  });

  onDestroy(() => {
    purgeMemoryNow();
  });

  function handleClose() {
    purgeMemoryNow();
    onclose();
  }

  function handleKeydown(event: KeyboardEvent) {
    if (open && event.key === "Escape") {
      event.preventDefault();
      handleClose();
    }
  }

  async function revealRow(key: string) {
    if (!file || !repoPath || revealingKey) return;
    drawerError = null;
    revealingKey = key;
    try {
      const res = await invoke<EnvRevealedValue>("cmd_reveal_env_value", {
        repoPath,
        worktreePath: file.worktree_path,
        relativePath: file.relative_path,
        key,
      });
      if (!open || !file) {
        purgeMemoryNow();
        return;
      }
      memory = setRevealedValue(memory, key, res.value);
    } catch (err) {
      drawerError = formatError(err);
    } finally {
      if (revealingKey === key) revealingKey = null;
    }
  }

  function hideRow(key: string) {
    memory = hideRevealedValue(memory, key);
  }

  async function startEdit(key: string, isMissing: boolean) {
    if (!file || !repoPath) return;
    drawerError = null;
    if (isMissing) {
      memory = {
        ...memory,
        editingKey: key,
        drafts: { ...memory.drafts, [key]: "" },
      };
      return;
    }
    if (!(key in memory.revealed)) {
      await revealRow(key);
    }
    if (!open || !file) return;
    const currentVal = memory.revealed[key] ?? "";
    memory = {
      ...memory,
      editingKey: key,
      drafts: { ...memory.drafts, [key]: currentVal },
    };
  }

  function cancelEdit(key: string) {
    const nextDrafts = { ...memory.drafts };
    if (key in nextDrafts) {
      nextDrafts[key] = "";
      delete nextDrafts[key];
    }
    memory = {
      ...memory,
      drafts: nextDrafts,
      editingKey: memory.editingKey === key ? null : memory.editingKey,
    };
  }

  async function saveRow(key: string) {
    if (!file || !repoPath || savingKey) return;
    const value = memory.drafts[key] ?? "";
    savingKey = key;
    drawerError = null;
    try {
      const result = await invoke<EnvMutationResult>("cmd_update_env_entry", {
        repoPath,
        worktreePath: file.worktree_path,
        relativePath: file.relative_path,
        key,
        value,
      });
      if (!open) {
        purgeMemoryNow();
        return;
      }
      // Clear edit draft and keep revealed value updated only if the row was already revealed.
      const nextDrafts = { ...memory.drafts };
      nextDrafts[key] = "";
      delete nextDrafts[key];
      const nextRevealed = { ...memory.revealed };
      if (key in nextRevealed) {
        nextRevealed[key] = value;
      }
      memory = {
        revealed: nextRevealed,
        drafts: nextDrafts,
        editingKey: null,
      };
      onupdated(result.file);
      toastStore.success(`Saved ${key} in ${file.relative_path}`);
    } catch (err) {
      drawerError = formatError(err);
    } finally {
      if (savingKey === key) savingKey = null;
    }
  }

  async function addMissingKeys() {
    if (!file || !repoPath || syncingMissing || file.missing_keys.length === 0) return;
    syncingMissing = true;
    drawerError = null;
    try {
      const result = await invoke<EnvMutationResult>("cmd_sync_missing_env_keys", {
        repoPath,
        worktreePath: file.worktree_path,
        relativePath: file.relative_path,
        keys: file.missing_keys,
      });
      if (!open) {
        purgeMemoryNow();
        return;
      }
      onupdated(result.file);
      toastStore.success(
        `Added ${result.updated_keys.length} missing ${result.updated_keys.length === 1 ? "key" : "keys"} to ${file.relative_path}`,
      );
    } catch (err) {
      drawerError = formatError(err);
    } finally {
      syncingMissing = false;
    }
  }

  const FILTER_CHIPS: readonly { id: DrawerParityFilter; label: string }[] = Object.freeze([
    { id: "all", label: "All" },
    { id: "missing", label: "Missing" },
    { id: "extra", label: "Extra" },
    { id: "matched", label: "Matched" },
  ]);

  const statusTone = {
    missing: "warn",
    extra: "neutral",
    matched: "ok",
  } as const;
</script>

<svelte:window onkeydown={handleKeydown} />

{#if open && file}
  <div
    class="fixed inset-0 flex justify-end bg-black/40"
    style="z-index: {LAYERS.MODAL}"
    data-testid="env-file-drawer-backdrop"
    role="presentation"
    onclick={(e) => {
      if (e.target === e.currentTarget) handleClose();
    }}
  >
    <div
      class="flex h-full flex-col bg-background shadow-2xl ring-1 ring-edge"
      style="width: min(36rem, 100vw)"
      role="dialog"
      aria-modal="true"
      aria-labelledby="env-drawer-title"
      data-testid="env-file-drawer"
    >
      <header class="flex items-start justify-between gap-3 px-4 py-3.5 bg-surface/60">
        <div class="min-w-0 space-y-1">
          <div class="flex items-center gap-2 flex-wrap">
            <h2 id="env-drawer-title" class="text-sm font-semibold text-textPrimary font-mono truncate">
              {file.relative_path}
            </h2>
            {#if badge}
              <span
                class="gp-chip"
                data-kind="label"
                data-tone={badge.tone}
                title={badge.hint}
              >{badge.label}</span>
            {/if}
          </div>
          <p class="text-meta text-textMuted truncate" title={file.worktree_path}>
            {file.worktree_name}{file.is_main ? " (main)" : ""} · Values masked by default; closing purges revealed memory.
          </p>
        </div>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          data-size="sm"
          aria-label="Close .env drawer"
          title="Close drawer and clear revealed values"
          onclick={handleClose}
        >
          <X size={14} />
        </button>
      </header>

      <div class="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 bg-surface/35">
        <div class="flex flex-wrap items-center gap-1.5" role="group" aria-label="Filter environment keys by parity status">
          {#each FILTER_CHIPS as chip (chip.id)}
            <button
              type="button"
              class="gp-chip cursor-pointer"
              data-kind="label"
              data-tone={filter === chip.id ? "accent" : "neutral"}
              aria-pressed={filter === chip.id}
              onclick={() => (filter = chip.id)}
            >
              {chip.label} {counts[chip.id]}
            </button>
          {/each}
        </div>
        {#if !file.is_template && file.missing_keys.length > 0}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="env-drawer-add-missing"
            disabled={syncingMissing}
            onclick={() => void addMissingKeys()}
          >
            {#if syncingMissing}
              <LoaderCircle size={12} class="animate-spin" />
              Adding…
            {:else}
              <Plus size={12} />
              Add missing keys ({file.missing_keys.length})
            {/if}
          </button>
        {/if}
      </div>

      {#if drawerError}
        <div class="mx-4 mt-3 gp-notice" data-tone="danger" role="alert">
          <AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
          <span class="text-xs min-w-0 flex-1 select-text">{drawerError}</span>
        </div>
      {/if}

      <div class="flex-1 overflow-y-auto px-4 py-3">
        {#if visibleRows.length === 0}
          <div class="py-8 text-center text-xs text-textMuted">
            <ShieldCheck size={18} class="mx-auto mb-1.5 opacity-60" />
            <p>No keys match the selected filter.</p>
          </div>
        {:else}
          <ul class="space-y-2">
            {#each keyedList(visibleRows, (row) => `${row.status}:${row.key}`) as { item: row, key } (key)}
              {@const isRevealed = row.key in memory.revealed}
              {@const isEditing = memory.editingKey === row.key}
              {@const isRevealing = revealingKey === row.key}
              {@const isSaving = savingKey === row.key}
              <li class="px-3 py-2.5 space-y-2 rounded-xl border border-edge bg-surface/40" data-env-key={row.key}>
                <div class="flex items-center justify-between gap-2">
                  <div class="min-w-0 flex items-center gap-2">
                    <span class="font-mono text-xs font-medium text-textPrimary truncate" title={row.key}>
                      {row.key}
                    </span>
                    <span
                      class="gp-chip shrink-0"
                      data-kind="label"
                      data-tone={statusTone[row.status]}
                    >{row.status}</span>
                    {#if row.line !== null}
                      <span class="text-micro font-mono text-textMuted">L{row.line}</span>
                    {/if}
                  </div>
                  <div class="flex items-center gap-1 shrink-0">
                    {#if row.status !== "missing"}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        aria-label={isRevealed ? `Hide value for ${row.key}` : `Reveal value for ${row.key}`}
                        disabled={isRevealing || isSaving}
                        onclick={() => (isRevealed ? hideRow(row.key) : void revealRow(row.key))}
                      >
                        {#if isRevealing}
                          <LoaderCircle size={12} class="animate-spin" />
                        {:else if isRevealed}
                          <EyeOff size={12} />
                          Hide
                        {:else}
                          <Eye size={12} />
                          Reveal
                        {/if}
                      </button>
                    {/if}
                    {#if !isEditing}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        aria-label={`Edit ${row.key}`}
                        disabled={isSaving || isRevealing}
                        onclick={() => void startEdit(row.key, row.status === "missing")}
                      >
                        <Pencil size={12} />
                        {row.status === "missing" ? "Set" : "Edit"}
                      </button>
                    {/if}
                  </div>
                </div>

                {#if isEditing}
                  <div class="flex items-center gap-2">
                    <input
                      type="text"
                      class="flex-1 min-w-0 rounded-lg border border-edge bg-surface px-2.5 py-1.5 font-mono text-xs text-textPrimary focus:outline-none focus:border-accent"
                      aria-label={`Value for ${row.key}`}
                      value={memory.drafts[row.key] ?? ""}
                      oninput={(e) => {
                        memory = {
                          ...memory,
                          drafts: {
                            ...memory.drafts,
                            [row.key]: (e.currentTarget as HTMLInputElement).value,
                          },
                        };
                      }}
                    />
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-tone="accent"
                      disabled={isSaving}
                      onclick={() => void saveRow(row.key)}
                    >
                      {#if isSaving}
                        <LoaderCircle size={12} class="animate-spin" />
                      {:else}
                        <Check size={12} />
                      {/if}
                      Save
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={isSaving}
                      onclick={() => cancelEdit(row.key)}
                    >
                      Cancel
                    </button>
                  </div>
                {:else}
                  <div class="font-mono text-xs text-textMuted break-all">
                    {#if row.status === "missing"}
                      <span class="italic">Not defined in this file</span>
                    {:else if isRevealed}
                      <span class="text-textPrimary select-text" data-testid="env-revealed-value">
                        {memory.revealed[row.key] === "" ? "(empty)" : memory.revealed[row.key]}
                      </span>
                    {:else}
                      <span aria-label="Masked value">{row.is_empty ? "(empty)" : "••••••••"}</span>
                    {/if}
                  </div>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    </div>
  </div>
{/if}
