<script lang="ts">
  import { FileDiff, GitMerge } from "@lucide/svelte";
  import { MERGE_MODES, type MergeMode } from "../../branches/mergeSelection";
  import {
    landRunnerQuarantine,
    truncationNotice,
    type SnapshotReview,
  } from "../../runners/client";
  import { harnessStore } from "../../stores/harnessStore";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let {
    review,
    sessionId = null,
    onLanded,
    onError,
  }: {
    review: SnapshotReview;
    sessionId?: string | null;
    onLanded?: (result: { mode: MergeMode; output: string }) => void;
    onError?: (message: string) => void;
  } = $props();

  let landMode = $state<MergeMode>("default");
  let landing = $state(false);
  let localError = $state<string | null>(null);
  let localNotice = $state<string | null>(null);

  const partial = $derived(truncationNotice(review));

  function openFullDiff() {
    interfaceStore.setGlobalSurface("repository");
    void repoStore.selectCompareDiff(review.merge_base, review.manifest.tip_oid);
  }

  function openFileDiff(path: string) {
    interfaceStore.setGlobalSurface("repository");
    void repoStore.selectCompareFileDiff(review.merge_base, review.manifest.tip_oid, path);
  }

  async function handleLand() {
    if (!sessionId) {
      const msg = "Select a brought-back session to land its quarantine ref.";
      localError = msg;
      onError?.(msg);
      return;
    }
    landing = true;
    localError = null;
    localNotice = null;
    try {
      const result = await landRunnerQuarantine(sessionId, review.manifest.tip_oid, landMode);
      harnessStore.recordVerdict(result.policy, $currentRepoPath ?? undefined);
      localNotice = result.output || `Landed ${review.quarantine_ref}.`;
      onLanded?.({ mode: landMode, output: result.output });
    } catch (err) {
      const msg = formatError(err);
      localError = msg;
      onError?.(msg);
    } finally {
      landing = false;
    }
  }
</script>

<div class="gp-card p-3 bg-background/60 flex flex-col gap-2" data-testid="runner-bringback-review">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="text-xs font-medium text-textPrimary">
      Quarantine review: <code class="font-mono">{review.quarantine_ref}</code> ({review.files_total} file(s))
    </div>
    <div class="flex items-center gap-1.5 flex-wrap">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={openFullDiff}
        data-testid="runner-bringback-open-diff"
      >
        <FileDiff size={11} />
        <span>Inspect full diff</span>
      </button>
      <select
        class="gp-select text-micro"
        aria-label="Quarantine land merge mode"
        bind:value={landMode}
        disabled={landing}
        data-testid="runner-land-mode"
      >
        {#each MERGE_MODES as option (option.mode)}
          <option value={option.mode}>{option.label}</option>
        {/each}
      </select>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant="primary"
        onclick={() => void handleLand()}
        disabled={landing || !sessionId}
        data-testid="runner-land-btn"
      >
        <GitMerge size={11} />
        <span>{landing ? "Landing…" : "Land"}</span>
      </button>
    </div>
  </div>
  {#if partial}
    <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="runner-bringback-partial">{partial}</div>
  {/if}
  {#if localError}
    <div class="gp-notice text-meta" data-tone="error" role="alert" data-testid="runner-land-error">{localError}</div>
  {/if}
  {#if localNotice}
    <div class="gp-notice text-meta" data-tone="ok" role="status" data-testid="runner-land-notice">{localNotice}</div>
  {/if}
  <ul class="text-micro font-mono text-textMuted max-h-36 overflow-y-auto space-y-0.5">
    {#each review.files as f (f.path)}
      <li>
        <button
          type="button"
          class="text-left hover:text-textPrimary hover:underline truncate max-w-full cursor-pointer"
          onclick={() => openFileDiff(f.path)}
          data-testid="runner-bringback-file-btn"
        >
          [{f.status}] {f.path}
        </button>
      </li>
    {/each}
  </ul>
</div>
