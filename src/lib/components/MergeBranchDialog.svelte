<script lang="ts">
  import { openConflicts } from "../ui/workConflicts";
  import { onMount, tick, untrack } from "svelte";
  import { AlertTriangle, ArrowRight, Check, Cloud, GitBranch, GitMerge, Search, X } from "@lucide/svelte";
  import { repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { MERGE_MODES, mergeBlockedReason, mergeCandidates, mergeRef, type MergeRequest } from "../branches/mergeSelection";
  import HookRunNotice from "./HookRunNotice.svelte";
  import { trapFocus } from "../ui/focusTrap";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { fade, scale } from "svelte/transition";
  import { backdropFade, backdropFadeOut, cardScale, cardScaleOut } from "../ui/transitions";
  import type { MergeConflicts, ParallelAgentRadarReport } from "../insights/types";
  type MergePreflightModule = typeof import("../insights/mergePreflight");

  let { request, onClose }: { request: MergeRequest; onClose: () => void } = $props();
  let selectedRef = $state(untrack(() => request.sourceRef));
  let mode = $state(untrack(() => request.mode));
  let query = $state("");
  let scope = $state<"all" | "local" | "remote">("all");
  let busy = $state(false);
  let error = $state<string | null>(null);
  let preflightLoading = $state(false);
  let preflightRadar = $state<ParallelAgentRadarReport | null>(null);
  let preflightMergeConflicts = $state<MergeConflicts | null>(null);
  let preflightMod = $state<MergePreflightModule | null>(null);
  let preflightSeq = 0;
  let searchInput: HTMLInputElement | undefined = $state();
  let choicesEl: HTMLDivElement | undefined = $state();
  const MAX_VISIBLE = 100;
  let candidates = $derived(mergeCandidates($repoStore.branches, request.targetBranch));
  let localCount = $derived(candidates.filter(branch => !branch.is_remote).length);
  let remoteCount = $derived(candidates.length - localCount);
  let scopedCandidates = $derived(scope === "all" ? candidates : candidates.filter(branch => branch.is_remote === (scope === "remote")));
  let matches = $derived(query.trim() ? mergeCandidates(scopedCandidates, request.targetBranch, query) : scopedCandidates);
  let visible = $derived(matches.slice(0, MAX_VISIBLE));
  let source = $derived(candidates.find(branch => mergeRef(branch) === selectedRef));
  let selectionHidden = $derived(!!source && !visible.some(branch => mergeRef(branch) === selectedRef));
  let tabStop = $derived(visible.some(branch => mergeRef(branch) === selectedRef) ? selectedRef : visible[0] ? mergeRef(visible[0]) : "");
  let blocked = $derived(mergeBlockedReason($repoStore, request));
  let selectionMissing = $derived(selectedRef !== "" && !source);
  let conflicted = $derived($repoStore.operation.operation?.conflicted_total || $repoStore.conflictedCount);
  let preflight = $derived(
    source && preflightMod
      ? preflightMod.summarizeBranchMergePreflight(
          preflightRadar,
          preflightMergeConflicts,
          source.name,
          request.targetBranch,
          source.commit_oid,
        )
      : null,
  );

  $effect(() => {
    const repoPath = request.repoPath;
    const chosen = source;
    if (!repoPath || !chosen) {
      preflightLoading = false;
      preflightRadar = null;
      preflightMergeConflicts = null;
      return;
    }
    const seq = ++preflightSeq;
    preflightLoading = true;
    void Promise.all([
      import("../insights/client"),
      import("../insights/mergePreflight"),
    ]).then(async ([{ getWorktreeRadar, getMergeConflicts }, mod]) => {
      const [radar, mc] = await Promise.all([
        getWorktreeRadar(repoPath).catch(() => null),
        getMergeConflicts(repoPath).catch(() => null),
      ]);
      if (seq !== preflightSeq) return;
      preflightMod = mod;
      preflightRadar = radar;
      preflightMergeConflicts = mc;
      preflightLoading = false;
    });
  });

  // Child bindings settle after actions; focus only once the input is mounted.
  onMount(() => { searchInput?.focus(); });

  function close() {
    if (!busy) onClose();
  }

  function clearSelection() {
    selectedRef = "";
    error = null;
    searchInput?.focus();
  }

  async function showSelected() {
    if (!source || busy) return;
    // Exact matches rank first, including selections beyond the result cap.
    scope = source.is_remote ? "remote" : "local";
    query = source.name;
    await tick();
    const selected = choicesEl?.querySelector<HTMLButtonElement>('[aria-checked="true"]');
    selected?.focus();
    selected?.scrollIntoView({ block: "nearest" });
  }

  function navigateChoices(event: KeyboardEvent) {
    const buttons = [...(choicesEl?.querySelectorAll<HTMLButtonElement>("button[data-merge-choice]:not(:disabled)") ?? [])];
    if (!buttons.length) return;
    const index = buttons.findIndex(button => button === document.activeElement);
    const next = event.currentTarget === searchInput ? Math.max(0, buttons.findIndex(button => button.dataset.mergeRef === tabStop))
      : event.key === "ArrowDown" || event.key === "ArrowRight" ? (index + 1) % buttons.length
      : event.key === "ArrowUp" || event.key === "ArrowLeft" ? (index <= 0 ? buttons.length - 1 : index - 1)
      : event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1 : -1;
    if (next < 0) return;
    event.preventDefault();
    if (event.currentTarget instanceof HTMLButtonElement) {
      selectedRef = buttons[next].dataset.mergeRef ?? "";
      error = null;
    }
    buttons[next].focus();
  }

  async function submit() {
    // Read fresh state at the click boundary, including the captured destination.
    if (busy || mergeBlockedReason($repoStore, request)) return;
    const chosen = mergeCandidates($repoStore.branches, request.targetBranch).find(branch => mergeRef(branch) === selectedRef);
    if (!chosen) return;
    busy = true;
    error = null;
    try {
      const outcome = await repoStore.mergeBranch(mergeRef(chosen), mode);
      if ($repoStore.currentPath !== request.repoPath) return;
      if (outcome.ok) {
        toastStore.success(mode === "squash"
          ? `Squashed ${chosen.name} into ${request.targetBranch}`
          : `Merged ${chosen.name} into ${request.targetBranch}`);
        onClose();
      } else {
        const failure = describeFailure({ verb: "merge", object: chosen.name }, outcome.error ?? "");
        error = outcome.error
          ? `${failure.headline} ${failure.detail ?? outcome.error}`
          : `${failure.headline} Review the repository and try again.`;
        // Git may have started a conflicted merge even though the command failed.
        await repoStore.refresh(request.repoPath);
      }
    } catch (err) {
      const failure = describeFailure({ verb: "merge", object: chosen.name }, err);
      error = failure.detail ? `${failure.headline} ${failure.detail}` : failure.headline;
    } finally {
      busy = false;
    }
  }
</script>

<div
  use:portal={"body"}
  role="dialog"
  aria-modal="true"
  aria-labelledby="merge-branch-title"
  aria-describedby="merge-branch-description"
  aria-busy={busy}
  tabindex="-1"
  in:fade|global={backdropFade()}
  out:fade|global={backdropFadeOut()}
  class="gp-scrim bg-black/40 flex items-center justify-center p-4 gp-gpu"
  style="z-index: {LAYERS.MODAL}"
  onclick={(event) => event.target === event.currentTarget && close()}
  onkeydown={(event) => { if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); close(); } }}
