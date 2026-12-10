<script lang="ts">
  /**
   * Compact CI Playbooks status and inline configuration strip for the Actions
   * section of GitHubPanel.svelte.
   *
   * New playbooks default to human-approved suggest mode (`auto_launch: false`).
   * Auto-launch is opt-in per playbook and clearly badged.
   */
  import { ChevronDown, ChevronRight, Plus, ShieldCheck, Trash2 } from "@lucide/svelte";
  import { invoke } from "../../ipc/invoke";
  import { createDefaultPlaybook, formatCooldownSecs } from "../../github/ciPlaybooks";
  import type { CiAutoFixPlaybook, CiPlaybookState } from "../../github/types";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  let {
    onPlaybooksChanged,
  }: {
    onPlaybooksChanged?: (state: CiPlaybookState) => void;
  } = $props();

  let playbookState = $state<CiPlaybookState>({ playbooks: [], history: {} });
  let loading = $state(false);
  let saving = $state(false);
  let expanded = $state(false);
  let error = $state<string | null>(null);
  let drafts = $state<CiAutoFixPlaybook[]>([]);

  const enabledCount = $derived(playbookState.playbooks.filter((p) => p.enabled).length);
  const autoLaunchCount = $derived(playbookState.playbooks.filter((p) => p.enabled && p.auto_launch).length);
  const historyCount = $derived(Object.keys(playbookState.history).length);

  async function loadPlaybooks() {
    loading = true;
    error = null;
    try {
      const next = await invoke<CiPlaybookState>("cmd_github_ci_playbooks_list");
      playbookState = next;
      drafts = next.playbooks.map((p) => ({ ...p, labels: [...p.labels] }));
      onPlaybooksChanged?.(next);
    } catch (err) {
      error = `Couldn't load CI playbooks. ${formatError(err)}`;
    } finally {
      loading = false;
    }
  }

  $effect(() => {
    void loadPlaybooks();
  });

  function addPlaybook() {
    const next = createDefaultPlaybook(drafts.length + 1);
    drafts = [...drafts, next];
    expanded = true;
  }

  function removePlaybook(index: number) {
    drafts = drafts.filter((_, idx) => idx !== index);
  }

  async function savePlaybooks() {
    if (saving) return;
    saving = true;
    error = null;
    try {
      const saved = await invoke<CiPlaybookState>("cmd_github_ci_playbooks_save", {
        playbooks: drafts,
      });
      playbookState = saved;
      drafts = saved.playbooks.map((p) => ({ ...p, labels: [...p.labels] }));
      onPlaybooksChanged?.(saved);
    } catch (err) {
      error = `Couldn't save CI playbooks. ${formatError(err)}`;
    } finally {
      saving = false;
    }
  }
</script>

<div
  class="mb-2 rounded-xl border border-edge bg-surface/80 px-2.5 py-2 text-meta"
  data-testid="ci-playbooks-strip"
