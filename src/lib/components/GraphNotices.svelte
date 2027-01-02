<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  /**
   * The collapsed strip, in two pieces.
   *
   * The full sentences are long by design (they name the namespaces and the
   * way out), and stacking several of them above the graph would cost more
   * rows than the history they describe. So the strip leads with the first
   * notice and the rest are reachable by expanding.
   *
   * `overflow` is returned separately rather than appended because the lead
   * is rendered in a truncating box: glued on the end, "+1 more" is the first
   * thing the ellipsis eats, and the reader is told there is one notice when
   * there are three.
   */
  export function noticeSummary(notices: readonly string[]): {
    lead: string;
    overflow: string;
  } {
    return {
      lead: notices[0] ?? "",
      overflow: notices.length > 1 ? `+${notices.length - 1} more` : "",
    };
  }
</script>

<script lang="ts">
  import { onDestroy } from "svelte";
  import EyeOff from "@lucide/svelte/icons/eye-off";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import { interfaceStore } from "../stores/interfaceStore";
  import { graphStore } from "../stores/graphStore";
  import { currentRepoPath } from "../stores/repoStore";
  import { invoke } from "../ipc/invoke";
  import {
    createCommitGraphWriteFlow,
    type CommitGraphWriteStep,
  } from "../health/commitGraphWrite";

  /**
   * Completeness disclosures for a healthy graph load: history outside the
   * walked ref scope, a capped label set, or provisional date ordering while
   * topological order loads on a repository without a fresh commit-graph file.
   *
   * These used to have no renderer at all. `graphStore` carried them in
   * `state.warnings`, nothing read that field, and the only surface they ever
   * reached was the diagnostics ring — the app's crash log. A true statement
   * about the repository ("36 commits live in refs/cmux and this scope does
   * not draw them") therefore arrived looking like a malfunction, once per
   * repository per launch, and the remedy it names lives in Settings where
   * the log cannot link to it.
   *
   * Faults still go to diagnostics; see `GraphNotes` in the backend for the
   * rule that decides which list an entry belongs in.
   */
  let { notices }: { notices: readonly string[] } = $props();

  let expanded = $state(false);
  const summary = $derived(noticeSummary(notices));
  const many = $derived(notices.length > 1);
  const hasBoundedRefCapNotice = $derived(
    notices.some((n) => n.includes("ref cap") || n.includes("capped to")),
  );
  const commitGraphState = $derived($graphStore.commitGraphState);
  const offersWriteFromNotice = $derived(
    (commitGraphState === "missing" || commitGraphState === "stale") &&
      !!$currentRepoPath &&
      notices.some((n) => n.includes("commit-graph") || n.includes("date-ordered")),
  );

  const writeFlow = createCommitGraphWriteFlow({
    repoPath: () => $currentRepoPath ?? "",
    invoke,
    onWritten: (outcome) => {
      if (!outcome.cancelled && $currentRepoPath) {
        void graphStore.loadGraph($currentRepoPath, "", null, {
          withoutToken: true,
          withoutProvisional: true,
        });
      }
    },
  });
  let writeStep = $state<CommitGraphWriteStep>({ phase: "idle" });
  const unsubscribeWrite = writeFlow.subscribe((next) => {
    writeStep = next;
  });
  onDestroy(unsubscribeWrite);
</script>

