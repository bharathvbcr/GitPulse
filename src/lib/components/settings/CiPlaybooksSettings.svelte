<script lang="ts">
  import { onMount } from "svelte";
  import { Plus, RefreshCw, ShieldAlert, Trash2, Check } from "@lucide/svelte";
  import {
    dismissCiPlaybookProposal,
    listCiPlaybookProposals,
    listCiPlaybooks,
    saveCiPlaybooks,
    type CiAutoFixPlaybook,
    type CiFixLaneLaunchSpec,
  } from "../../github/ciPlaybooks";
  import { newID, putTask } from "../../workbench/client";
  import { formatError } from "../../ui/formatError";
  import SettingToggle from "../SettingToggle.svelte";

  let {
    active = true,
  }: {
    active?: boolean;
  } = $props();

  let playbooks = $state<CiAutoFixPlaybook[]>([]);
  let proposals = $state<CiFixLaneLaunchSpec[]>([]);
  let loading = $state(false);
  let saving = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let showAddForm = $state(false);
  let expandedProposalId = $state<string | null>(null);
  let confirmingTaskId = $state<string | null>(null);
  let loaded = false;

  // Draft form for adding a new playbook
  let draftName = $state("");
  let draftWorkflow = $state("*");
  let draftCheck = $state("*");
  let draftBranchPrefix = $state("gitpulse/");
  let draftLauncher = $state("claude");
  let draftMaxRetries = $state(3);
  let draftCooldownMins = $state(5);
  let draftInstruction = $state(
    "Diagnose the failing CI check, apply the minimal targeted fix, and verify locally before reporting back.",
  );

  async function loadAll() {
    loading = true;
    error = null;
    try {
      const [rules, pending] = await Promise.all([
        listCiPlaybooks(),
        listCiPlaybookProposals(),
      ]);
      playbooks = rules;
      proposals = pending;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    if (active && !loaded) {
      loaded = true;
      void loadAll();
    }
  });

  $effect(() => {
    if (active && !loaded) {
      loaded = true;
      void loadAll();
    }
  });

  function slugify(raw: string): string {
    const cleaned = raw
      .toLowerCase()
      .replace(/[^a-z0-9_-]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48);
    return cleaned || `playbook-${Date.now()}`;
  }

  async function persistPlaybooks(next: CiAutoFixPlaybook[], message: string) {
    saving = true;
    error = null;
    notice = null;
    try {
      playbooks = await saveCiPlaybooks(next);
      notice = message;
    } catch (err) {
      error = formatError(err);
    } finally {
      saving = false;
    }
  }

  async function handleToggle(index: number, nextEnabled: boolean) {
    const next = playbooks.map((pb, idx) =>
      idx === index ? { ...pb, enabled: nextEnabled } : pb,
    );
    await persistPlaybooks(next, "Playbook updated.");
  }

  async function handleDelete(index: number) {
    const next = playbooks.filter((_, idx) => idx !== index);
    await persistPlaybooks(next, "Playbook removed.");
  }

  async function handleAddPlaybook() {
    const name = draftName.trim();
    if (!name) {
      error = "Playbook name is required.";
      return;
    }
    const baseId = slugify(name);
    const id = playbooks.some((p) => p.id === baseId)
      ? `${baseId}-${playbooks.length + 1}`
      : baseId;
    const rule: CiAutoFixPlaybook = {
      id,
      name,
      enabled: true,
      workflow_pattern: draftWorkflow.trim() || "*",
      check_pattern: draftCheck.trim() || "*",
      branch_prefix: draftBranchPrefix.trim(),
      launcher: draftLauncher.trim() || "claude",
      instruction_template: draftInstruction.trim(),
      max_retries: Math.max(0, Math.min(20, Math.round(draftMaxRetries))),
      cooldown_secs: Math.max(0, Math.min(86_400, Math.round(draftCooldownMins * 60))),
      labels: ["ci-auto-fix"],
    };
    await persistPlaybooks([...playbooks, rule], `Saved playbook "${rule.name}".`);
    if (!error) {
      draftName = "";
      showAddForm = false;
    }
  }

  async function handleConfirmProposal(spec: CiFixLaneLaunchSpec) {
    confirmingTaskId = spec.task_id;
    error = null;
    notice = null;
    try {
      await putTask({
        id: newID(),
        title: spec.task_title,
        description: spec.prompt,
        kind: "bug",
        status: "ready",
        priority: 1,
        labels: spec.labels,
        acceptance_criteria: spec.acceptance_criteria,
        position: Date.now(),
      });
      await dismissCiPlaybookProposal(spec.task_id);
      proposals = proposals.filter((p) => p.task_id !== spec.task_id);
      notice = `Confirmed and created local fix task for ${spec.branch}. No remote push or merge was performed.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      confirmingTaskId = null;
    }
  }

  async function handleDismissProposal(taskId: string) {
    error = null;
    try {
      await dismissCiPlaybookProposal(taskId);
      proposals = proposals.filter((p) => p.task_id !== taskId);
    } catch (err) {
      error = formatError(err);
    }
  }

  function formatCooldown(secs: number): string {
    if (secs >= 60 && secs % 60 === 0) return `${secs / 60}m cooldown`;
    return `${secs}s cooldown`;
  }
</script>

<div class="flex flex-col gap-3" data-testid="ci-playbooks-settings">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div>
      <h4 class="gp-label">CI Auto-Fix Playbooks</h4>
      <p class="text-micro text-textMuted">
        Declarative remediation rules for settled CI failures. Framed untrusted logs require explicit confirmation before creating a fix task.
      </p>
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading}
        onclick={() => void loadAll()}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Refresh</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        onclick={() => (showAddForm = !showAddForm)}
        data-testid="ci-playbook-add-btn"
      >
        <Plus size={11} />
        <span>Add playbook</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {:else if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  {#if showAddForm}
    <div class="gp-card p-3 bg-background/40 flex flex-col gap-2.5" data-testid="ci-playbook-form">
      <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Rule name</span>
          <input
            type="text"
            class="gp-field"
            placeholder="Rust clippy failure"
            bind:value={draftName}
            data-testid="ci-playbook-name-input"
          />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Launcher profile</span>
          <input
            type="text"
            class="gp-field font-mono"
            placeholder="claude"
            bind:value={draftLauncher}
          />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Workflow pattern</span>
          <input
            type="text"
            class="gp-field font-mono"
            placeholder="* or CI"
            bind:value={draftWorkflow}
          />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Check pattern</span>
          <input
            type="text"
            class="gp-field font-mono"
            placeholder="*clippy*"
            bind:value={draftCheck}
          />
        </label>
        <label class="flex flex-col gap-1">
          <span class="text-micro text-textMuted">Branch prefix</span>
          <input
            type="text"
            class="gp-field font-mono"
            placeholder="gitpulse/"
            bind:value={draftBranchPrefix}
          />
        </label>
        <div class="grid grid-cols-2 gap-2">
          <label class="flex flex-col gap-1">
            <span class="text-micro text-textMuted">Max retries</span>
            <input
              type="number"
              min="0"
              max="20"
              class="gp-field font-mono tabular-nums"
              bind:value={draftMaxRetries}
            />
          </label>
          <label class="flex flex-col gap-1">
            <span class="text-micro text-textMuted">Cooldown (min)</span>
            <input
              type="number"
              min="0"
              max="1440"
              class="gp-field font-mono tabular-nums"
              bind:value={draftCooldownMins}
            />
          </label>
        </div>
      </div>
      <label class="flex flex-col gap-1">
        <span class="text-micro text-textMuted">Instruction template</span>
        <textarea
          rows="2"
          class="gp-field gp-field-multi"
          bind:value={draftInstruction}
        ></textarea>
      </label>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={() => (showAddForm = false)}
        >
          Cancel
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={saving}
          onclick={() => void handleAddPlaybook()}
          data-testid="ci-playbook-save-btn"
        >
          {saving ? "Saving…" : "Save playbook"}
        </button>
      </div>
    </div>
  {/if}

  {#if playbooks.length === 0}
    <p class="text-meta text-textMuted">
      No CI auto-fix playbooks configured yet. Add a rule to evaluate settled failures with strict retry limits and cooldowns.
    </p>
  {:else}
    <ul class="flex flex-col gap-2">
      {#each playbooks as pb, idx (pb.id)}
        <li class="gp-card p-3 bg-background/40 flex items-center justify-between gap-3" data-testid="ci-playbook-row">
          <div class="min-w-0 flex-1">
            <div class="text-xs font-medium text-textPrimary truncate">{pb.name}</div>
            <div class="text-micro font-mono text-textMuted tabular-nums mt-0.5 truncate">
              Max {pb.max_retries} {pb.max_retries === 1 ? "retry" : "retries"} · {formatCooldown(pb.cooldown_secs)} · {pb.workflow_pattern || "*"} / {pb.check_pattern || "*"}
            </div>
          </div>
          <div class="flex items-center gap-2 shrink-0">
            <SettingToggle
              label=""
              ariaLabel={`Enable playbook ${pb.name}`}
              checked={pb.enabled}
              disabled={saving}
              onchange={(next) => void handleToggle(idx, next)}
            />
            <button
              type="button"
              class="gp-icon-btn"
              aria-label={`Delete playbook ${pb.name}`}
              disabled={saving}
              onclick={() => void handleDelete(idx)}
            >
              <Trash2 size={12} />
            </button>
          </div>
        </li>
      {/each}
    </ul>
  {/if}

  {#if proposals.length > 0}
    <div class="flex flex-col gap-2 pt-1">
      <div class="flex items-center gap-1.5 text-xs font-semibold text-textPrimary">
        <ShieldAlert size={13} class="text-warn" />
        <span>Pending CI Fix Proposals ({proposals.length})</span>
      </div>
      {#each proposals as spec (spec.task_id)}
        <div class="gp-card p-3 bg-background/40 flex flex-col gap-2" data-testid="ci-playbook-proposal">
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="min-w-0">
              <div class="text-xs font-medium text-textPrimary truncate">{spec.task_title}</div>
              <div class="text-micro font-mono text-textMuted tabular-nums">
                {spec.branch} · run {spec.attempt_number} · {spec.remaining_retries} remaining · launcher: {spec.launcher}
              </div>
            </div>
            <div class="flex items-center gap-1.5 shrink-0">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() =>
                  (expandedProposalId =
                    expandedProposalId === spec.task_id ? null : spec.task_id)}
              >
                {expandedProposalId === spec.task_id ? "Hide log" : "Inspect log"}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => void handleDismissProposal(spec.task_id)}
              >
                Dismiss
              </button>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={confirmingTaskId === spec.task_id}
                onclick={() => void handleConfirmProposal(spec)}
                data-testid="ci-playbook-confirm-btn"
              >
                <Check size={11} />
                <span>
                  {confirmingTaskId === spec.task_id ? "Creating…" : "Confirm & create task"}
                </span>
              </button>
            </div>
          </div>
          {#if expandedProposalId === spec.task_id}
            <pre class="gp-card p-2.5 bg-surface font-mono text-micro text-textMuted overflow-x-auto max-h-48 whitespace-pre-wrap">{spec.snippet.framed_text}</pre>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>
