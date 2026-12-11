<script lang="ts">
  import { fade, scale } from "svelte/transition";
  import { guardedDismiss } from "./modalGuard";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import {
    describeHeldReason,
    outcomeHasTeardownNotice,
    summarizeBatchResult,
  } from "../worktrees/reviewQueue";
  import type {
    WorktreeMergeBatchOutcome,
    WorktreeMergeBatchResult,
  } from "../workbench/attemptWorktree";
  import {
    AlertTriangle,
    Check,
    CheckCircle2,
    Copy,
    ExternalLink,
    GitMerge,
    Layers,
    X,
    XCircle,
  } from "@lucide/svelte";

  let {
    isOpen = false,
    result = null,
    onClose,
    onOpenWorktree,
  }: {
    isOpen?: boolean;
    result?: WorktreeMergeBatchResult | null;
    onClose?: () => void;
    onOpenWorktree?: (path: string) => void;
  } = $props();

  let copiedKey = $state<string | null>(null);
  let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

  const summary = $derived(result ? summarizeBatchResult(result) : null);

  const allConflictPaths = $derived.by(() => {
    if (!result) return [] as string[];
    const seen = new Set<string>();
    for (const out of result.outcomes) {
      for (const path of out.conflict_paths) seen.add(path);
    }
    return [...seen];
  });

  function requestClose() {
    guardedDismiss(false, onClose);
  }

  function shortOid(oid: string | null | undefined): string | null {
    if (!oid) return null;
    return oid.slice(0, 7);
  }

  function statusBadge(out: WorktreeMergeBatchOutcome): {
    label: string;
    tone: "ok" | "warn" | "danger";
  } {
    if (out.ok) {
      if (outcomeHasTeardownNotice(out)) {
        return {
          label: out.already_landed ? "Already landed (with notices)" : "Landed (with notices)",
          tone: "warn",
        };
      }
      return {
        label: out.already_landed ? "Already landed" : "Landed",
        tone: "ok",
      };
    }
    if (out.error_code === "conflict") {
      return { label: "Conflict", tone: "danger" };
    }
    if (out.held_reason || out.error_code === "held") {
      return { label: "Held", tone: "warn" };
    }
    return { label: out.error_code ?? "Failed", tone: "danger" };
  }

  async function copyConflicts(paths: readonly string[], key: string) {
    if (paths.length === 0) return;
    const ok = await copyText(paths.join("\n"));
    if (ok) {
      copiedKey = key;
      if (copyResetTimer !== null) clearTimeout(copyResetTimer);
      copyResetTimer = setTimeout(() => {
        copyResetTimer = null;
        if (copiedKey === key) copiedKey = null;
      }, 2000);
      toastStore.success(`Copied ${paths.length} conflict path${paths.length === 1 ? "" : "s"}.`);
    } else {
      toastStore.error("Couldn't copy conflict paths to clipboard.");
    }
  }

  function openLaneWorktree(path: string) {
    onOpenWorktree?.(path);
    onClose?.();
  }

  $effect(() => {
    return () => {
      if (copyResetTimer !== null) clearTimeout(copyResetTimer);
    };
  });
</script>