{#if notices.length > 0}
  <div
    class="shrink-0 px-3 py-1 text-meta text-textMuted"
    data-testid="graph-notices"
  >
    <div class="flex items-center gap-1.5">
      <EyeOff size={11} class="shrink-0 opacity-70" />
      {#if many}
        <button
          class="gp-icon-btn shrink-0" data-size="sm"
          aria-expanded={expanded}
          aria-label={expanded ? "Collapse notices" : "Expand notices"}
          onclick={() => (expanded = !expanded)}
        >
          {#if expanded}
            <ChevronDown size={11} />
          {:else}
            <ChevronRight size={11} />
          {/if}
        </button>
      {/if}
      <span class="min-w-0 flex-1 truncate" title={notices.join("\n\n")}>
        {expanded ? "Not drawn in this graph:" : summary.lead}
      </span>
      {#if !expanded && summary.overflow}
        <span class="shrink-0 opacity-80">{summary.overflow}</span>
      {/if}
      {#if offersWriteFromNotice && (writeStep.phase === "idle" || writeStep.phase === "previewing")}
        <button
          type="button"
          class="gp-btn shrink-0" data-variant="ghost" data-size="sm"
          data-testid="graph-notice-write-commit-graph"
          disabled={writeStep.phase === "previewing"}
          onclick={() => void writeFlow.open()}
        >
          Write commit-graph…
        </button>
      {/if}
      {#if hasBoundedRefCapNotice && $interfaceStore.graphRefCap !== "unlimited"}
        <button
          class="gp-btn shrink-0" data-variant="ghost" data-size="sm"
          onclick={() => interfaceStore.setGraphRefCap("unlimited")}
        >
          Show all branches
        </button>
      {/if}
      <button
        class="gp-btn shrink-0" data-variant="ghost" data-size="sm"
        onclick={() => window.dispatchEvent(new CustomEvent("gitpulse:settings"))}
      >
        Settings
      </button>
    </div>
    {#if expanded}
      <ul class="mt-1 space-y-0.5 pl-[26px]">
        {#each notices as notice, i (`${i}:${notice}`)}
          <li class="wrap-break-word">{notice}</li>
        {/each}
      </ul>
    {/if}
    {#if writeStep.phase === "confirming"}
      <div
        class="gp-card mt-1.5 space-y-1.5 p-2.5"
        data-testid="graph-notice-commit-graph-confirm"
      >
        <p class="text-meta text-textMuted">
          This runs the command below. It writes derived data under the repository's
          <code class="font-mono">objects/info</code> and changes no git config.
        </p>
        <p class="text-meta text-textMuted" data-testid="graph-notice-commit-graph-lasting">
          Lasting effect: the graph keeps changed-path filters. Git's documentation says that once
          <code class="font-mono">--changed-paths</code> is given, "future commit-graph writes will
          automatically assume that this option was intended", so later writes, including git's own
          maintenance, keep the filters until someone runs
          <code class="font-mono">git commit-graph write --no-changed-paths</code>.
        </p>
        <code
          class="block select-all font-mono text-meta text-textPrimary"
          data-testid="graph-notice-commit-graph-argv">{writeStep.plan.argv.join(" ")}</code
        >
        <p class="text-meta text-textMuted">
          Writes under
          <code class="font-mono text-textPrimary">{writeStep.plan.common_dir}</code>
          (shared by every worktree of this repository). Stops after {writeStep.plan.timeout_secs} s.
        </p>
        <div class="flex gap-2">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="graph-notice-commit-graph-confirm-btn"
            onclick={() => void writeFlow.confirm()}
          >
            Write commit-graph
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="graph-notice-commit-graph-cancel-btn"
            onclick={() => void writeFlow.cancel()}
          >
            Cancel
          </button>
        </div>
      </div>
    {:else if writeStep.phase === "running"}
      <div class="mt-1.5 flex items-center gap-2 pl-[26px]" role="status">
        <span>{writeStep.cancelling ? "Stopping…" : "Writing the commit-graph…"}</span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={writeStep.cancelling}
          onclick={() => void writeFlow.cancel()}
        >
          Stop
        </button>
      </div>
    {:else if writeStep.phase === "done"}
      <div class="mt-1.5 flex items-center gap-2 pl-[26px]" role="status">
        <span>
          {#if writeStep.outcome.cancelled}
            Stopped. Nothing was written.
          {:else}
            Commit-graph written in {writeStep.outcome.elapsed_ms} ms.
          {/if}
        </span>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => writeFlow.dismiss()}>
          Dismiss
        </button>
      </div>
    {:else if writeStep.phase === "failed"}
      <div class="gp-notice mt-1.5" data-tone="danger" role="alert">
        <span class="min-w-0 flex-1 text-meta">{writeStep.message}</span>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => writeFlow.dismiss()}>
          Dismiss
        </button>
      </div>
    {/if}
  </div>
{/if}
