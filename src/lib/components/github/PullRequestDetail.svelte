<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * One pull request, backed by the canonical Rust `PrReviewSession` in
   * `workbench.sqlite` and synchronized with GitHub Pending Reviews via GraphQL.
   *
   * - Inline comments and review summary drafts are persisted in
   *   `workbench.sqlite` (surviving PR collapse, WebView storage clears,
   *   restarts, and pushes) and synced to GitHub Pending Reviews.
   * - Local agent and Mavi comment dispatch read from the exact same canonical
   *   Rust-backed review session queue.
   * - File diffs load lazily per file via `cmd_github_pr_files`,
   *   `cmd_github_pr_file_patch`, and `cmd_github_pr_file_context` (local git
   *   objects first, `gh api` fallback) with zero 512 KiB truncation.
   */
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { verdictLabel } from "../../stores/harnessStore";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    openPullRequestWorktree,
    runGuardedPrAction,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrChangedFile,
    PrFileContextSlice,
    PrFileList,
    PrFilePatch,
    PrMergeMethod,
    PrReviewSessionMutation,
    PrReviewSessionSnapshot,
    PrReviewVerdict,
    PullRequestDetail,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchReviewCommentsToAgent,
    type AddReviewCommentInput,
    type ReviewComment,
    type ReviewCommentSide,
  } from "../../diff/reviewComments";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    locked = false,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
    initialDetail = null,
    initialSession = null,
    initialFileList = null,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    /** A list-row checkout or worktree open is already in flight. */
    locked?: boolean;
    onChanged: (message: string) => void;
    onCheckedOut: (message: string) => void;
    onWorktreeOpened?: (message: string) => void;
    onBusyChange?: (busy: boolean) => void;
    /** Optional pre-hydrated detail (used by deterministic SSR tests). */
    initialDetail?: PullRequestDetail | null;
    /** Optional pre-hydrated review session (used by deterministic SSR tests). */
    initialSession?: PrReviewSessionSnapshot | null;
    /** Optional pre-hydrated file list (used by deterministic SSR tests). */
    initialFileList?: PrFileList | null;
  } = $props();

  let detail = $state<PullRequestDetail | null>(null);
  let session = $state<PrReviewSessionSnapshot | null>(null);
  let loadError = $state<string | null>(null);
  let sessionError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let inflight: AsyncGuard | null = null;
  let summaryTimer: ReturnType<typeof setTimeout> | null = null;
  let threadReplyInputs = $state<Record<string, string>>({});

  let activeTab = $state<"overview" | "files">("overview");
  let fileList = $state<PrFileList | null>(null);
  let filesLoading = $state(false);
  let filesError = $state<string | null>(null);
  let loadedPatches = $state<Record<string, string>>({});
  let loadingFiles = $state<Record<string, boolean>>({});
  let fileErrors = $state<Record<string, string>>({});
  let filesGuard: AsyncGuard | null = null;
  let loadedFilesKey = "";
  let sendingComments = $state(false);

  // Sync optional initial props for SSR / test hydration without duplicating state.
  const activeDetail = $derived(detail ?? initialDetail);
  const activeSession = $derived(session ?? initialSession);
  const activeFileList = $derived(fileList ?? initialFileList);

  const open = $derived(activeDetail?.state === "OPEN");
  const reviewBody = $derived(activeSession?.draft_body ?? "");
  const hasConflict = $derived(
    activeSession?.sync_state === "conflict" || activeSession?.sync_state === "outdated",
  );
  const conflictBannerText = $derived(
    activeSession?.conflict_reason || activeSession?.remote_error || sessionError || null,
  );
  const viewedFileSet = $derived(new Set(activeSession?.viewed_files ?? []));

  /** Canonical Rust-backed draft comments projected into the shared agent-dispatch shape. */
  const prComments = $derived<ReviewComment[]>(
    (activeSession?.draft_comments ?? []).map((c) => ({
      id: c.id,
      scopeKey: `pr:${slug}:${number}`,
      filePath: c.file_path,
      startLine: c.start_line,
      endLine: c.end_line,
      side: (c.side === "old" || c.side === "ctx" ? c.side : "new") as ReviewCommentSide,
      snippet: c.snippet,
      note: c.body,
      createdAt: c.created_at,
    })),
  );

  const draftSyncStatuses = $derived.by(() => {
    const map: Record<string, { status: string; error: string | null }> = {};
    for (const c of activeSession?.draft_comments ?? []) {
      map[c.id] = { status: c.sync_status, error: c.sync_error };
    }
    return map;
  });

  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  function newCommentId(): string {
    try {
      return crypto.randomUUID();
    } catch {
      return `rc-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
    }
  }

  function parseGraphqlField(raw: string, path: string[]): string | null {
    try {
      let cur: unknown = JSON.parse(raw);
      for (const key of path) {
        if (cur && typeof cur === "object" && key in (cur as Record<string, unknown>)) {
          cur = (cur as Record<string, unknown>)[key];
        } else {
          return null;
        }
      }
      return typeof cur === "string" && cur.length > 0 ? cur : null;
    } catch {
      return null;
    }
  }

  function mergeLocalSession(next: PrReviewSessionSnapshot) {
    const prev = activeSession;
    session = {
      ...next,
      pr_node_id: next.pr_node_id || prev?.pr_node_id || "",
      head_oid: next.head_oid || prev?.head_oid || activeDetail?.head_oid || "",
      base_oid: next.base_oid || prev?.base_oid || "",
      viewer_login: next.viewer_login || prev?.viewer_login || "",
      threads: prev?.threads ?? next.threads,
      reviews: prev?.reviews ?? next.reviews,
      remote_error: prev?.remote_error ?? next.remote_error,
    };
  }

  async function mutateSession(mutation: PrReviewSessionMutation): Promise<PrReviewSessionSnapshot | null> {
    try {
      const updated = await invoke<PrReviewSessionSnapshot>("cmd_github_pr_session_mutate", {
        repoPath,
        number,
        mutation,
      });
      mergeLocalSession(updated);
      return updated;
    } catch (error) {
      sessionError = failure("save", `review draft for #${number}`, error);
      return null;
    }
  }

  $effect(() => {
    onBusyChange?.(busy);
    return () => onBusyChange?.(false);
  });

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    sessionError = null;
    try {
      const [nextDetail, nextSession] = await Promise.all([
        invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number }),
        invoke<PrReviewSessionSnapshot>("cmd_github_pr_session_load", { repoPath, number }).catch((err) => {
          if (guard.isLive()) sessionError = failure("load", `review session for #${number}`, err);
          return null;
        }),
      ]);
      if (guard.isLive()) {
        detail = nextDetail;
        if (nextSession) session = nextSession;
      }
    } catch (error) {
      if (guard.isLive()) loadError = failure("load", `#${number}`, error);
    }
  }

  $effect(() => {
    void number;
    void load();
    return () => {
      inflight?.cancel();
      if (summaryTimer) clearTimeout(summaryTimer);
    };
  });

  function onSummaryInput(nextBody: string) {
    if (session) {
      session = { ...session, draft_body: nextBody };
    }
    if (summaryTimer) clearTimeout(summaryTimer);
    const verdict = activeSession?.draft_verdict ?? "comment";
    summaryTimer = setTimeout(() => {
      void mutateSession({ kind: "save_draft_summary", verdict, body: nextBody });
    }, 250);
  }

  async function ensurePendingReviewId(): Promise<string | null> {
    if (activeSession?.pending_review_id) return activeSession.pending_review_id;
    const prNodeId = activeSession?.pr_node_id;
    const headOid = activeSession?.head_oid || activeDetail?.head_oid;
    if (!prNodeId || !headOid) return null;
    const res = await runGuardedPrAction(repoPath, {
      kind: "start_pending_review",
      number,
      pull_request_id: prNodeId,
      commit_oid: headOid,
      body: reviewBody,
    });
    const reviewId = parseGraphqlField(res.output, ["data", "addPullRequestReview", "pullRequestReview", "id"]);
    const updatedAt = parseGraphqlField(res.output, ["data", "addPullRequestReview", "pullRequestReview", "updatedAt"]);
    if (reviewId) {
      await mutateSession({
        kind: "record_pending_review",
        pending_review_id: reviewId,
        pending_review_updated_at: updatedAt,
        head_oid: headOid,
      });
    }
    return reviewId;
  }

  async function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    const id = newCommentId();
    const headOid = activeSession?.head_oid || activeDetail?.head_oid || "";
    const side = input.side ?? "new";
    const startLine = Math.max(1, Math.floor(input.startLine));
    const endLine = Math.max(startLine, Math.floor(input.endLine ?? startLine));

    // 1. Durably persist draft comment to workbench.sqlite first.
    const saved = await mutateSession({
      kind: "upsert_draft_comment",
      id,
      file_path: input.filePath,
      start_line: startLine,
      end_line: endLine,
      side,
      snippet: (input.snippet ?? "").trim(),
      body: input.note.trim(),
      head_oid: headOid,
    });
    if (!saved || hasConflict) return;

    // 2. Sync to GitHub Pending Review via GraphQL if PR node id is available.
    try {
      const pendingId = await ensurePendingReviewId();
      if (!pendingId) return;
      const diffSide = side === "old" ? "LEFT" : "RIGHT";
      const res = await runGuardedPrAction(repoPath, {
        kind: "add_pending_review_thread",
        number,
        pull_request_review_id: pendingId,
        path: input.filePath,
        line: endLine,
        start_line: startLine < endLine ? startLine : null,
        side: diffSide,
        body: input.note.trim(),
      });
      const threadId = parseGraphqlField(res.output, ["data", "addPullRequestReviewThread", "thread", "id"]);
      let commentId: string | null = null;
      try {
        const parsed = JSON.parse(res.output);
        commentId = parsed?.data?.addPullRequestReviewThread?.thread?.comments?.nodes?.[0]?.id ?? null;
      } catch {
        commentId = null;
      }
      await mutateSession({
        kind: "mark_comment_synced",
        id,
        remote_thread_id: threadId,
        remote_comment_id: commentId,
        sync_status: "pending_synced",
        sync_error: null,
      });
    } catch (error) {
      const msg = failure("sync", "inline comment to GitHub", error);
      actionError = msg;
      await mutateSession({
        kind: "mark_comment_synced",
        id,
        remote_thread_id: null,
        remote_comment_id: null,
        sync_status: "sync_error",
        sync_error: msg,
      });
    }
  }

  async function removePrComment(id: string) {
    await mutateSession({ kind: "delete_draft_comment", id });
  }

  async function toggleFileViewed(filePath: string, viewed: boolean) {
    await mutateSession({
      kind: "set_file_viewed",
      file_path: filePath,
      viewed,
      head_oid: activeSession?.head_oid || activeDetail?.head_oid || "",
    });
  }

  async function acknowledgeConflict() {
    if (!activeSession) return;
    await mutateSession({
      kind: "acknowledge_conflict",
      new_head_oid: activeDetail?.head_oid || activeSession.head_oid,
      pending_review_id: activeSession.pending_review_id,
      pending_review_updated_at: activeSession.pending_review_updated_at,
    });
    await load();
  }

  async function submitReview(verdict: PrReviewVerdict) {
    if (busy || hasConflict) return;
    busy = true;
    actionError = null;
    try {
      await mutateSession({ kind: "save_draft_summary", verdict, body: reviewBody });

      // If there are unsynced local draft comments and no pending review yet,
      // attach them to a GitHub Pending Review before confirming submission.
      let pendingId = activeSession?.pending_review_id ?? null;
      const unsynced = (activeSession?.draft_comments ?? []).filter(
        (c) => c.sync_status !== "pending_synced",
      );
      if (unsynced.length > 0 && activeSession?.pr_node_id) {
        pendingId = await ensurePendingReviewId();
        if (pendingId) {
          for (const draft of unsynced) {
            const diffSide = draft.side === "old" ? "LEFT" : "RIGHT";
            const res = await runGuardedPrAction(repoPath, {
              kind: "add_pending_review_thread",
              number,
              pull_request_review_id: pendingId,
              path: draft.file_path,
              line: draft.end_line,
              start_line: draft.start_line < draft.end_line ? draft.start_line : null,
              side: diffSide,
              body: draft.body,
            });
            const threadId = parseGraphqlField(res.output, [
              "data",
              "addPullRequestReviewThread",
              "thread",
              "id",
            ]);
            await mutateSession({
              kind: "mark_comment_synced",
              id: draft.id,
              remote_thread_id: threadId,
              remote_comment_id: null,
              sync_status: "pending_synced",
              sync_error: null,
            });
          }
        }
      }

      const action = pendingId
        ? ({
            kind: "submit_pending_review",
            number,
            pull_request_review_id: pendingId,
            verdict,
            body: reviewBody,
          } as const)
        : ({
            kind: "review",
            number,
            verdict,
            body: reviewBody,
          } as const);

      const result = await confirmAndRunPrAction(repoPath, action, slug, {
        pr: activeDetail,
        pendingCommentCount: prComments.length,
      });
      if (!result) return;
      await mutateSession({ kind: "clear_submitted_review" });
      onChanged(
        `${result.output || "Review submitted."}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`,
      );
      await load();
    } catch (error) {
      actionError = failure("submit", "the review", error);
    } finally {
      busy = false;
    }
  }

  async function discardPendingReview() {
    if (busy || !activeSession?.pending_review_id) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "delete_pending_review",
          number,
          pull_request_review_id: activeSession.pending_review_id,
        },
        slug,
        { pr: activeDetail },
      );
      if (!result) return;
      await mutateSession({ kind: "clear_submitted_review" });
      onChanged(withVerdict("Discarded pending review.", result.policy));
      await load();
    } catch (error) {
      actionError = failure("discard", "the pending review", error);
    } finally {
      busy = false;
    }
  }

  async function replyToThread(threadId: string, body: string) {
    if (busy || !body.trim()) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "reply_review_thread",
          number,
          pull_request_review_thread_id: threadId,
          body: body.trim(),
        },
        slug,
        { pr: activeDetail },
      );
      if (!result) return;
      threadReplyInputs = { ...threadReplyInputs, [threadId]: "" };
      await load();
    } catch (error) {
      actionError = failure("reply to", "the review thread", error);
    } finally {
      busy = false;
    }
  }

  async function resolveThread(threadId: string, resolve: boolean) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        { kind: "resolve_review_thread", number, thread_id: threadId, resolve },
        slug,
        { pr: activeDetail },
      );
      if (!result) return;
      await load();
    } catch (error) {
      actionError = failure(resolve ? "resolve" : "reopen", "the review thread", error);
    } finally {
      busy = false;
    }
  }

  async function merge() {
    if (!activeDetail || busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "merge",
          number,
          method: mergeMethod,
          delete_branch: deleteBranch,
          head_oid: activeDetail.head_oid,
        },
        slug,
        { pr: activeDetail },
      );
      if (!result) return;
      onChanged(
        `${result.output || `Merged #${number}.`}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`,
      );
      await load();
    } catch (error) {
      actionError = failure("merge", `#${number}`, error);
    } finally {
      busy = false;
    }
  }

  async function checkoutInPlace() {
    if (busy || locked) return;
    busy = true;
    actionError = null;
    try {
      const result = await checkoutPullRequestInPlace(repoPath, number);
      onCheckedOut(withVerdict(result.output || `Checked out pull request #${number} in place.`, result.policy));
    } catch (error) {
      actionError = failure("check out", `#${number}`, error);
    } finally {
      busy = false;
    }
  }

  async function openInWorktree() {
    if (busy || locked) return;
    busy = true;
    actionError = null;
    try {
      const result = await openPullRequestWorktree(repoPath, number);
      (onWorktreeOpened ?? onChanged)(withVerdict(describePrWorktree(result.output), result.policy));
    } catch (error) {
      actionError = failure("open", `#${number} in a worktree`, error);
    } finally {
      busy = false;
    }
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi") {
    if (prComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        prComments,
        { target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${prComments.length} review comment${prComments.length === 1 ? "" : "s"}.`
            : `Sent ${prComments.length} review comment${prComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingComments = false;
    }
  }

  async function loadFiles(force = false) {
    const headOid = activeSession?.head_oid || activeDetail?.head_oid || "";
    const baseOid = activeSession?.base_oid || "";
    const key = `${repoPath}:${number}:${baseOid}:${headOid}`;
    if (!force && loadedFilesKey === key && fileList !== null) return;
    filesGuard?.cancel();
    const guard = createAsyncGuard();
    filesGuard = guard;
    filesLoading = true;
    filesError = null;
    try {
      const next = await invoke<PrFileList>("cmd_github_pr_files", {
        repoPath,
        number,
        baseOid,
        headOid,
      });
      if (guard.isLive()) {
        fileList = next;
        loadedFilesKey = key;
        loadedPatches = {};
        loadingFiles = {};
        fileErrors = {};
      }
    } catch (error) {
      if (guard.isLive()) filesError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) filesLoading = false;
    }
  }

  async function requestFilePatch(file: PrChangedFile) {
    if (loadingFiles[file.path]) return;
    loadingFiles = { ...loadingFiles, [file.path]: true };
    fileErrors = { ...fileErrors, [file.path]: "" };
    try {
      const res = await invoke<PrFilePatch>("cmd_github_pr_file_patch", {
        repoPath,
        number,
        filePath: file.path,
        oldPath: file.old_path,
        baseOid: activeSession?.base_oid || "",
        headOid: activeSession?.head_oid || activeDetail?.head_oid || "",
      });
      loadedPatches = { ...loadedPatches, [file.path]: res.patch };
    } catch (error) {
      fileErrors = { ...fileErrors, [file.path]: failure("load", file.path, error) };
    } finally {
      loadingFiles = { ...loadingFiles, [file.path]: false };
    }
  }

  async function expandFileContext(
    filePath: string,
    startLine: number,
    endLine: number,
  ): Promise<string[]> {
    const commitOid = activeSession?.head_oid || activeDetail?.head_oid || "";
    const slice = await invoke<PrFileContextSlice>("cmd_github_pr_file_context", {
      repoPath,
      number,
      filePath,
      commitOid,
      startLine,
      endLine,
    });
    return slice.lines;
  }

  function selectTab(tab: "overview" | "files") {
    activeTab = tab;
    if (tab === "files") void loadFiles();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    filesGuard?.cancel();
    activeTab = "overview";
    fileList = null;
    filesLoading = false;
    filesError = null;
    loadedPatches = {};
    loadingFiles = {};
    fileErrors = {};
    loadedFilesKey = "";
    return () => {
      filesGuard?.cancel();
    };
  });

  $effect(() => {
    const headOid = activeSession?.head_oid || activeDetail?.head_oid || "";
    const baseOid = activeSession?.base_oid || "";
    const key = `${repoPath}:${number}:${baseOid}:${headOid}`;
    if (activeTab === "files" && activeDetail && loadedFilesKey !== "" && loadedFilesKey !== key && !filesLoading && !filesError) {
      void loadFiles();
    }
  });
