<script lang="ts">
  import { onMount } from "svelte";
  import { X, Plus, Trash2 } from "@lucide/svelte";
  import { invoke } from "../ipc/invoke";
  import { reportPanelError } from "../diagnostics/report";
  import { LAYERS } from "../ui/layers";
  import type { WorktreeHooksConfig, WorktreeHooksPreview } from "../branches/types";
  import {
    WORKTREE_SCRIPT_TEMPLATES,
    cloneHooksConfig,
    emptyHooksConfig,
    type WorktreeScriptTemplate,
  } from "../worktrees/scriptTemplates";

  type DrawerTab = "setup" | "run" | "teardown" | "include";

  interface Props {
    repoPath: string;
    initialPreview: WorktreeHooksPreview | null;
    onClose: () => void;
    onSaved: (preview: WorktreeHooksPreview) => void;
  }

  let { repoPath, initialPreview, onClose, onSaved }: Props = $props();

  let activeTab = $state<DrawerTab>("setup");
  let config = $state<WorktreeHooksConfig>(emptyHooksConfig());
  let includeContent = $state("");
  let activeTemplateId = $state<WorktreeScriptTemplate["id"] | null>(null);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let sourceFile = $state<string | null>(null);

  const activeFileLabel = $derived(
    sourceFile && sourceFile !== ".waylode/hooks.json"
      ? `${sourceFile} → saves to .waylode/hooks.json`
      : ".waylode/hooks.json",
  );

  onMount(() => {
    config = initialPreview ? cloneHooksConfig(initialPreview.config) : emptyHooksConfig();
    sourceFile = initialPreview?.file ?? null;
    void loadLatest();
  });

  async function loadLatest() {
    if (!repoPath) return;
    loading = true;
    error = null;
    try {
      const [preview, include] = await Promise.all([
        invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", { repoPath }),
        invoke<string>("cmd_read_worktree_include", { repoPath }),
      ]);
      if (preview) {
        config = cloneHooksConfig(preview.config);
        sourceFile = preview.file;
      } else {
        config = emptyHooksConfig();
        sourceFile = null;
      }
      includeContent = include ?? "";
    } catch (err: unknown) {
      error = reportPanelError("worktrees", err);
    } finally {
      loading = false;
    }
  }

  function applyTemplate(template: WorktreeScriptTemplate) {
    activeTemplateId = template.id;
    config = {
      ...config,
      post_create: [...template.post_create],
      run: [...template.run],
      pre_remove: [...template.pre_remove],
    };
    if (!includeContent.trim()) {
      includeContent = template.worktreeInclude;
    }
  }

  function currentListKey(tab: Exclude<DrawerTab, "include">): "post_create" | "run" | "pre_remove" {
    if (tab === "setup") return "post_create";
    if (tab === "run") return "run";
    return "pre_remove";
  }

  function addCommand(tab: Exclude<DrawerTab, "include">) {
    const key = currentListKey(tab);
    config = { ...config, [key]: [...config[key], ""] };
  }

  function updateCommand(tab: Exclude<DrawerTab, "include">, index: number, value: string) {
    const key = currentListKey(tab);
    const next = config[key].slice();
    next[index] = value;
    config = { ...config, [key]: next };
  }

  function removeCommand(tab: Exclude<DrawerTab, "include">, index: number) {
    const key = currentListKey(tab);
    const next = config[key].filter((_, i) => i !== index);
    config = { ...config, [key]: next };
  }

  async function saveAndApprove() {
    if (!repoPath || saving) return;
    saving = true;
    error = null;
    try {
      const [savedPreview] = await Promise.all([
        invoke<WorktreeHooksPreview>("cmd_save_worktree_hooks", {
          repoPath,
          config,
        }),
        invoke<string>("cmd_save_worktree_include", {
          repoPath,
          content: includeContent,
        }),
      ]);
      sourceFile = savedPreview.file;
      onSaved(savedPreview);
    } catch (err: unknown) {
      error = reportPanelError("worktrees", err);
    } finally {
      saving = false;
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }
</script>

<svelte:window onkeydown={handleKeydown} />

<div
  class="fixed inset-0 flex justify-end bg-background/60"
  style="z-index: {LAYERS.MODAL}"
  role="dialog"
  aria-modal="true"
  aria-label="Repository Scripts"
  data-testid="worktree-scripts-drawer"
>
  <button
    type="button"
    class="flex-1 cursor-default"
    aria-label="Close repository scripts backdrop"
    onclick={onClose}
  ></button>

  <section
    class="w-full max-w-[540px] h-full bg-surface border border-edgeStrong shadow-float flex flex-col justify-between"
  >
    <!-- Drawer Header -->
    <div class="px-5 pt-4 pb-3 bg-surfaceHover/35 flex items-start justify-between gap-3 shrink-0">
      <div class="min-w-0">
        <h2 class="text-base font-semibold text-textPrimary leading-tight">Repository Scripts</h2>
        <p class="font-mono text-meta text-textMuted mt-0.5 truncate" data-testid="scripts-drawer-file">
          {activeFileLabel}
        </p>
      </div>
      <button
        type="button"
        class="p-1 rounded-lg text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors"
        title="Close"
        aria-label="Close repository scripts"
        onclick={onClose}
      >
        <X size={16} />
      </button>
    </div>

    <!-- Drawer Body -->
    <div class="flex-1 overflow-y-auto px-5 py-4 flex flex-col gap-4">
      <!-- Four Horizontal Tabs -->
      <div class="flex items-center gap-1 p-1 rounded-xl bg-background/80 border border-edge" role="tablist" aria-label="Script stages">
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "setup"}
          data-testid="scripts-tab-setup"
          class="px-2.5 py-1.5 rounded-lg text-xs font-medium transition-colors {activeTab === 'setup'
            ? 'bg-accent/15 text-accent'
            : 'text-textMuted hover:text-textPrimary'}"
          onclick={() => (activeTab = "setup")}
        >
          Setup
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "run"}
          data-testid="scripts-tab-run"
          class="px-2.5 py-1.5 rounded-lg text-xs font-medium transition-colors {activeTab === 'run'
            ? 'bg-accent/15 text-accent'
            : 'text-textMuted hover:text-textPrimary'}"
          onclick={() => (activeTab = "run")}
        >
          Run
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "teardown"}
          data-testid="scripts-tab-teardown"
          class="px-2.5 py-1.5 rounded-lg text-xs font-medium transition-colors {activeTab === 'teardown'
            ? 'bg-accent/15 text-accent'
            : 'text-textMuted hover:text-textPrimary'}"
          onclick={() => (activeTab = "teardown")}
        >
          Teardown
        </button>
        <button
          type="button"
          role="tab"
          aria-selected={activeTab === "include"}
          data-testid="scripts-tab-include"
          class="px-2.5 py-1.5 rounded-lg text-xs font-medium transition-colors {activeTab === 'include'
            ? 'bg-accent/15 text-accent'
            : 'text-textMuted hover:text-textPrimary'}"
          onclick={() => (activeTab = "include")}
        >
          Included Files (.worktreeinclude)
        </button>
      </div>

      {#if error}
        <div class="gp-notice" data-tone="danger" role="alert">{error}</div>
      {/if}

      <!-- Starter Template Bar -->
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <span class="text-meta text-textMuted">Starter templates</span>
        <div class="flex items-center gap-1.5 flex-wrap">
          {#each WORKTREE_SCRIPT_TEMPLATES as template (template.id)}
            <button
              type="button"
              data-testid={`scripts-template-${template.id}`}
              class="px-2.5 py-1 rounded-full border text-meta transition-colors {activeTemplateId === template.id
                ? 'bg-accent/15 border-accent text-textPrimary'
                : 'bg-background border-edge text-textMuted hover:text-textPrimary hover:bg-surfaceHover'}"
              onclick={() => applyTemplate(template)}
            >
              {template.label}
            </button>
          {/each}
        </div>
      </div>

      {#if loading}
        <p class="text-xs text-textMuted">Loading repository scripts…</p>
      {:else if activeTab === "include"}
        <div class="flex flex-col gap-2">
          <label for="worktree-include-textarea" class="text-meta text-textMuted">
            Gitignored file patterns to copy into new worktrees (.worktreeinclude)
          </label>
          <textarea
            id="worktree-include-textarea"
            data-testid="worktree-include-editor"
            rows={8}
            bind:value={includeContent}
            placeholder={".env\n.env.local\n"}
            class="w-full rounded-xl bg-background border border-edge p-3 font-mono text-xs text-textPrimary focus:outline-none focus:border-accent resize-y"
          ></textarea>
          <p class="text-micro text-textMuted">
            Uses .gitignore pattern syntax. Only gitignored files matching these patterns are copied via reflink/CoW; tracked files are never duplicated.
          </p>
        </div>
      {:else}
        {@const key = currentListKey(activeTab)}
        {@const commands = config[key]}
        {@const caption =
          activeTab === "setup"
            ? "Setup commands (runs after worktree creation)"
            : activeTab === "run"
              ? "Run commands (started on demand per worktree)"
              : "Teardown commands (runs before worktree removal)"}
        {@const placeholder =
          activeTab === "setup"
            ? "pnpm install --frozen-lockfile"
            : activeTab === "run"
              ? "pnpm dev"
              : "pnpm db:drop-worktree"}

        <div class="flex flex-col gap-2">
          <div class="flex items-center justify-between">
            <span class="text-meta text-textMuted">{caption}</span>
          </div>

          <div class="rounded-xl bg-background border border-edge p-1 space-y-1 overflow-hidden">
            {#if commands.length === 0}
              <div class="px-3 py-3 text-xs text-textMuted">
                No commands configured yet. Pick a starter template or add a command below.
              </div>
            {:else}
              {#each commands as cmd, index (index)}
                <div class="flex items-center justify-between px-2.5 py-1.5 rounded-lg hover:bg-surfaceHover/50 group">
                  <div class="flex items-center gap-2.5 flex-1 min-w-0">
                    <span class="font-mono text-meta text-faint select-none w-4 text-right shrink-0">
                      {index + 1}
                    </span>
                    <input
                      type="text"
                      value={cmd}
                      {placeholder}
                      aria-label={`${activeTab} command ${index + 1}`}
                      oninput={(e) => updateCommand(activeTab, index, (e.currentTarget as HTMLInputElement).value)}
                      class="w-full bg-transparent border-0 p-0 font-mono text-xs text-textPrimary focus:ring-0 focus:outline-none"
                    />
                  </div>
                  <button
                    type="button"
                    class="p-1 rounded text-textMuted hover:text-danger opacity-60 group-hover:opacity-100 transition-opacity"
                    title="Remove command"
                    aria-label={`Remove command ${index + 1}`}
                    onclick={() => removeCommand(activeTab, index)}
                  >
                    <X size={13} />
                  </button>
                </div>
              {/each}
            {/if}
          </div>

          <button
            type="button"
            data-testid="scripts-add-command"
            class="self-start flex items-center gap-1 px-2.5 py-1.5 rounded-lg border border-edge text-textMuted hover:text-textPrimary hover:bg-surfaceHover text-meta transition-colors mt-1"
            onclick={() => addCommand(activeTab)}
          >
            <Plus size={12} />
            <span>Add command</span>
          </button>
        </div>

        {#if activeTab === "setup"}
          <!-- Secondary Preview Card: Teardown Command -->
          <div class="rounded-xl bg-surfaceHover/40 border border-edge p-3.5 flex flex-col gap-2 mt-1">
            <div class="flex items-center justify-between gap-2">
              <div class="flex items-center gap-1.5">
                <Trash2 size={13} class="text-textMuted" />
                <span class="text-xs font-medium text-textPrimary">Teardown</span>
              </div>
              <button
                type="button"
                class="text-micro text-textMuted hover:text-accent transition-colors"
                onclick={() => (activeTab = "teardown")}
              >
                Runs before worktree removal
              </button>
            </div>
            <div class="rounded-lg bg-background border border-edge px-3 py-2 font-mono text-xs text-textMuted">
              {config.pre_remove[0] || "No teardown commands configured"}
            </div>
          </div>
        {/if}
      {/if}
    </div>

    <!-- Sticky Footer -->
    <div class="px-5 py-3 bg-surfaceHover/35 flex items-center justify-end gap-2 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        disabled={saving}
        onclick={onClose}
      >
        Cancel
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={saving || loading}
        data-testid="scripts-save-approve"
        onclick={() => void saveAndApprove()}
      >
        {saving ? "Saving…" : "Save and approve"}
      </button>
    </div>
  </section>
</div>
