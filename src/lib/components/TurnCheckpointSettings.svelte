<script lang="ts">
  import { History, RotateCcw, Trash2 } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { describeError } from "../ui/copy/describeFailure";
  import SettingToggle from "./SettingToggle.svelte";
  import {
    getTurnCheckpointSettings,
    saveTurnCheckpointSettings,
    type TurnCheckpointSettingsView,
  } from "../diff/turnCheckpoints";

  let {
    active = true,
    repoPath = null,
  }: {
    active?: boolean;
    repoPath?: string | null;
  } = $props();

  let settings = $state<TurnCheckpointSettingsView | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let loadGuard: AsyncGuard | null = null;

  const overrideEntries = $derived.by(() => {
    if (!settings) return [];
    return Object.entries(settings.repositories).sort(([a], [b]) => a.localeCompare(b));
  });

  function formatRepoLabel(commonDir: string): string {
    const cleaned = commonDir.replace(/\/+$/, "");
    if (cleaned.endsWith("/.git")) {
      const parent = cleaned.slice(0, -5);
      const parts = parent.split("/").filter(Boolean);
      return parts.slice(-2).join("/") || parent || commonDir;
    }
    const parts = cleaned.split("/").filter(Boolean);
    return parts.slice(-2).join("/") || commonDir;
  }

  async function refresh() {
    loadGuard?.cancel();
    const guard = createAsyncGuard();
    loadGuard = guard;
    loading = true;
    error = null;
    try {
      const next = await getTurnCheckpointSettings(repoPath);
      if (guard.isLive()) settings = next;
    } catch (err) {
      if (guard.isLive()) error = describeError(err, "settings");
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  async function setHostDefault(next: boolean) {
    saving = true;
    error = null;
    try {
      settings = await saveTurnCheckpointSettings({
        repoPath,
        enabled: next,
        updateHostDefault: true,
      });
    } catch (err) {
      error = describeError(err, "settings");
    } finally {
      saving = false;
    }
  }

  async function setCurrentRepoPolicy(next: boolean | null) {
    if (!repoPath) return;
    saving = true;
    error = null;
    try {
      settings = await saveTurnCheckpointSettings({
        repoPath,
        enabled: next,
      });
    } catch (err) {
      error = describeError(err, "settings");
    } finally {
      saving = false;
    }
  }

  async function updateOverride(commonDir: string, next: boolean | null) {
    saving = true;
    error = null;
    try {
      settings = await saveTurnCheckpointSettings({
        repoPath,
        commonDir,
        enabled: next,
      });
    } catch (err) {
      error = describeError(err, "settings");
    } finally {
      saving = false;
    }
  }

  $effect(() => {
    void repoPath;
    if (!active) return;
    void refresh();
    return () => loadGuard?.cancel();
  });
</script>

<div class="flex flex-col gap-3" data-testid="turn-checkpoint-settings">
  <div class="flex items-start justify-between gap-2">
    <div>
      <h3 class="gp-label flex items-center gap-1.5">
        <History size={13} class="text-textMuted" />
        <span>Turn checkpoints</span>
      </h3>
      <p class="text-textMuted text-micro mt-0.5 leading-snug">
        Capture a restorable Git tree snapshot under <code>refs/gitpulse/turns/</code> at each agent turn boundary. Off by default; opt in globally or per repository.
      </p>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro flex items-center justify-between gap-2" data-tone="danger" role="alert">
      <span>{error}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void refresh()}>
        Try again
      </button>
    </div>
  {/if}

  {#if loading && !settings}
    <div class="text-micro text-textMuted">Loading turn checkpoint policy…</div>
  {:else if settings}
    <SettingToggle
      label="Capture turn checkpoints by default"
      description="Host default for repositories without a per-repository override. Off unless turned on because capture hashes worktree files."
      ariaLabel="Capture turn checkpoints by default"
      checked={settings.enabled}
      disabled={saving}
      onchange={(next) => void setHostDefault(next)}
    />

    {#if repoPath && settings.current_repo_key}
      <div
        class="rounded-lg border border-edge bg-surfaceHover/40 px-3 py-2.5 flex flex-wrap items-center justify-between gap-2"
        data-testid="turn-checkpoint-current-repo"
      >
        <div class="min-w-0">
          <div class="text-meta font-medium text-textPrimary">
            Current repository: <span class="font-mono">{formatRepoLabel(settings.current_repo_key)}</span>
          </div>
          <div class="text-micro text-textMuted">
            {#if settings.current_repo_override === null}
              Inheriting host default ({settings.enabled ? "On" : "Off"})
            {:else}
              Explicit override ({settings.current_repo_override ? "On" : "Off"})
            {/if}
          </div>
        </div>
        <div class="gp-segmented p-0.5! inline-flex shrink-0" role="group" aria-label="Current repository turn checkpoint policy">
          <button
            type="button"
            class="gp-seg-btn px-2! text-micro"
            disabled={saving}
            aria-pressed={settings.current_repo_override === null}
            data-active={settings.current_repo_override === null ? "true" : "false"}
            onclick={() => void setCurrentRepoPolicy(null)}
          >
            Default
          </button>
          <button
            type="button"
            class="gp-seg-btn px-2! text-micro"
            disabled={saving}
            aria-pressed={settings.current_repo_override === true}
            data-active={settings.current_repo_override === true ? "true" : "false"}
            onclick={() => void setCurrentRepoPolicy(true)}
          >
            On
          </button>
          <button
            type="button"
            class="gp-seg-btn px-2! text-micro"
            disabled={saving}
            aria-pressed={settings.current_repo_override === false}
            data-active={settings.current_repo_override === false ? "true" : "false"}
            onclick={() => void setCurrentRepoPolicy(false)}
          >
            Off
          </button>
        </div>
      </div>
    {/if}

    <div class="space-y-1.5" data-testid="turn-checkpoint-overrides">
      <div class="flex items-center justify-between">
        <span class="text-micro font-medium text-textMuted">Per-repository overrides</span>
        <span class="text-micro text-textMuted tabular-nums">{overrideEntries.length}</span>
      </div>
      {#if overrideEntries.length === 0}
        <p class="text-micro text-textMuted">
          No repository overrides configured. Toggle capture in the Turns rail or use the selector above to add one.
        </p>
      {:else}
        <ul class="divide-y divide-edge/60 rounded-lg border border-edge overflow-hidden">
          {#each overrideEntries as [commonDir, enabled] (commonDir)}
            <li class="flex items-center justify-between gap-2 px-3 py-2 bg-background/60">
              <div class="min-w-0">
                <div class="text-meta font-mono text-textPrimary truncate" title={commonDir}>
                  {formatRepoLabel(commonDir)}
                </div>
                <div class="text-micro font-mono text-textMuted truncate" title={commonDir}>
                  {commonDir}
                </div>
              </div>
              <div class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="gp-btn text-micro!"
                  data-size="sm"
                  disabled={saving}
                  onclick={() => void updateOverride(commonDir, !enabled)}
                  title="Switch override to {enabled ? 'Off' : 'On'}"
                >
                  <RotateCcw size={11} />
                  <span>{enabled ? "On" : "Off"}</span>
                </button>
                <button
                  type="button"
                  class="gp-icon-btn text-textMuted hover:text-danger"
                  disabled={saving}
                  aria-label="Remove override for {formatRepoLabel(commonDir)}"
                  title="Remove override (inherit host default)"
                  onclick={() => void updateOverride(commonDir, null)}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  {/if}
</div>
