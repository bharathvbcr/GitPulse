<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import { Check, FileCode2, RefreshCw, Save, ArrowRightLeft } from "@lucide/svelte";
  import { repoStore } from "../../stores/repoStore";
  import type { WorktreeHooksConfig, WorktreeHooksPreview } from "../../branches/types";
  import { formatError } from "../../ui/formatError";

  let preview = $state<WorktreeHooksPreview | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let converting = $state(false);
  let error = $state<string | null>(null);
  let statusMessage = $state<string | null>(null);

  let setupText = $state("");
  let preMergeText = $state("");
  let postMergeText = $state("");
  let archiveText = $state("");

  let activeRepo = $derived($repoStore.currentPath);
  let isExternalSource = $derived(
    preview !== null && preview.file !== ".waylode/hooks.json",
  );

  function splitCommands(text: string): string[] {
    return text
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter((line) => line.length > 0);
  }

  function hydrateFromPreview(next: WorktreeHooksPreview | null) {
    preview = next;
    setupText = (next?.config.post_create ?? []).join("\n");
    preMergeText = (next?.config.pre_merge ?? []).join("\n");
    postMergeText = (next?.config.post_merge ?? []).join("\n");
    archiveText = (next?.config.pre_remove ?? []).join("\n");
  }

  async function loadHooks(repoPath: string) {
    loading = true;
    error = null;
    statusMessage = null;
    try {
      const next = await invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", {
        repoPath,
      });
      if ($repoStore.currentPath === repoPath) {
        hydrateFromPreview(next);
      }
    } catch (err: unknown) {
      if ($repoStore.currentPath === repoPath) {
        hydrateFromPreview(null);
        error = formatError(err);
      }
    } finally {
      if ($repoStore.currentPath === repoPath) {
        loading = false;
      }
    }
  }

  async function saveHooks() {
    const repoPath = activeRepo;
    if (!repoPath || saving) return;
    saving = true;
    error = null;
    statusMessage = null;
    const config: WorktreeHooksConfig = {
      post_create: splitCommands(setupText),
      pre_merge: splitCommands(preMergeText),
      post_merge: splitCommands(postMergeText),
      pre_remove: splitCommands(archiveText),
    };
    try {
      const saved = await invoke<WorktreeHooksPreview>("cmd_save_worktree_hooks", {
        repoPath,
        config,
      });
      if ($repoStore.currentPath === repoPath) {
        hydrateFromPreview(saved);
        statusMessage = "Saved to .waylode/hooks.json and marked approved.";
      }
    } catch (err: unknown) {
      if ($repoStore.currentPath === repoPath) {
        error = formatError(err);
      }
    } finally {
      if ($repoStore.currentPath === repoPath) {
        saving = false;
      }
    }
  }

  async function convertHooks() {
    const repoPath = activeRepo;
    if (!repoPath || converting) return;
    converting = true;
    error = null;
    statusMessage = null;
    try {
      const converted = await invoke<WorktreeHooksPreview>("cmd_convert_worktree_hooks", {
        repoPath,
      });
      if ($repoStore.currentPath === repoPath) {
        hydrateFromPreview(converted);
        statusMessage = "Converted to .waylode/hooks.json and marked approved. Original file left untouched.";
      }
    } catch (err: unknown) {
      if ($repoStore.currentPath === repoPath) {
        error = formatError(err);
      }
    } finally {
      if ($repoStore.currentPath === repoPath) {
        converting = false;
      }
    }
  }

  $effect(() => {
    const repoPath = activeRepo;
    if (!repoPath) {
      hydrateFromPreview(null);
      error = null;
      statusMessage = null;
      return;
    }
    void loadHooks(repoPath);
  });
</script>

