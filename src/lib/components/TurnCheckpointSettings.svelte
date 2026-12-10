<script lang="ts">
  import { RotateCcwClock, RotateCcw, Trash } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import {
    getTurnCheckpointPolicy,
    repoDisplayNameFromCommonDir,
    saveTurnCheckpointPolicy,
    type TurnCheckpointPolicyView,
  } from "../diff/turnCheckpoints";
  import { describeError } from "../ui/copy/describeFailure";
  import SettingToggle from "./SettingToggle.svelte";

  interface Props {
    active?: boolean;
    repoPath?: string | null;
  }

  let { active = true, repoPath = null }: Props = $props();

  let policy = $state<TurnCheckpointPolicyView | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let loadGuard: AsyncGuard | null = null;

  const repoEntries = $derived.by(() => {
    if (!policy) return [];
    return Object.entries(policy.repos).map(([commonDir, enabled]) => ({
      commonDir,
      name: repoDisplayNameFromCommonDir(commonDir),
      enabled,
      isCurrent: policy?.repo_common_dir === commonDir,
    }));
  });

  const currentRepoUnlisted = $derived.by(() => {
    if (!policy?.repo_common_dir) return null;
    if (Object.hasOwn(policy.repos, policy.repo_common_dir)) return null;
    return {
      commonDir: policy.repo_common_dir,
      name: repoDisplayNameFromCommonDir(policy.repo_common_dir),
    };
  });

  async function loadPolicy() {
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    loading = true;
    error = null;
    try {
      const next = await getTurnCheckpointPolicy(repoPath);
      if (guard.isLive()) {
        policy = next;
      }
    } catch (err) {
      if (guard.isLive()) {
        error = describeError(err, "settings");
      }
    } finally {
      if (guard.isLive()) {
        loading = false;
      }
    }
  }

  async function saveGlobalDefault(next: boolean) {
    if (saving) return;
    saving = true;
    error = null;
    try {
      policy = await saveTurnCheckpointPolicy({
        defaultEnabled: next,
        repoPath,
      });
    } catch (err) {
      error = describeError(err, "settings");
    } finally {
      saving = false;
    }
  }

  async function saveRepoOverride(commonDir: string, enabled: boolean | null) {
    if (saving) return;
    saving = true;
    error = null;
    try {
      policy = await saveTurnCheckpointPolicy({
        repoCommonDir: commonDir,
        repoEnabled: enabled,
        clearRepoOverride: enabled === null,
      });
    } catch (err) {
      error = describeError(err, "settings");
    } finally {
      saving = false;
    }
  }

  $effect(() => {
    if (!active) return;
    void repoPath;
    void loadPolicy();
    return () => {
      loadGuard?.cancel();
    };
  });
</script>