</script>

<div data-pr-detail={number} class="mt-2 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-3">
  {#if loadError}
    <div class="gp-notice" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{loadError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void load()}>Try again</button>
    </div>
  {:else if !activeDetail}
    <Skeleton variant="text" count={2} />
  {:else}
    <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta text-textMuted font-mono">
      <span>by {activeDetail.author || "unknown"}</span>
      <span>{activeDetail.head_ref} → {activeDetail.base_ref} @ {shortHash(activeDetail.head_oid)}</span>
      <span><span class="text-ok">+{activeDetail.additions}</span> <span class="text-danger">−{activeDetail.deletions}</span> in {activeDetail.changed_files} files</span>
      <span>CI {activeDetail.ci_status}</span>
      <span>{activeDetail.mergeable.toLowerCase()} · {activeDetail.merge_state.toLowerCase()}</span>
      {#if activeDetail.review_decision}<span>{activeDetail.review_decision.toLowerCase().replace("_", " ")}</span>{/if}
      {#if activeSession?.pending_review_id}
        <span class="gp-chip" data-tone="accent" data-testid="pr-pending-review-badge">Pending review</span>
      {/if}
      {#if !open}<span class="gp-chip" data-tone="neutral">{activeDetail.state.toLowerCase()}</span>{/if}
    </div>

    {#if conflictBannerText}
      <div
        class="gp-notice flex flex-wrap items-center justify-between gap-2"
        data-tone={hasConflict ? "warn" : "danger"}
        role="alert"
        data-testid="pr-review-conflict-banner"
      >
        <span class="min-w-0 flex-1">{conflictBannerText}</span>
        <span class="flex items-center gap-1.5 shrink-0">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void load()}>
            Refresh session
          </button>
          {#if hasConflict}
            <button type="button" class="gp-btn" data-size="sm" data-variant="primary" onclick={() => void acknowledgeConflict()}>
              Acknowledge & re-anchor
            </button>
          {/if}
        </span>
      </div>
    {/if}

    <div class="gp-segmented my-2 inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request view">
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "overview"}
        data-active={activeTab === "overview" ? "true" : "false"}
        onclick={() => selectTab("overview")}
      >
        {#if macos && activeTab === "overview"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Overview</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "files"}
        data-active={activeTab === "files" ? "true" : "false"}
        onclick={() => selectTab("files")}
      >
        {#if macos && activeTab === "files"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Files ({activeFileList?.files.length ?? activeDetail.changed_files})</span>
      </button>
    </div>

    {#if prComments.length > 0}
      <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
        <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
          {prComments.length} comment{prComments.length === 1 ? "" : "s"} in review session
        </span>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={sendingComments}
          data-testid="pr-send-review-comments"
          onclick={() => void sendPrCommentsToAgent("terminal")}
        >
          Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sendingComments}
          data-testid="pr-send-review-comments-mavi"
          onclick={() => void sendPrCommentsToAgent("mavi")}
        >
          Send to Mavi
        </button>
      </div>
    {/if}

    {#if activeTab === "files"}
      {#if filesLoading && !activeFileList}
        <Skeleton variant="text" count={4} />
      {:else if filesError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
          <span>{filesError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadFiles(true)}>Try again</button>
        </div>
      {:else if activeFileList}
        <div class="text-micro font-mono text-textMuted">
          Diff source: {activeFileList.source === "local_git" ? "local git objects" : "GitHub API"} · {viewedFileSet.size}/{activeFileList.files.length} viewed
        </div>
        <UnifiedPatchView
          lazyFiles={activeFileList.files}
          {loadedPatches}
          {loadingFiles}
          {fileErrors}
          onRequestFilePatch={(file) => void requestFilePatch(file)}
          viewedFiles={viewedFileSet}
          onToggleFileViewed={(filePath, viewed) => void toggleFileViewed(filePath, viewed)}
          emptyMessage="No textual file changes in this pull request."
          comments={prComments}
          {draftSyncStatuses}
          threads={activeSession?.threads ?? []}
          onAddComment={(input) => void addPrComment(input)}
          onRemoveComment={(id) => void removePrComment(id)}
          onReplyThread={(threadId, body) => replyToThread(threadId, body)}
          onResolveThread={(threadId, resolve) => resolveThread(threadId, resolve)}
          onExpandContext={(filePath, startLine, endLine) => expandFileContext(filePath, startLine, endLine)}
          unlimitedLines={true}
        />
      {/if}
    {:else}
      {#if activeDetail.body.trim()}
        <div class="max-h-48 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{activeDetail.body}</div>
        {#if activeDetail.body_truncated}
          <div class="text-meta text-warn">The description is longer than shown here; open it on GitHub for the rest.</div>
        {/if}
      {:else}
        <div class="text-textMuted italic">No description.</div>
      {/if}

      {#if (activeSession?.threads.length ?? 0) > 0}
        <div class="space-y-1.5 pt-1" data-testid="pr-review-threads-section">
          <div class="text-meta font-medium text-textPrimary">
            Conversation threads ({activeSession?.threads.length ?? 0})
          </div>
          {#each activeSession?.threads ?? [] as thread (thread.id)}
            <div class="rounded-lg border border-edge bg-surface/65 p-2 space-y-1.5" data-testid="pr-review-thread-card">
              <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
                <span>{thread.path}:{thread.line ?? thread.original_line ?? 1}</span>
                <span class="flex items-center gap-1.5">
                  {#if thread.is_resolved}
                    <span class="gp-chip" data-tone="ok">Resolved</span>
                  {/if}
                  {#if thread.is_outdated}
                    <span class="gp-chip" data-tone="warn">Outdated</span>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={busy || locked}
                    onclick={() => void resolveThread(thread.id, !thread.is_resolved)}
                  >
                    {thread.is_resolved ? "Reopen" : "Resolve"}
                  </button>
                </span>
              </div>
              {#each thread.comments as tc (tc.id)}
                <div class="rounded bg-background/65 px-2 py-1 text-micro space-y-0.5">
                  <div class="flex items-center gap-2 text-textMuted">
                    <span class="font-medium text-textPrimary">{tc.author || "reviewer"}</span>
                    {#if tc.is_pending}
                      <span class="gp-chip" data-tone="accent">Pending</span>
                    {/if}
                  </div>
                  <p class="whitespace-pre-wrap break-words text-textPrimary/90">{tc.body}</p>
                </div>
              {/each}
              <div class="flex items-center gap-1.5">
                <input
                  type="text"
                  class="flex-1 min-w-0 rounded border border-edge bg-background px-2 py-1 text-micro text-textPrimary outline-none"
                  placeholder="Reply to thread…"
                  aria-label={`Reply to thread ${thread.path}`}
                  value={threadReplyInputs[thread.id] ?? ""}
                  oninput={(e) =>
                    (threadReplyInputs = {
                      ...threadReplyInputs,
                      [thread.id]: (e.currentTarget as HTMLInputElement).value,
                    })}
                />
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  disabled={busy || locked || !(threadReplyInputs[thread.id] ?? "").trim()}
                  onclick={() => void replyToThread(thread.id, threadReplyInputs[thread.id] ?? "")}
                >
                  Reply
                </button>
              </div>
            </div>
          {/each}
        </div>
      {/if}

      <div class="flex flex-wrap gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || locked}
          onclick={() => void openInWorktree()}
        >Open in new worktree</button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={busy || locked}
          onclick={() => void checkoutInPlace()}
        >Checkout in place</button>
      </div>

      {#if open}
        <div class="space-y-1.5">
          <textarea
            class="gp-field-multi w-full min-h-16 font-sans"
            placeholder="Review summary (saved automatically in workbench.sqlite; required to comment or request changes without inline notes)"
            aria-label="Review comment for #{number}"
            value={reviewBody}
            oninput={(e) => onSummaryInput((e.currentTarget as HTMLTextAreaElement).value)}
            disabled={busy || locked}
          ></textarea>
          <div class="flex flex-wrap gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked || hasConflict}
              onclick={() => void submitReview("approve")}
            >
              Approve{prComments.length > 0 ? ` (${prComments.length})` : ""}…
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked || hasConflict || (!reviewBody.trim() && prComments.length === 0)}
              onclick={() => void submitReview("comment")}
            >
              Comment{prComments.length > 0 ? ` (${prComments.length})` : ""}…
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked || hasConflict || (!reviewBody.trim() && prComments.length === 0)}
              onclick={() => void submitReview("request_changes")}
            >
              Request changes{prComments.length > 0 ? ` (${prComments.length})` : ""}…
            </button>
            {#if activeSession?.pending_review_id}
              <button
                type="button"
                class="gp-btn ml-auto"
                data-variant="ghost"
                data-size="sm"
                disabled={busy || locked}
                onclick={() => void discardPendingReview()}
              >
                Discard pending review…
              </button>
            {/if}
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-2 pt-3">
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            Merge as
            <select class="gp-select" bind:value={mergeMethod} disabled={busy || locked} aria-label="Merge method for #{number}">
              <option value="squash">squash</option>
              <option value="merge">merge commit</option>
              <option value="rebase">rebase</option>
            </select>
          </label>
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            <Checkbox ariaLabel="Delete branch" checked={deleteBranch} disabled={busy || locked} onchange={(next) => (deleteBranch = next)} />
            delete branch
          </label>
          <button
            type="button"
            class="gp-btn"
            data-variant="danger"
            data-size="sm"
            disabled={busy || locked || activeDetail.is_draft}
            title={activeDetail.is_draft ? "A draft cannot be merged" : `Merge, pinned to ${shortHash(activeDetail.head_oid)}`}
            onclick={() => void merge()}
          >Merge…</button>
        </div>
      {/if}
    {/if}
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
