<script lang="ts">
  import { untrack } from "svelte";
  import { Check, FileCode2, FolderPlus, ShieldAlert, ShieldCheck, Sparkles } from "@lucide/svelte";
  import Dialog from "./Dialog.svelte";
  import { invoke } from "../ipc/invoke";
  import { reportPanelError } from "../diagnostics/report";
  import { toastStore } from "../stores/toastStore";
  import type {
    WorktreeHooksConfig,
    WorktreeHooksPreview,
    WorktreeIncludeFile,
  } from "../branches/types";
  import {
    COMMON_WORKTREE_INCLUDE_PATTERNS,
    WORKTREE_HOOK_TEMPLATES,
    type WorktreeHookTemplate,
    type WorktreeSetupTab,
  } from "../worktrees/setupRequests";

  let {
    open = $bindable(false),
    repoPath,
    initialTab = "scripts",
    onclose,
    onchanged,
  }: {
    open?: boolean;
    repoPath: string;
    initialTab?: WorktreeSetupTab;
    onclose?: () => void;
    onchanged?: () => void;
  } = $props();

  let activeTab = $state<WorktreeSetupTab>("scripts");
  let loading = $state(false);
  let savingHooks = $state(false);
  let approving = $state(false);
  let savingInclude = $state(false);
  let error = $state<string | null>(null);

  let preview = $state<WorktreeHooksPreview | null>(null);
  let postCreateText = $state("");
  let runText = $state("");
  let preRemoveText = $state("");
  let preMergeText = $state("");
  let postMergeText = $state("");
  let selectedTemplate = $state<WorktreeHookTemplate["id"] | null>(null);

  let includeFile = $state<WorktreeIncludeFile>({ exists: false, content: "" });
  let includeText = $state("");
  let loadedRepo = $state<string | null>(null);

  function linesToList(text: string): string[] {
    return text
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
  }

  function listToLines(list: readonly string[] | undefined): string {
    return (list ?? []).join("\n");
  }

  function hydrateFromConfig(config: WorktreeHooksConfig | null) {
    postCreateText = listToLines(config?.post_create);
    runText = listToLines(config?.run);
    preRemoveText = listToLines(config?.pre_remove);
    preMergeText = listToLines(config?.pre_merge);
    postMergeText = listToLines(config?.post_merge);
  }

  function currentDraftConfig(): WorktreeHooksConfig {
    return {
      post_create: linesToList(postCreateText),
      pre_remove: linesToList(preRemoveText),
      pre_merge: linesToList(preMergeText),
      post_merge: linesToList(postMergeText),
      run: linesToList(runText),
    };
  }

  const hasUnsavedHookEdits = $derived.by(() => {
    const draft = currentDraftConfig();
    const saved = preview?.config ?? {
      post_create: [],
      pre_remove: [],
      pre_merge: [],
      post_merge: [],
      run: [],
    };
    return JSON.stringify(draft) !== JSON.stringify(saved);
  });

  const hasUnsavedIncludeEdits = $derived(includeText !== includeFile.content);

  async function loadAll(targetRepo: string) {
    if (!targetRepo) return;
    loading = true;
    error = null;
    try {
      const [hooksResult, includeResult] = await Promise.all([
        invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", {
          repoPath: targetRepo,
        }),
        invoke<WorktreeIncludeFile>("cmd_read_worktree_include", {
          repoPath: targetRepo,
        }),
      ]);
      if (repoPath !== targetRepo) return;
      preview = hooksResult;
      hydrateFromConfig(hooksResult?.config ?? null);
      includeFile = includeResult;
      includeText = includeResult.content;
      loadedRepo = targetRepo;
    } catch (err: unknown) {
      if (repoPath === targetRepo) error = reportPanelError("worktrees", err);
    } finally {
      if (repoPath === targetRepo) loading = false;
    }
  }

  $effect(() => {
    if (!open || !repoPath) return;
    const targetRepo = repoPath;
    const startTab = initialTab;
    untrack(() => {
      activeTab = startTab;
      selectedTemplate = null;
      if (loadedRepo !== targetRepo || !preview) {
        void loadAll(targetRepo);
      } else {
        void loadAll(targetRepo);
      }
    });
  });

  function applyTemplate(template: WorktreeHookTemplate) {
    selectedTemplate = template.id;
    hydrateFromConfig(template.config);
    if (!includeText.trim() && template.includePatterns.length > 0) {
      includeText = `${template.includePatterns.join("\n")}\n`;
    }
  }

  function appendIncludePattern(pattern: string) {
    const existing = includeText
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    if (existing.includes(pattern)) return;
    const base = includeText.trimEnd();
    includeText = base ? `${base}\n${pattern}\n` : `${pattern}\n`;
  }

  async function saveHooks() {
    if (!repoPath || savingHooks) return;
    savingHooks = true;
    error = null;
    try {
      const saved = await invoke<WorktreeHooksPreview>("cmd_save_worktree_hooks", {
        repoPath,
        config: currentDraftConfig(),
        // Saving never auto-approves: the exact saved bytes are approved
        // separately below, after the person has reviewed them.
        approve: false,
      });
      preview = saved;
      hydrateFromConfig(saved.config);
      toastStore.info(
        saved.approved
          ? `Saved ${saved.file} (exact content already approved).`
          : `Saved ${saved.file}. Review and approve the exact file before hooks run.`,
      );
      onchanged?.();
    } catch (err: unknown) {
      error = reportPanelError("worktrees", err);
    } finally {
      savingHooks = false;
    }
  }

  async function approveSavedHooks() {
    if (!repoPath || !preview || approving) return;
    approving = true;
    error = null;
    try {
      await invoke("cmd_approve_worktree_hooks", {
        repoPath,
        content: preview.content,
      });
      const refreshed = await invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", {
        repoPath,
      });
      preview = refreshed;
      if (refreshed?.approved) {
        toastStore.success(`Approved ${refreshed.file} for this repository.`);
        onchanged?.();
      }
    } catch (err: unknown) {
      error = reportPanelError("worktrees", err);
    } finally {
      approving = false;
    }
  }

  async function saveInclude() {
    if (!repoPath || savingInclude) return;
    savingInclude = true;
    error = null;
    try {
      const saved = await invoke<WorktreeIncludeFile>("cmd_save_worktree_include", {
        repoPath,
        content: includeText,
      });
      includeFile = saved;
      includeText = saved.content;
      toastStore.success("Saved .worktreeinclude.");
      onchanged?.();
    } catch (err: unknown) {
      error = reportPanelError("worktrees", err);
    } finally {
      savingInclude = false;
    }
  }
