<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  import { shortHash } from "../../format";
  import {
    derivePrCompletionPlan,
    PR_COMPLETION_ACTION_LABELS,
    type PrCompletionActionKind,
  } from "../../github/prCompletion";
  import type { PrLifecycleAction, PrMergeMethod, PullRequestDetail } from "../../github/types";

  let {
    detail,
    busy = false,
    locked = false,
    mergeMethod = $bindable<PrMergeMethod>("squash"),
    deleteBranch = $bindable(false),
    onMerge,
    onLifecycle,
  }: {
    detail: PullRequestDetail;
    busy?: boolean;
    locked?: boolean;
    mergeMethod?: PrMergeMethod;
    deleteBranch?: boolean;
    onMerge: () => void;
    onLifecycle: (action: PrLifecycleAction) => void;
  } = $props();

  const plan = $derived(derivePrCompletionPlan(detail));
  const open = $derived(detail.state.trim().toUpperCase() === "OPEN");
  const disabled = $derived(busy || locked);

  function trigger(kind: PrCompletionActionKind) {
    if (disabled) return;
    switch (kind) {
      case "merge":
        onMerge();
        return;
      case "ready":
        onLifecycle({ kind: "ready", number: detail.number });
        return;
      case "convert_to_draft":
        onLifecycle({ kind: "convert_to_draft", number: detail.number });
        return;
      case "update_branch":
        onLifecycle({ kind: "update_branch", number: detail.number });
        return;
      case "enable_auto_merge":
        onLifecycle({
          kind: "enable_auto_merge",
          number: detail.number,
          method: mergeMethod,
          delete_branch: deleteBranch,
          head_oid: detail.head_oid,
        });
        return;
      case "disable_auto_merge":
        onLifecycle({ kind: "disable_auto_merge", number: detail.number });
        return;
      case "close":
        onLifecycle({ kind: "close", number: detail.number, delete_branch: deleteBranch });
        return;
      case "reopen":
        onLifecycle({ kind: "reopen", number: detail.number });
        return;
    }
  }

  function actionTooltip(kind: PrCompletionActionKind): string | undefined {
    if (kind === "merge") {
      return detail.is_draft
        ? "A draft cannot be merged"
        : `Merge, pinned to ${shortHash(detail.head_oid)}`;
    }
    if (kind === "enable_auto_merge") {
      return `Enable auto-merge, pinned to ${shortHash(detail.head_oid)}`;
    }
    return undefined;
  }

  function primaryVariant(kind: PrCompletionActionKind): "primary" | "danger" {
    return kind === "merge" ? "danger" : "primary";
  }
</script>

<div
  class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-2"
  data-testid="pr-completion-bar"
  data-completion-stage={plan.stage}
>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="min-w-0 flex flex-wrap items-center gap-2">
      <span class="gp-chip" data-tone={plan.tone} data-testid="pr-completion-status">{plan.statusLabel}</span>
      <span class="text-meta text-textMuted">{plan.summary}</span>
    </div>
    {#if plan.primaryAction}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant={primaryVariant(plan.primaryAction)}
        data-size="sm"
        data-testid="pr-completion-primary"
        data-action={plan.primaryAction}
        disabled={disabled}
        title={actionTooltip(plan.primaryAction)}
        onclick={() => plan.primaryAction && trigger(plan.primaryAction)}
      >{PR_COMPLETION_ACTION_LABELS[plan.primaryAction]}</button>
    {/if}
  </div>

  {#if open}
    <div class="flex flex-wrap items-center gap-2 pt-1 border-t border-edge/60">
      <label class="flex items-center gap-1.5 text-meta text-textMuted">
        Merge as
        <select
          class="gp-select"
          bind:value={mergeMethod}
          disabled={disabled}
          aria-label="Merge method for #{detail.number}"
        >
          <option value="squash">squash</option>
          <option value="merge">merge commit</option>
          <option value="rebase">rebase</option>
        </select>
      </label>
      <label class="flex items-center gap-1.5 text-meta text-textMuted">
        <Checkbox
          ariaLabel="Delete branch"
          checked={deleteBranch}
          disabled={disabled}
          onchange={(next) => (deleteBranch = next)}
        />
        delete branch
      </label>
      {#if plan.primaryAction !== "merge"}
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          disabled={disabled || detail.is_draft}
          title={actionTooltip("merge")}
          onclick={onMerge}
        >Merge…</button>
      {/if}
    </div>
  {/if}

  {#if plan.secondaryActions.length > 0}
    <div class="flex flex-wrap items-center gap-1.5 pt-1 border-t border-edge/60" data-testid="pr-completion-secondary">
      {#each plan.secondaryActions as actionKind (actionKind)}
        <button
          type="button"
          class="gp-btn"
          data-variant={actionKind === "close" ? "ghost" : undefined}
          data-size="sm"
          data-action={actionKind}
          disabled={disabled}
          title={actionTooltip(actionKind)}
          onclick={() => trigger(actionKind)}
        >{PR_COMPLETION_ACTION_LABELS[actionKind]}</button>
      {/each}
    </div>
  {/if}
</div>