{#if isOpen && result}
  <div
    role="dialog"
    aria-modal="true"
    aria-labelledby="land-report-modal-title"
    tabindex="-1"
    data-testid="worktree-land-report-modal"
    onclick={(e) => e.target === e.currentTarget && requestClose()}
    onkeydown={(e) => e.key === "Escape" && requestClose()}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim bg-black/45 flex items-center justify-center p-4 gp-gpu"
    style="z-index: {LAYERS.MODAL}"
  >
    <div
      use:trapFocus
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      class="w-full max-w-4xl max-h-[85vh] gp-card shadow-float rounded-2xl overflow-hidden flex flex-col font-sans text-xs gp-gpu"
    >
      <div class="px-5 py-4 gp-section-edge flex items-start justify-between gap-3 shrink-0">
        <div class="min-w-0 space-y-1">
          <h2 id="land-report-modal-title" class="flex items-center gap-2 text-sm font-semibold text-textPrimary">
            <Layers size={16} class="text-accent shrink-0" />
            <span>Land Queue report</span>
            <span class="gp-chip font-mono" data-tone="accent" data-kind="count">
              <GitMerge size={10} />
              <span>{result.target_branch}</span>
            </span>
          </h2>
          <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted">
            {#if summary}
              <span class="gp-chip" data-tone="ok" data-kind="count">{summary.landed} landed</span>
              {#if summary.failed > 0}
                <span class="gp-chip" data-tone="danger" data-kind="count">{summary.failed} held/failed</span>
              {/if}
              {#if summary.noticeCount > 0}
                <span class="gp-chip" data-tone="warn" data-kind="count">
                  {summary.noticeCount} teardown notice{summary.noticeCount === 1 ? "" : "s"}
                </span>
              {/if}
            {/if}
            {#if result.before_oid || result.after_oid}
              <span class="font-mono">
                {shortOid(result.before_oid) ?? "—"} → {shortOid(result.after_oid) ?? "—"}
              </span>
            {/if}
          </div>
        </div>
        <button
          type="button"
          onclick={requestClose}
          aria-label="Close Land Queue report"
          class="gp-icon-btn shrink-0"
          data-size="sm"
        >
          <X size={14} />
        </button>
      </div>

      <div class="flex-1 min-h-0 overflow-y-auto p-4">
        {#if result.outcomes.length === 0}
          <p class="text-meta text-textMuted py-6 text-center">No worktrees were included in this batch.</p>
        {:else}
          <div class="overflow-x-auto">
            <table class="w-full border-separate border-spacing-y-1.5 text-left" data-testid="worktree-land-report-table">
              <thead>
                <tr class="gp-label text-textMuted">
                  <th class="py-1.5 pr-3 font-medium">Worktree</th>
                  <th class="py-1.5 px-3 font-medium">Status</th>
                  <th class="py-1.5 px-3 font-medium">Conflicts, errors &amp; teardown</th>
                  <th class="py-1.5 pl-3 font-medium text-right">Actions</th>
                </tr>
              </thead>
              <tbody class="align-top">
                {#each result.outcomes as out, idx (`${out.branch}:${out.worktree_path ?? idx}`)}
                  {@const badge = statusBadge(out)}
                  {@const copyKey = `${out.branch}:${idx}`}
                  <tr data-testid="land-report-row" class="bg-surface/45">
                    <td class="py-3 pr-3 min-w-[180px] max-w-[240px]">
                      <div class="font-mono font-medium text-textPrimary break-words">{out.branch}</div>
                      {#if out.worktree_path}
                        <div class="mt-0.5 font-mono text-micro text-textMuted break-all">
                          {out.worktree_path}
                        </div>
                      {/if}
                      {#if out.source_oid || out.landed_oid || out.before_oid || out.batch_tip}
                        <div class="mt-1 flex flex-wrap gap-x-2 gap-y-0.5 font-mono text-micro text-textMuted">
                          {#if out.source_oid}
                            <span title="Source commit {out.source_oid}">src {shortOid(out.source_oid)}</span>
                          {/if}
                          {#if out.landed_oid}
                            <span title="Landed commit {out.landed_oid}">landed {shortOid(out.landed_oid)}</span>
                          {/if}
                          {#if out.before_oid}
                            <span title="Target before {out.before_oid}">before {shortOid(out.before_oid)}</span>
                          {/if}
                          {#if out.batch_tip}
                            <span title="Batch tip {out.batch_tip}">tip {shortOid(out.batch_tip)}</span>
                          {/if}
                        </div>
                      {/if}
                    </td>

                    <td class="py-3 px-3 whitespace-nowrap">
                      <span class="gp-chip inline-flex items-center gap-1" data-tone={badge.tone} data-kind="count">
                        {#if out.ok && badge.tone === "ok"}
                          <CheckCircle2 size={10} />
                        {:else if badge.tone === "warn"}
                          <AlertTriangle size={10} />
                        {:else}
                          <XCircle size={10} />
                        {/if}
                        <span>{badge.label}</span>
                      </span>
                      <div class="mt-1.5 flex flex-col gap-0.5 text-micro text-textMuted">
                        <span>Worktree: {out.worktree_removed ? "removed" : "kept"}</span>
                        <span>Branch: {out.branch_deleted ? "deleted" : "kept"}</span>
                        {#if out.checkout_advanced}
                          <span>Checkout: advanced</span>
                        {/if}
                      </div>
                    </td>

                    <td class="py-3 px-3 space-y-2 min-w-[280px]">
                      {#if out.error}
                        <div class="rounded-xl bg-danger/10 border border-danger/35 px-2.5 py-1.5 text-danger whitespace-pre-wrap break-words">
                          {#if out.error_code}
                            <span class="font-mono font-semibold mr-1">[{out.error_code}]</span>
                          {/if}
                          <span>{out.error}</span>
                        </div>
                      {/if}

                      {#if out.held_reason}
                        <div class="rounded-xl bg-warn/10 border border-warn/35 px-2.5 py-1.5 text-warn" data-testid="land-report-held-reason">
                          <div class="font-semibold">
                            Held (<span class="font-mono">{out.held_reason}</span>)
                          </div>
                          <p class="mt-0.5 text-textPrimary">{describeHeldReason(out.held_reason)}</p>
                        </div>
                      {/if}

                      {#if out.conflict_paths.length > 0}
                        <div class="rounded-xl bg-surface border border-edgeSoft p-2" data-testid="land-report-conflicts">
                          <div class="text-micro font-medium text-danger mb-1">
                            {out.conflict_paths.length} conflicted file{out.conflict_paths.length === 1 ? "" : "s"}
                          </div>
                          <ul class="max-h-48 overflow-y-auto space-y-0.5 font-mono text-micro text-textPrimary">
                            {#each out.conflict_paths as filePath (filePath)}
                              <li class="break-all select-text">{filePath}</li>
                            {/each}
                          </ul>
                        </div>
                      {/if}

                      {#if out.removal_error}
                        <div class="rounded-xl bg-warn/10 border border-warn/35 px-2.5 py-1.5 text-micro">
                          <span class="font-semibold text-warn">Worktree removal warning:</span>
                          <span class="text-textPrimary break-words"> {out.removal_error}</span>
                        </div>
                      {/if}

                      {#if out.branch_error}
                        <div class="rounded-xl bg-warn/10 border border-warn/35 px-2.5 py-1.5 text-micro">
                          <span class="font-semibold text-warn">Branch cleanup warning:</span>
                          <span class="text-textPrimary break-words"> {out.branch_error}</span>
                        </div>
                      {/if}

                      {#if out.checkout_note}
                        <div class="rounded-xl bg-warn/10 border border-warn/35 px-2.5 py-1.5 text-micro">
                          <span class="font-semibold text-warn">Checkout note:</span>
                          <span class="text-textPrimary break-words"> {out.checkout_note}</span>
                        </div>
                      {/if}

                      {#if out.would_refuse}
                        <div class="rounded-xl bg-warn/10 border border-warn/35 px-2.5 py-1.5 text-micro">
                          <span class="font-semibold text-warn">Verification warning:</span>
                          <span class="text-textPrimary break-words"> {out.would_refuse}</span>
                        </div>
                      {/if}

                      {#if out.green_ref_note}
                        <div class="rounded-xl bg-surface border border-edgeSoft px-2.5 py-1.5 text-micro text-textMuted">
                          <span class="font-medium text-textPrimary">Green ref:</span>
                          <span class="break-words"> {out.green_ref_note}</span>
                        </div>
                      {/if}

                      {#if !out.error && !out.held_reason && out.conflict_paths.length === 0 && !out.removal_error && !out.branch_error && !out.checkout_note && !out.would_refuse && !out.green_ref_note}
                        <span class="text-micro text-textMuted">No warnings or conflicts.</span>
                      {/if}
                    </td>

                    <td class="py-3 pl-3 text-right whitespace-nowrap">
                      <div class="flex flex-col items-end gap-1.5">
                        {#if out.worktree_path && !out.worktree_removed}
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1"
                            data-size="sm"
                            data-testid="land-report-open-worktree"
                            onclick={() => openLaneWorktree(out.worktree_path!)}
                          >
                            <ExternalLink size={11} />
                            <span>Open Worktree</span>
                          </button>
                        {/if}
                        {#if out.conflict_paths.length > 0}
                          <button
                            type="button"
                            class="gp-btn inline-flex items-center gap-1"
                            data-size="sm"
                            data-variant="ghost"
                            data-testid="land-report-copy-conflicts"
                            onclick={() => void copyConflicts(out.conflict_paths, copyKey)}
                          >
                            {#if copiedKey === copyKey}
                              <Check size={11} class="text-ok" />
                              <span>Copied</span>
                            {:else}
                              <Copy size={11} />
                              <span>Copy Conflict Paths</span>
                            {/if}
                          </button>
                        {/if}
                      </div>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}
      </div>

      <div class="px-5 py-3 gp-section-edge bg-surfaceHover/30 flex items-center justify-between gap-2 shrink-0">
        <div>
          {#if allConflictPaths.length > 0}
            <button
              type="button"
              class="gp-btn inline-flex items-center gap-1.5"
              data-size="sm"
              data-variant="ghost"
              onclick={() => void copyConflicts(allConflictPaths, "__all__")}
            >
              {#if copiedKey === "__all__"}
                <Check size={12} class="text-ok" />
                <span>Copied all conflict paths</span>
              {:else}
                <Copy size={12} />
                <span>Copy all {allConflictPaths.length} conflict path{allConflictPaths.length === 1 ? "" : "s"}</span>
              {/if}
            </button>
          {/if}
        </div>
        <button type="button" onclick={requestClose} class="gp-btn" data-variant="primary" data-size="sm">
          Close
        </button>
      </div>
    </div>
  </div>
{/if}