</script>

<Dialog bind:open size="lg" title="Worktree Setup" {onclose}>
  <div class="space-y-3" data-testid="worktree-setup-modal">
    <p class="text-micro text-textMuted">
      Configure lifecycle scripts in <code class="font-mono text-textPrimary">.waylode/hooks.json</code>
      and gitignored files copied via <code class="font-mono text-textPrimary">.worktreeinclude</code>.
      Saving never auto-approves scripts; every hook file must be explicitly approved byte for byte.
    </p>

    <div class="flex items-center gap-1 pb-1" role="tablist" aria-label="Worktree Setup sections">
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === "scripts"}
        data-testid="worktree-setup-tab-scripts"
        class="gp-btn"
        data-variant={activeTab === "scripts" ? "primary" : "ghost"}
        data-size="sm"
        onclick={() => (activeTab = "scripts")}
      >
        <FileCode2 size={12} />
        <span>Scripts</span>
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === "include"}
        data-testid="worktree-setup-tab-include"
        class="gp-btn"
        data-variant={activeTab === "include" ? "primary" : "ghost"}
        data-size="sm"
        onclick={() => (activeTab = "include")}
      >
        <FolderPlus size={12} />
        <span>Included Files</span>
      </button>
    </div>

    {#if error}
      <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
    {/if}

    {#if loading}
      <p class="text-meta text-textMuted py-4">Loading repository worktree configuration…</p>
    {:else if activeTab === "scripts"}
      <div class="space-y-3">
        <div class="space-y-1">
          <div class="flex items-center gap-1.5 text-micro font-medium text-textMuted">
            <Sparkles size={11} />
            <span>Starter templates</span>
          </div>
          <div class="flex flex-wrap gap-1.5">
            {#each WORKTREE_HOOK_TEMPLATES as tpl (tpl.id)}
              <button
                type="button"
                class="gp-btn"
                data-variant={selectedTemplate === tpl.id ? "primary" : "secondary"}
                data-size="sm"
                data-testid="worktree-template-{tpl.id}"
                title={tpl.description}
                onclick={() => applyTemplate(tpl)}
              >
                {tpl.label}
              </button>
            {/each}
          </div>
        </div>

        <div class="grid grid-cols-1 gap-2.5">
          <label class="block space-y-1">
            <span class="text-micro font-medium text-textPrimary">
              Setup after create
              <span class="text-textMuted font-normal">— one shell command per line, runs in new worktrees</span>
            </span>
            <textarea
              bind:value={postCreateText}
              rows={2}
              placeholder="npm ci"
              data-testid="worktree-hook-post-create"
              class="gp-field-multi w-full font-mono text-micro"
            ></textarea>
          </label>

          <label class="block space-y-1">
            <span class="text-micro font-medium text-textPrimary">
              Run action
              <span class="text-textMuted font-normal">— runs in a terminal tab with $WAYLODE_PORT / $GITPULSE_PORT</span>
            </span>
            <textarea
              bind:value={runText}
              rows={2}
              placeholder="npm run dev -- --port $WAYLODE_PORT"
              data-testid="worktree-hook-run"
              class="gp-field-multi w-full font-mono text-micro"
            ></textarea>
          </label>

          <label class="block space-y-1">
            <span class="text-micro font-medium text-textPrimary">
              Teardown before remove
              <span class="text-textMuted font-normal">— runs in the worktree before its directory is deleted</span>
            </span>
            <textarea
              bind:value={preRemoveText}
              rows={2}
              placeholder="docker compose down"
              data-testid="worktree-hook-pre-remove"
              class="gp-field-multi w-full font-mono text-micro"
            ></textarea>
          </label>

          <div class="grid grid-cols-1 md:grid-cols-2 gap-2.5">
            <label class="block space-y-1">
              <span class="text-micro font-medium text-textPrimary">
                Before merge
              </span>
              <textarea
                bind:value={preMergeText}
                rows={2}
                placeholder="npm test"
                data-testid="worktree-hook-pre-merge"
                class="gp-field-multi w-full font-mono text-micro"
              ></textarea>
            </label>

            <label class="block space-y-1">
              <span class="text-micro font-medium text-textPrimary">
                After merge
              </span>
              <textarea
                bind:value={postMergeText}
                rows={2}
                placeholder="echo merged"
                data-testid="worktree-hook-post-merge"
                class="gp-field-multi w-full font-mono text-micro"
              ></textarea>
            </label>
          </div>
        </div>

        <div class="flex items-center justify-between gap-2 pt-1">
          <span class="text-micro text-textMuted">
            {#if hasUnsavedHookEdits}
              Unsaved changes — save to update <code class="font-mono">.waylode/hooks.json</code> before approving.
            {:else if preview}
              Showing saved <code class="font-mono">{preview.file}</code>.
            {:else}
              No hooks file exists yet. Save to create <code class="font-mono">.waylode/hooks.json</code>.
            {/if}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="worktree-save-hooks"
            disabled={savingHooks}
            onclick={() => void saveHooks()}
          >
            {savingHooks ? "Saving…" : "Save hooks"}
          </button>
        </div>

        {#if preview}
          <div class="rounded-xl border border-edge-soft bg-surface p-2.5 space-y-2" data-testid="worktree-setup-approval">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-1.5 text-micro font-medium">
                {#if preview.approved}
                  <ShieldCheck size={13} class="text-ok" />
                  <span class="text-ok">Approved for this exact file</span>
                {:else}
                  <ShieldAlert size={13} class="text-warn" />
                  <span class="text-warn">Not approved — nothing runs until you approve this exact file</span>
                {/if}
              </div>
              {#if !preview.approved}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  data-testid="worktree-approve-exact-hooks"
                  disabled={approving || hasUnsavedHookEdits}
                  title={hasUnsavedHookEdits ? "Save your edits before approving the file on disk" : "Approve this exact hooks file"}
                  onclick={() => void approveSavedHooks()}
                >
                  <Check size={12} />
                  <span>{approving ? "Approving…" : "Approve these hooks"}</span>
                </button>
              {/if}
            </div>
            <pre class="max-h-36 overflow-auto rounded-lg bg-surfaceHover/60 p-2 font-mono text-micro text-textPrimary whitespace-pre-wrap">{preview.content}</pre>
          </div>
        {/if}
      </div>
    {:else}
      <div class="space-y-3" data-testid="worktree-include-editor">
        <p class="text-micro text-textMuted">
          List gitignore-style patterns for local ignored files (such as <code class="font-mono">.env</code>)
          to copy into new worktrees. Only regular gitignored files are copied — tracked files and symlinks are always skipped.
        </p>

        <div class="flex flex-wrap gap-1.5">
          {#each COMMON_WORKTREE_INCLUDE_PATTERNS as pattern (pattern)}
            <button
              type="button"
              class="gp-btn font-mono"
              data-variant="secondary"
              data-size="sm"
              onclick={() => appendIncludePattern(pattern)}
            >
              + {pattern}
            </button>
          {/each}
        </div>

        <label class="block space-y-1">
          <span class="text-micro font-medium text-textPrimary">
            <code class="font-mono">.worktreeinclude</code> patterns
          </span>
          <textarea
            bind:value={includeText}
            rows={7}
            placeholder=".env&#10;.env.local"
            data-testid="worktree-include-textarea"
            class="gp-field-multi w-full font-mono text-micro"
          ></textarea>
        </label>

        <div class="flex items-center justify-between gap-2">
          <span class="text-micro text-textMuted">
            {#if hasUnsavedIncludeEdits}
              Unsaved changes.
            {:else if includeFile.exists}
              Saved at repository root (<code class="font-mono">.worktreeinclude</code>).
            {:else}
              No <code class="font-mono">.worktreeinclude</code> file yet.
            {/if}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="worktree-save-include"
            disabled={savingInclude}
            onclick={() => void saveInclude()}
          >
            {savingInclude ? "Saving…" : "Save .worktreeinclude"}
          </button>
        </div>
      </div>
    {/if}
  </div>
</Dialog>
