<script lang="ts">
  /**
   * Turn checkpoints configuration card for Settings -> Agents, exposing a
   * global default switch and a per-repository override for the open repo.
   */
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import { explainError } from "../workbench/client";
  import {
    refreshTurnCheckpointSettings,
    turnCheckpointSettingsStore,
    updateTurnCheckpointSettings,
  } from "../stores/turnCheckpointSettingsStore";

  let {
    active = true,
    repoPath = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
  } = $props();

  type RepoScopeValue = "inherit" | "on" | "off";

  const REPO_SCOPE_OPTIONS: readonly {
    value: RepoScopeValue;
    label: string;
    title: string;
  }[] = [
    {
      value: "inherit",
      label: "Use global",
      title: "Follow the global turn-checkpoint default for this repository",
    },
    {
      value: "on",
      label: "On for this repo",
      title: "Always capture turn checkpoints in this repository and its linked worktrees",
    },
    {
      value: "off",
      label: "Off for this repo",
      title: "Skip turn checkpoints in this repository even when the global default is on",
    },
  ];

  let error = $state("");
  let loadedKey = $state<string | null>(null);

  const storeState = $derived($turnCheckpointSettingsStore);
  const view = $derived(storeState.view);
  const busy = $derived(storeState.loading || storeState.saving);
  const globalEnabled = $derived(view?.global_enabled ?? false);
  const repoScopeValue = $derived<RepoScopeValue>(
    view?.repo_override === true
      ? "on"
      : view?.repo_override === false
        ? "off"
        : "inherit",
  );
  const repoDisplayName = $derived.by(() => {
    if (!repoPath) return "";
    const parts = repoPath.replace(/[\\/]+$/, "").split(/[\\/]/);
    return parts.at(-1) || repoPath;
  });

  async function load(targetRepo: string | null) {
    error = "";
    try {
      await refreshTurnCheckpointSettings(targetRepo);
      loadedKey = targetRepo ?? "";
    } catch (cause) {
      error = explainError(cause);
    }
  }

  async function onToggleGlobal(next: boolean) {
    if (busy) return;
    error = "";
    try {
      await updateTurnCheckpointSettings({
        repoPath,
        globalEnabled: next,
      });
    } catch (cause) {
      error = explainError(cause);
    }
  }

  async function onSelectRepoScope(next: RepoScopeValue) {
    if (busy || !repoPath) return;
    error = "";
    try {
      if (next === "inherit") {
        await updateTurnCheckpointSettings({
          repoPath,
          clearRepoOverride: true,
        });
      } else {
        await updateTurnCheckpointSettings({
          repoPath,
          repoEnabled: next === "on",
        });
      }
    } catch (cause) {
      error = explainError(cause);
    }
  }

  $effect(() => {
    if (!active) return;
    const key = repoPath ?? "";
    if (loadedKey !== key || view === null) {
      void load(repoPath);
    }
  });
</script>

<div class="flex flex-col gap-3" data-testid="turn-checkpoint-settings">
  <div class="flex items-start justify-between gap-2">
    <div>
      <h3 class="gp-label">Turn checkpoints</h3>
      <p class="text-micro text-textMuted mt-0.5">
        Capture hidden snapshots under <code>refs/gitpulse/turns/</code> at agent turn boundaries
        for guided diffing and safe rewind. Stored per canonical repository in <code>tools.json</code>.
      </p>
    </div>
    {#if view}
      <span
        class="gp-chip shrink-0"
        data-tone={view.effective_enabled ? "ok" : "neutral"}
        data-testid="turn-checkpoints-effective-pill"
      >
        {view.effective_enabled ? "On" : "Off"}
      </span>
    {/if}
  </div>

  <SettingToggle
    label="Capture turn checkpoints by default"
    description="Off by default so large monorepos avoid unnecessary worktree hashing unless you opt in globally or per repository."
    ariaLabel="Capture turn checkpoints by default"
    checked={globalEnabled}
    disabled={busy}
    onchange={onToggleGlobal}
  />

  {#if repoPath}
    <div class="rounded border border-border/70 bg-background/40 p-2.5 flex flex-col gap-2">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <div class="min-w-0">
          <div class="text-meta font-medium text-text truncate">
            Current repository ({repoDisplayName})
          </div>
          <div class="text-micro text-textMuted">
            {#if view?.repo_override === true}
              Overridden on for this repository and its linked worktrees.
            {:else if view?.repo_override === false}
              Overridden off for this repository and its linked worktrees.
            {:else}
              Inheriting global default ({globalEnabled ? "On" : "Off"}).
            {/if}
          </div>
        </div>
        <SettingSegment
          ariaLabel="Turn checkpoints override for current repository"
          options={REPO_SCOPE_OPTIONS}
          value={repoScopeValue}
          disabled={busy}
          onchange={onSelectRepoScope}
        />
      </div>
    </div>
  {:else}
    <p class="text-micro text-textMuted">
      Open a repository to configure a per-repository turn-checkpoint override.
    </p>
  {/if}

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
  {/if}
</div>