>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <button
      type="button"
      class="flex items-center gap-1.5 text-left text-textPrimary font-medium hover:text-accent transition-colors"
      aria-expanded={expanded}
      onclick={() => (expanded = !expanded)}
    >
      {#if expanded}
        <ChevronDown size={13} class="text-textMuted shrink-0" />
      {:else}
        <ChevronRight size={13} class="text-textMuted shrink-0" />
      {/if}
      <ShieldCheck size={13} class="text-accent shrink-0" />
      <span>CI Playbooks</span>
    </button>
    <div class="flex flex-wrap items-center gap-1.5">
      <span class="gp-chip" data-tone={enabledCount > 0 ? "accent" : "neutral"}>
        {enabledCount}/{playbookState.playbooks.length} enabled
      </span>
      <span class="gp-chip" data-tone={autoLaunchCount > 0 ? "warn" : "neutral"}>
        {autoLaunchCount > 0 ? `${autoLaunchCount} auto-launch` : "suggest mode"}
      </span>
      {#if historyCount > 0}
        <span class="gp-chip" data-tone="neutral">
          {historyCount} tracked
        </span>
      {/if}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading || saving}
        onclick={addPlaybook}
      >
        <Plus size={12} />
        Add rule
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice mt-2" data-tone="danger" role="alert">{error}</div>
  {/if}

  {#if expanded}
    <div class="mt-2.5 space-y-2">
      {#if drafts.length === 0}
        <div class="text-micro text-textMuted">
          No CI playbooks configured yet. Add a rule to prepare bounded fix worktrees when matching workflows turn red.
        </div>
      {:else}
        {#each drafts as pb, idx (`${idx}:${pb.id}`)}
          <div class="rounded-lg border border-edge bg-background/70 p-2 space-y-2">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="flex items-center gap-2 min-w-0 flex-1">
                <Checkbox
                  ariaLabel={`Enable ${pb.name || pb.id}`}
                  checked={pb.enabled}
                  onchange={(checked) => (pb.enabled = checked)}
                />
                <input
                  type="text"
                  class="gp-field min-w-0 flex-1 text-micro"
                  placeholder="Playbook name"
                  aria-label="Playbook name"
                  bind:value={pb.name}
                />
                <input
                  type="text"
                  class="gp-field w-28 font-mono text-micro"
                  placeholder="id"
                  aria-label="Playbook id"
                  bind:value={pb.id}
                />
              </div>
              <button
                type="button"
                class="gp-icon-btn text-textMuted hover:text-danger"
                title="Remove playbook"
                aria-label={`Remove playbook ${pb.name || pb.id}`}
                onclick={() => removePlaybook(idx)}
              >
                <Trash2 size={12} />
              </button>
            </div>

            <div class="grid grid-cols-2 gap-1.5 sm:grid-cols-4">
              <label class="space-y-0.5">
                <span class="text-micro text-textMuted">Workflow</span>
                <input
                  type="text"
                  class="gp-field w-full font-mono text-micro"
                  placeholder="*"
                  bind:value={pb.workflow_pattern}
                />
              </label>
              <label class="space-y-0.5">
                <span class="text-micro text-textMuted">Check</span>
                <input
                  type="text"
                  class="gp-field w-full font-mono text-micro"
                  placeholder="*"
                  bind:value={pb.check_pattern}
                />
              </label>
              <label class="space-y-0.5">
                <span class="text-micro text-textMuted">Branch prefix</span>
                <input
                  type="text"
                  class="gp-field w-full font-mono text-micro"
                  placeholder="any"
                  bind:value={pb.branch_prefix}
                />
              </label>
              <label class="space-y-0.5">
                <span class="text-micro text-textMuted">Launcher</span>
                <input
                  type="text"
                  class="gp-field w-full font-mono text-micro"
                  placeholder="claude"
                  bind:value={pb.launcher}
                />
              </label>
            </div>

            <div class="flex flex-wrap items-center gap-3 text-micro text-textMuted">
              <label class="flex items-center gap-1">
                <span>Max retries</span>
                <input
                  type="number"
                  min="0"
                  max="10"
                  class="gp-field w-14 font-mono text-micro"
                  bind:value={pb.max_retries}
                />
              </label>
              <label class="flex items-center gap-1">
                <span>Cooldown ({formatCooldownSecs(pb.cooldown_secs)})</span>
                <input
                  type="number"
                  min="0"
                  step="30"
                  class="gp-field w-20 font-mono text-micro"
                  bind:value={pb.cooldown_secs}
                />
              </label>
              <label class="flex items-center gap-1.5 cursor-pointer">
                <Checkbox
                  ariaLabel={`Auto-launch ${pb.name || pb.id}`}
                  checked={pb.auto_launch}
                  onchange={(checked) => (pb.auto_launch = checked)}
                />
                <span>Auto-launch on red CI</span>
              </label>
            </div>

            <textarea
              class="gp-field-multi w-full min-h-12 text-micro"
              placeholder="Instruction template prepended above the untrusted CI log block"
              aria-label={`Instructions for ${pb.name || pb.id}`}
              bind:value={pb.instruction_template}
            ></textarea>
          </div>
        {/each}
      {/if}

      <div class="flex items-center justify-end gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={saving}
          onclick={() => void savePlaybooks()}
        >
          {saving ? "Saving…" : "Save playbooks"}
        </button>
      </div>
    </div>
  {/if}
</div>