<div class="space-y-3 text-meta" data-testid="turn-checkpoint-settings">
  <div class="flex items-center gap-2">
    <RotateCcwClock size={14} class="text-textMuted shrink-0" />
    <h3 class="gp-label">Agent turn checkpoints</h3>
  </div>

  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert" data-testid="turn-checkpoint-policy-error">
      {error}
    </div>
  {/if}

  <SettingToggle
    label="Capture turn checkpoints by default"
    description="Off by default so large repositories incur zero worktree hashing overhead unless opted in. Override individual repositories below or from the Checkpoint Timeline drawer."
    ariaLabel="Capture agent turn checkpoints by default"
    checked={policy?.default_enabled ?? false}
    disabled={loading || saving}
    onchange={(next) => void saveGlobalDefault(next)}
  />

  <div class="space-y-2 pt-1">
    <div class="flex items-center justify-between gap-2">
      <span class="text-micro font-medium text-textPrimary">Repository overrides</span>
      <span class="text-micro text-textMuted">
        Global default: {policy?.default_enabled ? "On" : "Off"}
      </span>
    </div>

    {#if loading && !policy}
      <div class="rounded-lg border border-border/65 px-3 py-2 text-micro text-textMuted">
        Loading checkpoint policy…
      </div>
    {:else if repoEntries.length === 0 && !currentRepoUnlisted}
      <div class="rounded-lg border border-border/65 bg-surfaceHover/25 px-3 py-2 text-micro text-textMuted">
        No per-repository overrides configured. Open a repository to override capture here or from the Checkpoint Timeline drawer.
      </div>
    {:else}
      <div
        class="overflow-hidden rounded-lg border border-border/65 bg-surface"
        role="table"
        aria-label="Per-repository turn checkpoint overrides"
        data-testid="turn-checkpoint-repo-table"
      >
        <div
          class="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-3 bg-surfaceHover/40 px-3 py-1.5 text-micro font-medium text-textMuted"
          role="row"
        >
          <span role="columnheader">Repository</span>
          <span role="columnheader">Capture policy</span>
        </div>

        <div class="space-y-1 p-1.5">
          {#if currentRepoUnlisted}
            <div
              class="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-3 rounded-md bg-surfaceElevated/50 px-2.5 py-2"
              role="row"
              data-testid="turn-checkpoint-current-repo-row"
            >
              <div class="min-w-0" role="cell">
                <div class="flex items-center gap-1.5">
                  <span class="font-medium text-textPrimary truncate">{currentRepoUnlisted.name}</span>
                  <span class="gp-chip" data-tone="neutral">Active</span>
                </div>
                <div class="font-mono text-micro text-textMuted truncate" title={currentRepoUnlisted.commonDir}>
                  {currentRepoUnlisted.commonDir}
                </div>
              </div>
              <div class="flex items-center gap-1.5 shrink-0" role="cell">
                <div class="gp-segmented p-0.5!" role="group" aria-label={`Policy for ${currentRepoUnlisted.name}`}>
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    data-active="true"
                    aria-pressed="true"
                    disabled={saving}
                  >
                    Default ({policy?.default_enabled ? "On" : "Off"})
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    data-active="false"
                    aria-pressed="false"
                    disabled={saving}
                    onclick={() => void saveRepoOverride(currentRepoUnlisted.commonDir, true)}
                  >
                    On
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    data-active="false"
                    aria-pressed="false"
                    disabled={saving}
                    onclick={() => void saveRepoOverride(currentRepoUnlisted.commonDir, false)}
                  >
                    Off
                  </button>
                </div>
              </div>
            </div>
          {/if}

          {#each repoEntries as row (row.commonDir)}
            <div
              class="grid grid-cols-[minmax(0,1fr)_auto] items-center gap-3 rounded-md bg-surfaceElevated/50 px-2.5 py-2"
              role="row"
              data-testid="turn-checkpoint-override-row"
            >
              <div class="min-w-0" role="cell">
                <div class="flex items-center gap-1.5">
                  <span class="font-medium text-textPrimary truncate">{row.name}</span>
                  {#if row.isCurrent}
                    <span class="gp-chip" data-tone="neutral">Active</span>
                  {/if}
                </div>
                <div class="font-mono text-micro text-textMuted truncate" title={row.commonDir}>
                  {row.commonDir}
                </div>
              </div>
              <div class="flex items-center gap-1.5 shrink-0" role="cell">
                <div class="gp-segmented p-0.5!" role="group" aria-label={`Policy for ${row.name}`}>
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    data-active={row.enabled ? "true" : "false"}
                    aria-pressed={row.enabled}
                    disabled={saving}
                    onclick={() => void saveRepoOverride(row.commonDir, true)}
                  >
                    On
                  </button>
                  <button
                    type="button"
                    class="gp-seg-btn px-2! text-micro"
                    data-active={!row.enabled ? "true" : "false"}
                    aria-pressed={!row.enabled}
                    disabled={saving}
                    onclick={() => void saveRepoOverride(row.commonDir, false)}
                  >
                    Off
                  </button>
                </div>
                <button
                  type="button"
                  class="gp-icon-btn text-textMuted"
                  data-size="sm"
                  disabled={saving}
                  title="Reset to global default"
                  aria-label={`Reset ${row.name} to global default`}
                  onclick={() => void saveRepoOverride(row.commonDir, null)}
                >
                  {#if row.isCurrent}
                    <RotateCcw size={12} />
                  {:else}
                    <Trash size={12} />
                  {/if}
                </button>
              </div>
            </div>
          {/each}
        </div>
      </div>
    {/if}
  </div>
</div>
