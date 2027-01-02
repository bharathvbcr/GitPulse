<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { invoke } from "../ipc/invoke";
  import { onDestroy, untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { graphStore, normalizeDiffPayload } from "../stores/graphStore";
  import { resolveCurrentCommitId } from "../graph/currentCommit";
  import { harnessStore, aiReadiness, describeAiTarget, type AiGeneration } from "../stores/harnessStore";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import Calendar from "@lucide/svelte/icons/calendar";
  import Plus from "@lucide/svelte/icons/plus";
  import Minus from "@lucide/svelte/icons/minus";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import ShieldAlert from "@lucide/svelte/icons/shield-alert";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Loader from "@lucide/svelte/icons/loader";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Copy from "@lucide/svelte/icons/copy";
  import Check from "@lucide/svelte/icons/check";
  import Bug from "@lucide/svelte/icons/bug";
  import GitBranchPlus from "@lucide/svelte/icons/git-branch-plus";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Tag from "@lucide/svelte/icons/tag";
  import Undo2 from "@lucide/svelte/icons/undo-2";
  import {
    createBranchAt,
    resetKeepTo,
    restoreFileFromCommitAction,
  } from "../branches/commitActions";
  import { historySelectionLabel, labelFor } from "../views/historyList";
  import {
    suspectsQuery,
    suspectMarks,
    evidenceTone,
    evidenceLabel,
    evidenceTitle,
    hopsLabel,
  } from "../codeintel/suspectsQuery";
  import AuthorAvatar from "../authors/AuthorAvatar.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import MarkdownBody from "./MarkdownBody.svelte";
  import AiReviewPanel from "./AiReviewPanel.svelte";
  import { commitPullRequest, unlistedPullRequestTitle } from "../github/commitPullRequest";
  import { currentPullRequests } from "../github/currentPullRequests";
  import { openPullRequest } from "../github/openPullRequest";
  import PullRequestChip from "./github/PullRequestChip.svelte";
  import { formatPathParts } from "../files/formatPath";
  import { formatDate, shortHash, signatureLabel } from "../format";
  import { summarizeCommitFiles } from "../diff/commitFilesNotice";
  import { describeFailure, type FailureCopy } from "../ui/copy/describeFailure";
  import { copyText } from "../desktop/clipboard";
  import { toastStore } from "../stores/toastStore";
  import { filterStore } from "../stores/filterStore";
  // The canonical wire types, not local copies: both were declared here as
  // well, and the CommitDetails one had silently fallen four fields behind.
  // `import type` is erased, so this pulls in no store at runtime.
  import type { SelectedCommitDetails as CommitDetailsPayload } from "../stores/graphStore";
  import FreshnessBadge from "./FreshnessBadge.svelte";
  import PaneResizeMenu from "./PaneResizeMenu.svelte";
  import { sessionAttributionLabel } from "../provenance/badge";
  import type { ProvenanceFreshness } from "../provenance/types";
  import { interfaceStore } from "../stores/interfaceStore";
  import { observeResize } from "../dom/observeResize";
  import {
    COMMIT_PANE_BOUNDS,
    COMMIT_PANE_MIN_VIEW_HEIGHT,
    COMMIT_PANE_RESIZE_STEP,
    fitPaneHeight,
    nudgedPaneHeight,
    startPaneDrag,
  } from "../ui/paneHeight";

  // The pane's height is the reader's: dragged on its top edge or nudged with
  // the arrow keys, kept in the interface preferences, and capped against the
  // column it shares with the commit list so that list keeps its room. The
  // drag geometry is ui/paneHeight's, shared with the terminal dock.
  let host: HTMLDivElement | undefined = $state();
  let dragging = $state(false);
  /** Height of the column the pane shares with the commit list, for the ceiling. */
  let containerHeight = $state(0);
  /** The height a drag is asking for, held until release: one store write per drag. */
  let dragHeight = $state<number | null>(null);
  let paneHeight = $derived(
    fitPaneHeight(
      dragHeight ?? $interfaceStore.commitPaneHeight,
      containerHeight,
      COMMIT_PANE_MIN_VIEW_HEIGHT,
      COMMIT_PANE_BOUNDS,
    ),
  );
  let paneCeiling = $derived(
    fitPaneHeight(COMMIT_PANE_BOUNDS.max, containerHeight, COMMIT_PANE_MIN_VIEW_HEIGHT, COMMIT_PANE_BOUNDS),
  );

  $effect(() => {
    const parent = host?.parentElement;
    if (!parent || typeof ResizeObserver === "undefined") return;
    return observeResize(parent, ([entry]) => {
      containerHeight = entry.contentRect.height;
    });
  });

  function commitDragHeight() {
    if (dragHeight === null) return;
    interfaceStore.setCommitPaneHeight(dragHeight);
    dragHeight = null;
  }

  function startResize(event: PointerEvent) {
    const started = startPaneDrag(event, paneHeight, COMMIT_PANE_BOUNDS, {
      onHeight: (px) => (dragHeight = px),
      onEnd: () => {
        commitDragHeight();
        dragging = false;
      },
    });
    if (started) dragging = true;
  }

  function handleResizeKey(event: KeyboardEvent) {
    const next = nudgedPaneHeight(event.key, paneHeight, COMMIT_PANE_RESIZE_STEP);
    if (next === null) return;
    event.preventDefault();
    interfaceStore.setCommitPaneHeight(next);
  }

  onDestroy(() => {
    // A pane torn down mid-drag still keeps the height the reader chose.
    commitDragHeight();
    dragging = false;
  });

  // One id for the header, the details and the preview: the same resolution
  // the commit list uses for its highlight (graph/currentCommit.ts), so the
  // panes cannot describe different commits.
  //
  // The store fields are read through strictly-equal deriveds, declared before
  // their readers: graphStore and repoStore publish a fresh object per
  // emission (repoStore on every commit-message keystroke and status poll),
  // and a bare `$store.field` here re-walked every loaded row, and re-ran the
  // details mirror below, on each one.
  const repoSelectedId = $derived($repoStore.selectedCommitId);
  const graphSelectedCommit = $derived($graphStore.selectedCommit);
  const graphRows = $derived($graphStore.rows);
  const graphDetails = $derived($graphStore.selectedCommitDetails);
  const selectedDiff = $derived($repoStore.selectedDiff);
  let currentCommitId = $derived(
    resolveCurrentCommitId(
      repoSelectedId,
      graphSelectedCommit?.id ?? null,
      graphRows,
    ),
  );
  let selectedCommit = $derived(
    currentCommitId === null
      ? null
      : (graphRows.find((r) => r.id === currentCommitId) ??
          (graphSelectedCommit?.id === currentCommitId ? graphSelectedCommit : null)),
  );

  // Raw: only ever replaced wholesale with the store's own payload. A deep
  // proxy would wrap a fresh proxy around the same object on every
  // assignment, so nothing downstream (the file list, the summary) could
  // tell an unchanged payload from a new one.
  let details = $state.raw<CommitDetailsPayload | null>(null);

  // A commit selected from the reflog that the graph walk does not draw (a
  // reset or amend orphaned it). Its row is a stand-in carrying only the id
  // and the reflog's message, so author, date and subject come from the
  // details read, never from the stand-in's empty fields.
  let offGraph = $derived(
    selectedCommit !== null && !graphRows.some((r) => r.id === selectedCommit.id),
  );
  // Where Graph's Suspects list ranked this commit, whichever list it was
  // selected from: the verdict travels with the commit, not with the list.
  let suspect = $derived(
    selectedCommit ? (suspectMarks($suspectsQuery, $currentRepoPath).get(selectedCommit.id) ?? null) : null,
  );
  let filterActive = $derived(
    $filterStore.searchQuery.trim() !== "" || Boolean($filterStore.selectedBranch),
  );
  // What the list that selected this commit calls it (a reflog selector), for
  // the branch-here and reset-here prompts.
  let actionLabel = $derived(labelFor($historySelectionLabel, selectedCommit?.id));
  let readDetails = $derived(details !== null && details.id === selectedCommit?.id ? details : null);
  let mergeParents = $derived(readDetails && readDetails.parent_ids.length > 1 ? readDetails.parent_ids : []);
  let activeParentIndex = $derived($repoStore.selectedCommitParentIndex ?? 1);
  let headerSummary = $derived(
    offGraph && readDetails ? readDetails.summary : (selectedCommit?.summary ?? ""),
  );
  let pullRequest = $derived(
    selectedCommit ? commitPullRequest($currentPullRequests.read, selectedCommit.id, headerSummary) : null,
  );
  let headerAuthor = $derived(
    offGraph ? (readDetails?.author_name ?? "") : (selectedCommit?.author_name ?? ""),
  );
  let headerAuthorEmail = $derived(
    offGraph ? (readDetails?.author_email ?? "") : (selectedCommit?.author_email ?? ""),
  );

  // The store's read status describes ITS selected commit; it only speaks for
  // the commit on screen when they are the same one. Anything else is "not
  // read yet", which renders as loading, never as an empty commit.
  let detailsStatus = $derived(
    graphSelectedCommit?.id === currentCommitId
      ? $graphStore.selectedCommitDetailsStatus
      : "idle",
  );
  let detailsError = $derived(
    detailsStatus === "error" ? $graphStore.selectedCommitDetailsError : null,
  );
  // The preview pane's own states, in the order they win: a read in flight (or
  // not started: `selectedDiff` is null until the first read lands), a failed
  // read, then the text. An empty string is a diff that was read and is empty.
  let diffLoading = $derived(
    $repoStore.selectedDiffPending ||
      ($repoStore.selectedDiff === null && !$repoStore.selectedDiffError),
  );
  let diffError = $derived($repoStore.selectedDiffError);
  /** Headline, then the reason, as one line. A space written between block tags is trimmed, so it is joined here. */
  function failureLine(copy: FailureCopy): string {
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }
  let detailsFailure = $derived(
    detailsStatus === "error" ? describeFailure({ verb: "load", object: "commit details" }, detailsError) : null,
  );
  let diffFailure = $derived(
    diffError ? describeFailure({ verb: "read", object: "this diff" }, diffError) : null,
  );

  /**
   * "Find suspects since this commit": the commit on screen becomes the last
   * known good and Graph switches to the Suspects list. Runs at once when a
   * symptom is already named, otherwise puts the cursor in the symptom field.
   */
  function findSuspectsSince(commitId: string) {
    repoStore.setHistoryList("suspects");
    void suspectsQuery.seedSince($currentRepoPath, commitId);
  }

  function retryDetails() {
    if (selectedCommit) void graphStore.retryDetails();
  }

  function retryDiff() {
    const id = currentCommitId;
    if (!id) return;
    const filePath = $repoStore.selectionKind === "commit" ? $repoStore.selectedFilePath : null;
    if (filePath) void repoStore.selectCommitFileDiff(id, filePath);
    else void repoStore.selectCommitDiff(id);
  }

  // Agent refactors produce commits with tens of thousands of files; the
  // list renders a window of them and reveals more on demand instead of
  // mounting the whole set at once.
  const FILE_LIST_STEP = 200;
  let fileListLimit = $state(FILE_LIST_STEP);
  let fileList = $derived(details?.changed_files.slice(0, fileListLimit) ?? []);
  let hiddenFileCount = $derived((details?.changed_files.length ?? 0) - fileList.length);
  $effect(() => {
    void currentCommitId;
    fileListLimit = FILE_LIST_STEP;
  });
  // When the backend capped the list, the header reports the true file count
  // instead of the size of the capped slice.
  let filesSummary = $derived(summarizeCommitFiles(details));

  // Same story for the inline preview: a capped slice keeps the pane
  // responsive, and the full diff opens in the virtualized Diff view. The
  // normalizer keeps a legacy string payload and a new payload object alike
  // from reaching `.split` unvalidated.
  const PREVIEW_LINE_CAP = 2_000;
  let selectedDiffText = $derived(normalizeDiffPayload(selectedDiff).content);
  let previewLines = $derived.by(() => {
    if (!selectedDiffText) return [];
    return selectedDiffText.split("\n").slice(0, PREVIEW_LINE_CAP);
  });
  let previewTruncated = $derived(selectedDiffText.split("\n").length > PREVIEW_LINE_CAP);

  // Explain-this-commit, answered by whatever Manvi is set to run on (`manvi use`): a
  // local server, or Claude in cloud mode.
  let explanation = $state<AiGeneration | null>(null);
  let explanationFor = $state<string | null>(null);
  let isExplaining = $state(false);
  let explainFailure = $state<FailureCopy | null>(null);

  let aiReady = $derived($aiReadiness.ready);
  let aiTarget = $derived(describeAiTarget($aiReadiness));
  let explainGuard: AsyncGuard | null = null;

  let copiedSha = $state(false);
  let copiedMessage = $state(false);
  // Held so a pane that unmounts mid-flash does not write to dead state.
  let copiedShaTimer: ReturnType<typeof setTimeout> | undefined;
  let copiedMessageTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    return () => {
      clearTimeout(copiedShaTimer);
      clearTimeout(copiedMessageTimer);
    };
  });

  async function copySha(id: string) {
    if (!(await copyText(id))) {
      toastStore.error("Couldn't copy the commit SHA.");
      return;
    }
    copiedSha = true;
    toastStore.info(`Copied full SHA: ${id.slice(0, 8)}`, undefined, 2000);
    clearTimeout(copiedShaTimer);
    copiedShaTimer = setTimeout(() => (copiedSha = false), 1500);
  }

  async function copyMessage(msg: string) {
    if (!(await copyText(msg))) {
      toastStore.error("Couldn't copy the commit message.");
      return;
    }
    copiedMessage = true;
    toastStore.info("Copied commit message", undefined, 2000);
    clearTimeout(copiedMessageTimer);
    copiedMessageTimer = setTimeout(() => (copiedMessage = false), 1500);
  }

  async function explainCommit() {
    const path = $repoStore.currentPath;
    const id = currentCommitId;
    if (!path || !id) return;
    explainGuard?.cancel();
    const guard = createAsyncGuard();
    explainGuard = guard;
    isExplaining = true;
    explainFailure = null;
    explanation = null;
    try {
      const result = await harnessStore.explainCommit(path, id);
      if (!guard.isLive()) return;
      if (currentCommitId !== id || $repoStore.currentPath !== path) return;
      explanation = result;
      explanationFor = id;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      if (currentCommitId !== id || $repoStore.currentPath !== path) return;
      explainFailure = describeFailure({ verb: "explain", object: "this commit" }, err);
    } finally {
      if (guard.isLive()) isExplaining = false;
    }
  }

  $effect(() => {
    return () => explainGuard?.cancel();
  });

  // A new commit or repository outdates an explanation still being written.
  $effect(() => {
    void currentCommitId;
    void $currentRepoPath;
    untrack(() => {
      explainGuard?.cancel();
      isExplaining = false;
      // The error belongs to the commit it failed on; left set it reads as
      // "this commit failed" under every commit clicked afterwards.
      explainFailure = null;
    });
  });

  $effect(() => {
    const id = currentCommitId;
    if (!id) {
      details = null;
      return;
    }
    // The graph store owns detail fetching (selectCommit and the auto-select
    // on load both populate it). Fetching here as well doubled every backend
    // traversal per click; this pane just mirrors the store, showing blank
    // until the one in-flight fetch lands.
    const cached = graphDetails;
    details = cached?.id === id ? cached : null;
  });

  /**
   * Git-native provenance for the selected commit.
   *
   * The single-commit measurement rather than the batch the branch and PR
   * lists use: those badge many rows and skip measuring commits that carry no
   * note, because a commit nobody verified has no verification whose age could
   * decay. Here one commit is in front of the reader and "how far has the base
   * moved since this" is a fair question whether or not anything was recorded.
   */
  let provenance = $state<ProvenanceFreshness | null>(null);
  /** Monotonic: clicking through history faster than the fetch returns must
   *  never leave an earlier commit's provenance on a later one. */
  let provenanceToken = 0;

  // Keyed by value on the repository and the commit, so a store publish that
  // changed neither keeps the badge and any fetch in flight. Only a new
  // target blanks it and outdates the previous request.
  $effect(() => {
    const repo = $currentRepoPath;
    const id = currentCommitId;
    const mine = ++provenanceToken;
    provenance = null;
    if (!repo || !id) return;
    invoke<ProvenanceFreshness>("cmd_provenance_freshness", {
      repoPath: repo,
      commitSha: id,
      baseBranch: null,
    })
      .then((f) => {
        if (mine === provenanceToken) provenance = f;
      })
      .catch(() => {
        // Left null, which draws nothing. The badge is an addition to this
        // pane, not a claim about it: a failed lookup must not put an error
        // where a verification would go.
      });
  });

  // The label comes from the separate one-commit verification the store runs
  // after the details land: the details themselves carry no verdict, so
  // `signature_check` is `undefined` while that runs and `null` if it failed.
  const tagSignatures = repoStore.tagSignatures;
  const verifyingTags = repoStore.verifyingTags;
  // The field store notifies only when the tag list is replaced, so this walk
  // does not re-run on every unrelated repoStore publish.
  const repoTags = repoStore.tags;
  let commitTags = $derived(
    currentCommitId
      ? $repoTags.filter((t) => t.commit_id === currentCommitId)
      : [],
  );