>
  <div
    use:trapFocus={{ autofocus: false }}
    in:scale|global={cardScale()}
    out:scale|global={cardScaleOut()}
    class="gp-card gp-gpu w-full max-w-lg max-h-[90vh] rounded-2xl shadow-float flex flex-col overflow-hidden text-textPrimary text-xs"
  >
    <div class="p-5 pb-3 flex items-start justify-between gap-3">
      <div>
        <h2 id="merge-branch-title" class="flex items-center gap-2 text-base font-semibold"><GitMerge size={18} class="text-accent" /> Merge branches</h2>
        <p id="merge-branch-description" class="mt-1.5 text-textMuted">Choose a source branch to merge into your checked-out branch.</p>
      </div>
      <button type="button" class="gp-icon-btn shrink-0" data-size="md" aria-label="Close merge dialog" disabled={busy} onclick={close}><X size={16} /></button>
    </div>

    <div class="mx-5 mb-4 p-3 rounded-xl bg-background grid grid-cols-[1fr_auto_1fr] items-center gap-3 max-h-36 overflow-y-auto shrink-0">
      <div class="min-w-0">
        <div class="flex items-center justify-between gap-1 mb-1">
          <p class="gp-label">From</p>
          {#if selectedRef}<button type="button" class="gp-icon-btn" data-size="sm" aria-label="Clear selected branch" title="Clear selected branch" disabled={busy} onclick={clearSelection}><X size={12} /></button>{/if}
        </div>
        <p class="font-mono break-all {source ? 'text-textPrimary' : 'text-textMuted'}">{source?.name ?? (selectionMissing ? "Branch unavailable" : "Choose a branch")}</p>
        {#if source}<p class="text-micro text-textMuted mt-1">{source.is_remote ? "Remote branch" : "Local branch"}</p>{/if}
      </div>
      <ArrowRight size={16} class="text-textMuted" />
      <div class="min-w-0"><p class="gp-label mb-1">Into current</p><p class="font-mono text-accent break-all">{request.targetBranch ?? "No branch checked out"}</p></div>
    </div>

    <div class="px-5 pb-3">
      <label for="merge-branch-search" class="sr-only">Search branches to merge</label>
      <div class="flex items-center gap-2 gp-field">
        <Search size={14} class="text-textMuted shrink-0" />
        <input id="merge-branch-search" bind:this={searchInput} bind:value={query} disabled={busy} placeholder="Search local and remote branches…" class="min-w-0 w-full bg-transparent outline-hidden" onkeydown={(event) => { if (event.key === "ArrowDown") navigateChoices(event); }} />
        {#if query}<button type="button" class="gp-icon-btn" data-size="sm" aria-label="Clear merge search" disabled={busy} onclick={() => { query = ""; searchInput?.focus(); }}><X size={13} /></button>{/if}
      </div>
      <div class="gp-segmented mt-3" role="group" aria-label="Branch origin">
        {#each [{ id: "all", label: "All", count: candidates.length }, { id: "local", label: "Local", count: localCount }, { id: "remote", label: "Remote", count: remoteCount }] as tab (tab.id)}
          <button type="button" aria-label="{tab.label} branches" aria-pressed={scope === tab.id} data-active={scope === tab.id ? "true" : "false"} disabled={busy}
            class="gp-seg-btn"
            onclick={() => { if (tab.id === "all" || tab.id === "local" || tab.id === "remote") scope = tab.id; }}>
            {tab.label} <span class="opacity-70 ml-0.5">{tab.count}</span>
          </button>
        {/each}
      </div>
      <p class="mt-2 text-micro text-textMuted" role="status">{#if matches.length > MAX_VISIBLE}Showing {visible.length} of {matches.length} matches. Refine your search.{:else}{matches.length} {matches.length === 1 ? "branch" : "branches"} available{/if}</p>
      {#if selectionHidden}
        <div class="mt-2 flex items-center justify-between gap-2 text-meta text-textMuted" role="status">
          <span>Your selected source is outside these results.</span>
          <button type="button" class="gp-btn shrink-0" data-variant="ghost" data-size="sm" disabled={busy} onclick={() => void showSelected()}>Show selected</button>
        </div>
      {/if}
    </div>

    <div bind:this={choicesEl} class="min-h-20 max-h-60 overflow-y-auto px-3 pb-2" role="radiogroup" aria-label="Source branches" aria-describedby="merge-choice-help">
      {#each visible as branch (mergeRef(branch))}
        {@const selected = selectedRef === mergeRef(branch)}
        <button type="button" role="radio" data-merge-choice data-merge-ref={mergeRef(branch)} aria-label="Select {branch.is_remote ? 'remote' : 'local'} branch {branch.name}" aria-checked={selected} tabindex={mergeRef(branch) === tabStop ? 0 : -1} disabled={busy}
          class="w-full flex items-center gap-2.5 text-left rounded-lg p-2.5 mb-0.5 focus-visible:outline-2 focus-visible:outline-accent {selected ? 'bg-accent/10 ring-1 ring-inset ring-accent/40' : 'hover:bg-surfaceHover'}"
          onclick={() => { selectedRef = mergeRef(branch); error = null; }} onkeydown={navigateChoices}>
          {#if branch.is_remote}<Cloud size={15} class="text-textMuted shrink-0" />{:else}<GitBranch size={15} class="text-textMuted shrink-0" />{/if}
          <span class="flex-1 min-w-0"><span class="block font-mono break-all">{branch.name}</span><span class="block text-micro text-textMuted truncate mt-0.5">{branch.is_remote ? "Remote" : "Local"}{branch.last_summary ? ` · ${branch.last_summary}` : ""}</span></span>
          {#if selected}<Check size={16} class="text-accent shrink-0" />{/if}
        </button>
      {:else}
        <div class="px-2 py-5 text-center text-textMuted">
          <p>{query.trim() ? "No branches match your search." : scope === "all" ? "No other branches are available to merge." : `No ${scope} branches are available to merge.`}</p>
          {#if query.trim() || scope !== "all"}<button type="button" class="gp-btn mt-2" data-variant="ghost" data-size="sm" disabled={busy} onclick={() => { query = ""; scope = "all"; searchInput?.focus(); }}>Reset filters</button>{/if}
        </div>
      {/each}
    </div>

    <div class="p-5 pt-3 space-y-3 overflow-y-auto">
      <p id="merge-choice-help" class="text-micro text-textMuted">Use arrow keys to choose a branch. Tab moves to merge options.</p>
      {#if selectionMissing}<p role="alert" class="gp-notice" data-tone="warn">The selected branch is no longer available. Choose another branch.</p>{/if}
      {#if blocked}<p role="status" class="gp-notice" data-tone="warn"><AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />{blocked}</p>{/if}
      {#if preflightLoading && source}
        <p class="text-micro text-textMuted" role="status" data-testid="merge-preflight-loading">Checking merge-tree and semantic conflicts…</p>
      {:else if preflight?.hasWarnings}
        <div class="space-y-1.5" data-testid="merge-preflight-warnings">
          {#if preflight.mergeTreeConflicts.length > 0}
            <div role="alert" class="gp-notice flex-col items-start gap-1" data-tone="danger" data-testid="merge-preflight-odb-conflicts">
              <div class="flex items-center gap-1.5 font-semibold">
                <AlertTriangle size={13} class="shrink-0" />
                <span>Pairwise merge-tree conflict{preflight.mergeTreeConflicts.length === 1 ? "" : "s"} detected</span>
              </div>
              {#each preflight.mergeTreeConflicts as item (`${item.labelA}-${item.labelB}-${item.state}`)}
                <p class="text-micro font-mono break-all">
                  {item.labelA} ↔ {item.labelB}: {item.state === "conflict" ? (item.paths.slice(0, 4).join(", ") || `${item.pathsTotal} path(s)`) : (item.reason ?? "merge state unknown")}
                </p>
              {/each}
            </div>
          {/if}
          {#if preflight.semanticConflicts.length > 0}
            <div role="alert" class="gp-notice flex-col items-start gap-1" data-tone="warn" data-testid="merge-preflight-semantic-conflicts">
              <div class="flex items-center gap-1.5 font-semibold">
                <AlertTriangle size={13} class="shrink-0" />
                <span>Semantic symbol conflict{preflight.semanticConflicts.length === 1 ? "" : "s"} detected</span>
              </div>
              {#each preflight.semanticConflicts as conflict (`${conflict.worktree_a}-${conflict.worktree_b}-${conflict.relation}`)}
                <p class="text-micro font-mono break-all">{preflightMod?.formatSemanticConflictLine(conflict)}</p>
              {/each}
            </div>
          {/if}
          {#if preflight.csrDegradedNotice}
            <p role="status" class="gp-notice text-micro" data-tone="warn" data-testid="merge-preflight-csr-degraded">{preflight.csrDegradedNotice}</p>
          {/if}
        </div>
      {/if}
      {#if error}<p role="alert" class="gp-notice break-words whitespace-pre-wrap" data-tone="danger">{error}</p>{/if}
      {#if $repoStore.statuses.length > 0 && !blocked && !error}<p class="text-textMuted">You have uncommitted changes. Git may require you to commit or stash them first.</p>{/if}
      <fieldset class="space-y-1.5" disabled={busy}>
        <legend class="gp-label mb-1">Merge strategy</legend>
        {#each MERGE_MODES as option (option.mode)}
          <label class="flex items-start gap-2.5 cursor-pointer"><input type="radio" name="merge-mode" value={option.mode} bind:group={mode} class="accent-accent mt-0.5" /><span>{option.label}<span class="block text-micro text-textMuted mt-0.5">{option.detail}</span></span></label>
        {/each}
      </fieldset>
      {#if busy}<HookRunNotice />{/if}
      <div class="flex items-center justify-end gap-2 pt-1">
        {#if conflicted && $repoStore.currentPath === request.repoPath}<button type="button" class="gp-btn" disabled={busy} onclick={() => { openConflicts(); close(); }}>Resolve conflicts</button>{/if}
        <button type="button" class="gp-btn" disabled={busy} onclick={close}>Cancel</button>
        <button type="button" class="gp-btn" data-variant="primary" disabled={busy || !!blocked || !source} onclick={() => void submit()}>{busy ? "Merging…" : "Merge branch"}</button>
      </div>
    </div>
  </div>
</div>
