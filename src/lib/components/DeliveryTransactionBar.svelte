<script lang="ts">
  import { Check, CircleAlert, Play, RefreshCw, ShieldCheck } from "@lucide/svelte";
  import {
    formatAdapterLabel,
    type DeliveryStepStatus,
    type DeliveryTransaction,
  } from "../forge/delivery";

  interface Props {
    transaction: DeliveryTransaction | null;
    loading?: boolean;
    applying?: boolean;
    error?: string | null;
    notice?: string | null;
    onRefresh?: () => void;
    onResume?: () => void;
  }

  let {
    transaction,
    loading = false,
    applying = false,
    error = null,
    notice = null,
    onRefresh,
    onResume,
  }: Props = $props();

  const completedSteps = $derived(
    transaction ? transaction.steps.filter((s) => s.status === "completed").length : 0,
  );
  const pausedStep = $derived(
    transaction
      ? transaction.steps.find((s) => s.status === "paused" || s.status === "failed") ?? null
      : null,
  );
  const allComplete = $derived(
    transaction != null &&
      transaction.steps.length > 0 &&
      transaction.steps.every((s) => s.status === "completed"),
  );

  function stepTone(status: DeliveryStepStatus): string {
    switch (status) {
      case "completed":
        return "ok";
      case "in_progress":
      case "ready":
        return "accent";
      case "paused":
        return "warn";
      case "failed":
        return "danger";
      default:
        return "muted";
    }
  }

  function stepBadgeLabel(status: DeliveryStepStatus): string {
    switch (status) {
      case "completed":
        return "Done";
      case "in_progress":
        return "Active";
      case "ready":
        return "Ready";
      case "paused":
        return "Paused";
      case "failed":
        return "Failed";
      default:
        return "Pending";
    }
  }
</script>

<section class="gp-card p-3 space-y-2.5" data-testid="delivery-transaction-bar">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="min-w-0">
      <div class="flex items-center gap-2 flex-wrap">
        <span class="text-xs font-semibold text-textPrimary flex items-center gap-1.5">
          <ShieldCheck size={13} class="text-accent shrink-0" />
          <span>Local Delivery Transaction</span>
        </span>
        {#if transaction}
          <span class="gp-chip font-mono" data-tone="accent" data-testid="delivery-adapter-badge">
            {transaction.adapter_label || formatAdapterLabel(transaction.adapter_kind)}
          </span>
          <span
            class="gp-chip font-mono"
            data-tone={allComplete ? "ok" : pausedStep ? "warn" : "muted"}
            data-testid="delivery-status-badge"
          >
            {allComplete
              ? "Verified & Landed"
              : pausedStep
                ? `Paused · Step ${pausedStep.step_number}`
                : `${completedSteps}/${transaction.steps.length} steps`}
          </span>
        {/if}
      </div>
      {#if transaction}
        <p class="text-micro text-textMuted font-mono mt-0.5 truncate">
          {transaction.remote} → {transaction.target_branch}
          · {transaction.branches.length} branch{transaction.branches.length === 1 ? "" : "es"}
          · {transaction.verdict_cache.verified_trees.length} verified tree{transaction.verdict_cache.verified_trees.length === 1 ? "" : "s"}
          {#if transaction.refs_synced}
            · refs reconciled
          {/if}
        </p>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 shrink-0">
      {#if onRefresh}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={loading || applying}
          onclick={onRefresh}
          data-testid="delivery-refresh-btn"
        >
          <RefreshCw size={12} class={loading ? "animate-spin" : ""} />
          <span>Refresh</span>
        </button>
      {/if}
      {#if onResume && transaction}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          disabled={applying || loading || allComplete}
          onclick={onResume}
          data-testid="delivery-resume-btn"
        >
          <Play size={12} />
          <span>{applying ? "Resuming…" : "Resume transaction"}</span>
        </button>
      {/if}
    </div>
  </div>

  {#if transaction && transaction.steps.length > 0}
    <ol class="grid grid-cols-1 sm:grid-cols-5 gap-1.5" data-testid="delivery-steps-list">
      {#each transaction.steps as step (step.key)}
        <li
          class="rounded-lg bg-background px-2.5 py-2 border border-edge-soft flex flex-col gap-1 min-w-0"
          data-step-key={step.key}
          data-step-status={step.status}
        >
          <div class="flex items-center justify-between gap-1">
            <span class="font-mono text-micro text-textMuted">Step {step.step_number}</span>
            <span class="gp-chip font-mono" data-tone={stepTone(step.status)}>
              {#if step.status === "completed"}
                <Check size={9} />
              {:else if step.status === "paused" || step.status === "failed"}
                <CircleAlert size={9} />
              {/if}
              <span>{stepBadgeLabel(step.status)}</span>
            </span>
          </div>
          <div class="text-meta font-medium text-textPrimary truncate" title={step.label}>
            {step.label}
          </div>
          {#if step.detail}
            <div class="text-micro text-textMuted truncate" title={step.detail}>
              {step.detail}
            </div>
          {/if}
        </li>
      {/each}
    </ol>
  {/if}

  {#if notice}
    <div class="gp-notice text-meta" data-tone="info" role="status" data-testid="delivery-notice">
      {notice}
    </div>
  {/if}
  {#if error}
    <div class="gp-notice text-meta" data-tone="danger" role="alert" data-testid="delivery-error">
      {error}
    </div>
  {/if}
</section>