</script>

{#if selectedCommit}
  {@const sig = signatureLabel(details?.signature_check, details != null && details.signature_check === undefined)}
  <div
    bind:this={host}
    class="shrink-0 bg-background flex flex-col font-sans select-none overflow-hidden"
    style="height: {paneHeight}px;"
    data-commit-pane
  >
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <!-- Justified: the WAI-ARIA window-splitter pattern, as TerminalDock's
         separator — a focusable `separator` carrying aria-valuenow/min/max,
         which the spec defines as interactive because it is focusable. -->
    <div
      role="separator"
      aria-orientation="horizontal"
      aria-label="Resize the commit details pane"
      aria-valuenow={paneHeight}
      aria-valuemin={COMMIT_PANE_BOUNDS.min}
      aria-valuemax={paneCeiling}
      title="Drag to resize · ↑/↓ to nudge"
      tabindex="0"
      onpointerdown={startResize}
      onkeydown={handleResizeKey}
      class="h-1.5 shrink-0 cursor-row-resize hover:bg-accent/40 focus-visible:bg-accent/50 focus-visible:outline-hidden transition-colors {dragging
        ? 'bg-accent/50'
        : ''}"
    ></div>
    <div class="gp-header justify-between">
      <div class="flex items-center gap-3 min-w-0">
        <GitCommit size={16} class="text-accent shrink-0" />
        <button
          type="button"
          onclick={() => copySha(selectedCommit.id)}
          class="font-mono text-xs font-semibold text-accent hover:underline flex items-center gap-1 group/sha"
          title="Click to copy full commit SHA ({selectedCommit.id})"
          aria-label="Copy commit SHA"
        >
          <span>{shortHash(selectedCommit.id, 8)}</span>
          {#if copiedSha}
            <Check size={11} class="text-ok" />
          {:else}
            <Copy size={10} class="text-textMuted opacity-0 group-hover/sha:opacity-100 group-focus-within/sha:opacity-100 transition-opacity" />
          {/if}
        </button>

        <div class="flex items-center gap-1.5 min-w-0 group/msg">
          <span class="text-xs font-medium text-textPrimary truncate select-text">{headerSummary}</span>
          {#if offGraph}
            <!-- HEAD moves and Suspects keep their selection when a reload
                 stops drawing it, so "not drawn" has two causes. A suspect is
                 an ancestor of the indexed commit, and with a filter active
                 the filter is the likelier one: those say "loaded". -->
            {@const filtered = Boolean(suspect) || filterActive}
            <span
              class="gp-chip shrink-0"
              data-tone="warn"
              title={filtered
                ? "The loaded graph does not draw this commit: the commit filter or the page size leaves it out. It stays selected because it was chosen from HEAD's moves or Suspects."
                : "The loaded graph does not draw this commit. It was selected from HEAD's moves (the reflog); a reset or amend may have left it reachable only from there, or the page size leaves it out."}
            >{filtered ? "Not in the loaded graph" : "Not in the graph"}</span>
          {/if}
          {#if suspect}
            <span class="gp-chip shrink-0" data-tone="danger" title={suspect.title}>suspect #{suspect.rank}</span>
          {/if}
          {#if pullRequest?.pr}
            <PullRequestChip pr={pullRequest.pr} repoPath={$currentRepoPath ?? ""} />
          {:else if pullRequest}
            <!-- Not listed: merged, closed, past the list's cap, or an issue.
                 A number to open, with no state claimed for it. -->
            {@const { number, url } = pullRequest}
            <button
              type="button"
              class="gp-btn shrink-0 font-mono"
              data-variant="ghost"
              data-size="sm"
              title={unlistedPullRequestTitle(pullRequest, $currentPullRequests.read)}
              data-testid="commit-pull-request"
              onclick={() => void openPullRequest(number, { repoPath: $currentRepoPath, url })}
            >#{number}</button>
          {/if}
          <button
            type="button"
            onclick={() => copyMessage(headerSummary)}
            class="gp-icon-btn opacity-0 group-hover/msg:opacity-100 group-focus-within/msg:opacity-100 focus-visible:opacity-100 transition-opacity"
            data-size="sm"
            title="Copy commit message"
            aria-label="Copy commit message"
          >
            {#if copiedMessage}
              <Check size={11} class="text-ok" />
            {:else}
              <Copy size={11} />
            {/if}
          </button>
        </div>
      </div>
      <div class="flex items-center gap-4 text-meta text-textMuted shrink-0">
        {#if mergeParents.length > 1}
          <div class="gp-segmented" role="group" aria-label="Merge parent" data-testid="commit-merge-parents">
            {#each mergeParents as parentId, i (parentId)}
              {@const parentNum = i + 1}
              <button
                type="button"
                onclick={() => repoStore.setCommitParentIndex(parentNum)}
                aria-pressed={activeParentIndex === parentNum}
                data-active={activeParentIndex === parentNum ? "true" : "false"}
                title={`Diff against Parent ${parentNum} (${shortHash(parentId, 8)})`}
                class="gp-seg-btn"
              >
                Parent {parentNum}
              </button>
            {/each}
          </div>
        {/if}
        <span class="flex items-center gap-1.5 select-text"><AuthorAvatar name={headerAuthor} email={headerAuthorEmail} class="inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-micro font-semibold text-white" ariaHidden /> {headerAuthor || "—"}</span>
        <span class="flex items-center gap-1.5 select-text"><Calendar size={13} /> {details?.author_date || (offGraph ? "—" : formatDate(selectedCommit.timestamp))}</span>
        <span class="flex items-center gap-1 {sig.ok ? 'text-ok' : 'text-textMuted'}">
          {#if sig.ok}
            <ShieldCheck size={13} />
          {:else}
            <ShieldAlert size={13} />
          {/if}
          {sig.text}
        </span>
        {#each commitTags as tag (tag.name)}
          {@const tagCheck = $tagSignatures[tag.name]}
          {@const tagVerifying = Boolean($verifyingTags[tag.name])}
          {@const tagSig = signatureLabel(tagCheck, tagVerifying)}
          <button
            type="button"
            class="gp-chip inline-flex items-center gap-1 {tagSig.ok ? 'text-ok' : 'text-textMuted'}"
            data-testid="commit-tag-signature"
            data-tag-name={tag.name}
            title={tagCheck
              ? `${tag.name}: ${tagSig.text}${tagCheck.signer ? ` (${tagCheck.signer})` : ""}${tagCheck.key ? ` · ${tagCheck.key}` : ""} — click to re-verify`
              : `Verify signature for tag ${tag.name}`}
            onclick={() => void repoStore.verifyTagSignature(tag.name)}
          >
            <Tag size={11} />
            <span class="font-mono">{tag.name}</span>
            {#if tagCheck !== undefined || tagVerifying}
              {#if tagSig.ok}
                <ShieldCheck size={11} />
              {:else}
                <ShieldAlert size={11} />
              {/if}
              <span>{tagSig.text}</span>
            {/if}
          </button>
        {/each}
        <FreshnessBadge freshness={provenance} />
        <!-- What can be done to this commit, whichever list selected it. HEAD
             moves used to carry these on every row; they are the same two
             actions as the graph's row menu, from one owner. -->
        <button
          type="button"
          class="flex items-center gap-1 rounded px-1 py-0.5 text-textMuted hover:bg-surfaceHover hover:text-textPrimary"
          onclick={() => void createBranchAt(selectedCommit.id, actionLabel)}
          title="Create a branch at this commit — the non-destructive way back to it"
          aria-label="Create a branch at this commit"
        >
          <GitBranchPlus size={13} /> Branch
        </button>
        <button
          type="button"
          class="flex items-center gap-1 rounded px-1 py-0.5 text-textMuted hover:bg-surfaceHover hover:text-danger"
          onclick={() => void resetKeepTo(selectedCommit.id, actionLabel)}
          title="Reset the current branch here (keeps local changes)… — previews which commits would leave the branch first"
          aria-label="Reset the current branch to this commit"
        >
          <RotateCcw size={13} /> Reset
        </button>
        <button
          type="button"
          class="flex items-center gap-1 rounded px-1 py-0.5 text-textMuted hover:bg-surfaceHover hover:text-textPrimary"
          onclick={() => findSuspectsSince(selectedCommit.id)}
          title="Find suspects since this commit: treat it as the last known good and rank the commits after it by what the call graph reaches from a symptom"
        >
          <Bug size={13} /> Suspects since
        </button>
        <PaneResizeMenu
          label="Resize the commit details pane"
          value={paneHeight}
          min={COMMIT_PANE_BOUNDS.min}
          max={paneCeiling}
          defaultValue={COMMIT_PANE_BOUNDS.fallback}
          step={COMMIT_PANE_RESIZE_STEP}
          orientation="vertical"
          testid="commit-details-resize"
          onChange={(next) => interfaceStore.setCommitPaneHeight(next)}
        />
      </div>
    </div>

    {#if provenance?.session}
      {@const sess = provenance.session}
      <div
        class="flex items-center gap-2 bg-accent/5 px-4 py-1 text-micro text-textMuted min-w-0 shrink-0"
        aria-label="Agent provenance"
        data-testid="commit-provenance-strip"
      >
        <span class="gp-chip shrink-0" data-tone="accent">{sess.actor_kind?.trim() || "agent"}</span>
        <span class="shrink-0 font-mono text-textPrimary select-text">{sess.session_id}</span>
        <span aria-hidden="true">·</span>
        <span class="shrink-0">{sessionAttributionLabel(sess.attribution)}</span>
        {#if sess.summary}
          <span aria-hidden="true">·</span>
          <span class="min-w-0 truncate text-textPrimary select-text" title={sess.summary}>{sess.summary}</span>
        {/if}
        {#if sess.transcript_path}
          <span aria-hidden="true">·</span>
          <span class="min-w-0 truncate font-mono text-textMuted select-text" title={sess.transcript_path}>{sess.transcript_path}</span>
        {/if}
      </div>
    {/if}

    {#if suspect}
      <!-- The Suspects verdict on this commit, under whichever list selected it.
           Told apart from the header by its tint, not by a rule. -->
      <div class="flex items-center gap-2 bg-danger/5 px-4 py-1 text-micro text-textMuted min-w-0" aria-label="Suspect verdict">
        <span
          class="gp-chip shrink-0"
          data-tone={evidenceTone(suspect.suspect.evidence)}
          title={evidenceTitle(suspect.suspect.evidence)}
        >{evidenceLabel(suspect.suspect.evidence)}</span>
        <span class="shrink-0 font-mono tabular-nums text-textMuted" title="Call edges from the symptom to the nearest symbol this commit touched.">
          {hopsLabel(suspect.suspect.nearest_distance)}
        </span>
        {#if suspect.suspect.touched.length > 0}
          <span class="min-w-0 truncate font-mono" title={suspect.suspect.touched.map((t) => t.qualified_name).join("\n")}>
            touched {suspect.suspect.touched.slice(0, 3).map((t) => t.qualified_name).join(", ")}{suspect.suspect.touched.length > 3 ? ` +${suspect.suspect.touched.length - 3} more` : ""}
          </span>
        {/if}
      </div>
    {/if}

    <div class="flex-1 grid grid-cols-3 min-h-0">
      <div class="p-2 overflow-y-auto space-y-1">
        <div class="gp-label px-2 py-1">
          Changed files ({details ? filesSummary.count : "--"})
          {#if details}
            <span class="font-mono text-ok ml-1">+{details.total_additions}{filesSummary.partial ? "+" : ""}</span>
            <span class="font-mono text-danger">-{details.total_deletions}{filesSummary.partial ? "+" : ""}</span>
          {/if}
        </div>
        {#if detailsFailure}
          <div class="px-2 py-1">
            <div class="gp-notice" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1 break-words text-meta">{failureLine(detailsFailure)}</span>
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={retryDetails}>Try again</button>
            </div>
          </div>
        {/if}
        {#if details?.body}
          <div class="px-2 py-1">
            <MarkdownBody source={details.body} repoPath={$currentRepoPath} />
          </div>
        {/if}
        {#if details && details.co_authors.length > 0}
          <div class="px-2 py-1 text-meta text-textMuted select-text">Co-authors: {details.co_authors.join(", ")}</div>
        {/if}

        <!-- Explanation of the commit. In local mode the diff goes to a local server;
             in cloud mode (Manvi set to Claude) it goes to the Claude API through Manvi,
             and the tooltip names the destination. -->
        <div class="px-2 py-1.5">
          <button
            onclick={explainCommit}
            disabled={isExplaining || !aiReady || !currentCommitId}
            title={aiReady
              ? `Explain this commit with ${aiTarget}`
              : ($aiReadiness.reason || "No model is available to explain this commit.")}
            class="gp-btn"
            data-size="sm"
          >
            {#if isExplaining}
              <Loader size={12} class="animate-spin" />
              <span>Reading the diff…</span>
            {:else}
              <Sparkles size={12} class="text-accent" />
              <span>Explain this commit</span>
            {/if}
          </button>

          {#if explainFailure}
            <div role="alert" class="mt-1.5 text-meta text-danger">{failureLine(explainFailure)}</div>
          {/if}

          {#if explanation && explanationFor === currentCommitId}
            <div class="mt-2 rounded-xl bg-surface p-3 space-y-1.5">
              <div class="text-meta text-textPrimary whitespace-pre-wrap">
                {explanation.text}
              </div>
              <div class="text-micro text-textMuted">
                <span class="font-mono">{explanation.model}</span> · {explanation.context_source}
              </div>
              {#each explanation.warnings as warning}
                <div class="text-micro text-warn flex items-start gap-1">
                  <AlertTriangle size={11} class="mt-px shrink-0" />
                  <span>{warning}</span>
                </div>
              {/each}
            </div>
          {/if}
          {#if currentCommitId}
            {@const commitId = currentCommitId}
            <div class="mt-1.5">
              <AiReviewPanel
                repoPath={$currentRepoPath}
                target={{ kind: "commit", commit_id: commitId }}
                subject="this commit"
                onJump={(finding) => repoStore.selectCommitFileDiff(commitId, finding.file_path)}
              />
            </div>
          {/if}
        </div>
        {#if filesSummary.note}
          <div
            class="px-2 pb-1 text-micro {filesSummary.partial ? 'text-warn' : 'text-textMuted'}"
            data-testid="commit-files-note"
          >
            {filesSummary.note}
          </div>
        {/if}
        {#each fileList as f (f.path)}
          {@const parts = formatPathParts(f.path)}
          <div class="group/file flex items-center gap-1 min-w-0">
            <button
              type="button"
              class="gp-row flex-1 min-w-0 justify-between text-left text-xs"
              onclick={() => {
                if (currentCommitId) repoStore.selectCommitFileDiff(currentCommitId, f.path);
              }}
            >
              <div class="flex items-center gap-2 truncate">
                <LanguageLogo filePath={f.path} size={13} class="shrink-0" />
                <span class="truncate font-mono text-meta">
                  {#if parts.dir}
                    <span class="text-textMuted text-micro">{parts.dir}</span>
                  {/if}
                  <span class="text-textPrimary font-medium">{parts.name}</span>
                </span>
              </div>
              <div class="flex items-center gap-1.5 text-micro font-mono shrink-0">
                {#if f.additions > 0}
                  <span class="text-ok flex items-center"><Plus size={10} />{f.additions}</span>
                {/if}
                {#if f.deletions > 0}
                  <span class="text-danger flex items-center"><Minus size={10} />{f.deletions}</span>
                {/if}
              </div>
            </button>
            {#if currentCommitId}
              <div class="flex items-center gap-0.5 shrink-0 opacity-0 group-hover/file:opacity-100 group-focus-within/file:opacity-100 transition-opacity">
                {#if f.status_code !== "D"}
                  <button
                    type="button"
                    class="gp-btn px-1! py-0.5! text-micro text-textMuted hover:text-textPrimary focus-visible:opacity-100"
                    data-size="sm"
                    data-testid="restore-file-at-commit"
                    aria-label="Restore {f.path} at this commit"
                    title="Restore file at this commit"
                    onclick={() => {
                      if (currentCommitId) void restoreFileFromCommitAction(currentCommitId, f.path, false);
                    }}
                  >
                    <RotateCcw size={11} />
                  </button>
                {/if}
                {#if (details?.parent_ids?.length ?? 0) > 0}
                  <button
                    type="button"
                    class="gp-btn px-1! py-0.5! text-micro text-textMuted hover:text-textPrimary focus-visible:opacity-100"
                    data-size="sm"
                    data-testid="restore-file-before-commit"
                    aria-label="Restore {f.path} before this commit"
                    title="Restore version before this commit"
                    onclick={() => {
                      if (currentCommitId) void restoreFileFromCommitAction(currentCommitId, f.path, true);
                    }}
                  >
                    <Undo2 size={11} />
                  </button>
                {/if}
              </div>
            {/if}
          </div>
        {/each}
        {#if hiddenFileCount > 0}
          <button
            class="gp-btn w-full justify-center"
            data-size="sm"
            onclick={() => (fileListLimit = details!.changed_files.length)}
          >
            Show {hiddenFileCount.toLocaleString()} more changed file{hiddenFileCount === 1 ? "" : "s"}
          </button>
        {/if}
      </div>

      <div class="col-span-2 p-3 font-mono text-xs overflow-auto bg-surface flex flex-col">
        {#if diffLoading}
          <div class="flex-1" aria-label="Reading the diff…">
            <Skeleton variant="code-lines" count={8} />
          </div>
        {:else if diffFailure}
          <div class="flex flex-1 items-center justify-center px-4 font-sans">
            <div class="gp-notice" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1 break-words text-meta">{failureLine(diffFailure)}</span>
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={retryDiff}>Try again</button>
            </div>
          </div>
        {:else if previewLines.length > 0}
          <pre class="whitespace-pre text-textPrimary text-meta select-text">{previewLines.join("\n")}</pre>
          {#if previewTruncated}
            <button
              class="gp-btn mt-2 self-start font-sans"
              data-size="sm"
              onclick={() => repoStore.setActiveTab("history", "diff")}
            >
              Preview capped at {PREVIEW_LINE_CAP.toLocaleString()} lines. Open the full diff
            </button>
          {/if}
        {:else if currentCommitId !== null}
          <EmptyState
            icon={GitCommit}
            title={$repoStore.selectionKind === "commit" && $repoStore.selectedFilePath
              ? "No changes in this file"
              : "No changes in this commit"}
            compact
          />
        {:else}
          <EmptyState icon={GitCommit} title="No commit selected" hint="Select a commit to load its diff." compact />
        {/if}
      </div>
    </div>
  </div>
{/if}