<div class="flex flex-col gap-4" data-testid="worktree-scripts-section">
  <section class="gp-card p-4 flex flex-col gap-3">
    <div class="flex items-start justify-between gap-3">
      <div class="min-w-0">
        <div class="flex items-center gap-2 flex-wrap">
          <h3 class="gp-label">Repository hooks</h3>
          {#if preview}
            <span class="gp-chip text-micro font-mono" data-testid="worktree-scripts-source">
              <FileCode2 size={11} />
              {preview.file}
            </span>
            <span
              class="gp-chip text-micro"
              data-tone={preview.approved ? "ok" : "warn"}
              data-testid="worktree-scripts-approval"
            >
              {#if preview.approved}
                <Check size={11} />
                Approved
              {:else}
                Needs approval
              {/if}
            </span>
          {:else if activeRepo && !loading}
            <span class="gp-chip text-micro" data-testid="worktree-scripts-source">
              No hooks file yet
            </span>
          {/if}
        </div>
        <p class="text-micro text-textMuted mt-1 truncate" title={activeRepo ?? ""}>
          {#if activeRepo}
            Active repository: <span class="font-mono text-textPrimary">{activeRepo}</span>
          {:else}
            Open a repository to view or edit its worktree scripts.
          {/if}
        </p>
      </div>
      {#if activeRepo}
        <button
          type="button"
          class="gp-btn shrink-0 flex items-center gap-1.5"
          data-size="sm"
          disabled={loading || saving || converting}
          onclick={() => activeRepo && void loadHooks(activeRepo)}
        >
          <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
          <span>Refresh</span>
        </button>
      {/if}
    </div>

    {#if isExternalSource && preview}
      <div class="gp-notice flex items-center justify-between gap-3 flex-wrap" data-tone="info">
        <span class="text-micro">
          Detected <span class="font-mono">{preview.file}</span>. Saving writes to
          <span class="font-mono">.waylode/hooks.json</span> without modifying the original file.
        </span>
        <button
          type="button"
          class="gp-btn shrink-0 flex items-center gap-1.5"
          data-size="sm"
          disabled={converting || saving || loading}
          onclick={convertHooks}
          data-testid="worktree-scripts-convert"
        >
          <ArrowRightLeft size={11} />
          <span>{converting ? "Converting…" : "Convert to .waylode/hooks.json"}</span>
        </button>
      </div>
    {/if}

    {#if error}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="worktree-scripts-error">
        {error}
      </div>
    {/if}

    {#if statusMessage}
      <div class="gp-notice" data-tone="ok" role="status" data-testid="worktree-scripts-status">
        {statusMessage}
      </div>
    {/if}

    {#if activeRepo}
      <div class="flex flex-col gap-3">
        <label class="flex flex-col gap-1">
          <span class="text-meta font-medium text-textPrimary">Setup</span>
          <span class="text-micro text-textMuted">
            Runs in the new worktree after creation. One shell command per line.
          </span>
          <textarea
            bind:value={setupText}
            rows={3}
            placeholder="bun install"
            class="gp-field-multi w-full font-mono text-micro"
            data-testid="worktree-script-setup"
          ></textarea>
        </label>

        <label class="flex flex-col gap-1">
          <span class="text-meta font-medium text-textPrimary">Pre-merge</span>
          <span class="text-micro text-textMuted">
            Runs in the worktree before merging into the target branch.
          </span>
          <textarea
            bind:value={preMergeText}
            rows={2}
            placeholder="bun run test"
            class="gp-field-multi w-full font-mono text-micro"
            data-testid="worktree-script-pre-merge"
          ></textarea>
        </label>

        <label class="flex flex-col gap-1">
          <span class="text-meta font-medium text-textPrimary">Post-merge</span>
          <span class="text-micro text-textMuted">
            Runs in the primary worktree after a worktree merges.
          </span>
          <textarea
            bind:value={postMergeText}
            rows={2}
            placeholder="bun run build"
            class="gp-field-multi w-full font-mono text-micro"
            data-testid="worktree-script-post-merge"
          ></textarea>
        </label>

        <label class="flex flex-col gap-1">
          <span class="text-meta font-medium text-textPrimary">Archive</span>
          <span class="text-micro text-textMuted">
            Runs in the worktree before removing it (maps Conductor archive scripts).
          </span>
          <textarea
            bind:value={archiveText}
            rows={2}
            placeholder="docker compose down"
            class="gp-field-multi w-full font-mono text-micro"
            data-testid="worktree-script-archive"
          ></textarea>
        </label>

        <div class="flex items-center justify-between gap-3 pt-1">
          <p class="text-micro text-textMuted">
            Waylode checks <span class="font-mono">.waylode/hooks.*</span>,
            <span class="font-mono">.gitpulse/hooks.*</span>,
            <span class="font-mono">conductor.json</span>,
            <span class="font-mono">.conductor/settings.toml</span>, and
            <span class="font-mono">.cursor/worktrees.json</span>.
          </p>
          <button
            type="button"
            class="gp-btn shrink-0 flex items-center gap-1.5"
            data-variant="primary"
            data-size="sm"
            disabled={saving || loading || converting}
            onclick={saveHooks}
            data-testid="worktree-scripts-save"
          >
            <Save size={11} />
            <span>{saving ? "Saving…" : "Save to .waylode/hooks.json"}</span>
          </button>
        </div>
      </div>
    {/if}
  </section>
</div>
