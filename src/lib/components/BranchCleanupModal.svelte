<script lang="ts">
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { toastStore } from "../stores/toastStore";
  import { reportFailure } from "../stores/mutationOutcome";
  import type { MutationTarget } from "../repos/storeTypes";
  import { displayName } from "../repos/paths";
  import { trapFocus } from "../ui/focusTrap";
  import { reportPanelError } from "../diagnostics/report";
  import { LAYERS } from "../ui/layers";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { plural } from "../format";
  import Checkbox from "./Checkbox.svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { fade, scale } from "svelte/transition";
  import {
    backdropFade,
    backdropFadeOut,
    cardScale,
    cardScaleOut,
  } from "../ui/transitions";
  import {
    DEADBRANCH_PAGE_SIZE,
    deadbranchListBackups,
    deadbranchScan,
    deadbranchScanPage,
    formatBackupTimestamp,
    formatBranchAge,
    cleanedToast,
    preselectMerged,
    severityBadge,
  } from "../branches/deadbranch";
  import { ipcErrorKind } from "../ipc/invoke";
  import type {
    DeadbranchBackupInfo,
    DeadbranchScanResult,
    StaleBranchInfo,
  } from "../branches/types";
  import {
    AlertCircle,
    AlertTriangle,
    Archive,
    Check,
    ChevronDown,
    ChevronRight,
    Clock,
    GitBranch,
    GitMerge,
    RefreshCw,
    RotateCcw,
    Search,
    Shield,
    Trash2,
    X,
  } from "@lucide/svelte";

  let {
    isOpen = false,
    onClose,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
  } = $props();

  let activeTab = $state<"clean" | "backups">("clean");
  let loading = $state(false);
  let pageLoading = $state(false);
  let actionInProgress = $state(false);
  let scanResult = $state<DeadbranchScanResult | null>(null);
  let activeScanId = $state<string | null>(null);
  let pageBranches = $state<StaleBranchInfo[]>([]);
  let totalMatching = $state(0);
  let pageOffset = $state(0);
  let pageLimit = $state(DEADBRANCH_PAGE_SIZE);
  let hasMore = $state(false);
  let sessionExpired = $state(false);
  let nonStandardExpanded = $state(false);
  let backups = $state<DeadbranchBackupInfo[]>([]);
  /** Why the backup list could not be read; null while it was read (even if empty). */
  let backupsError = $state<string | null>(null);
  /** A read is in flight; Try again says so, since a repeated identical failure changes nothing else. */
  let backupsLoading = $state(false);
  let selectedRefs = $state<Set<string>>(new Set());

  // Filter state
  let query = $state("");
  let minDays = $state(30);
  let mergedOnly = $state(true);
  let checkSquash = $state(true);
  let localOnly = $state(true);
  let createBackup = $state(true);
  let forceDelete = $state(false);
  let actionBanner = $state<{ text: string; kind: "ok" | "err"; backupPath?: string } | null>(null);

  /**
   * The repository each list on screen was read from, recorded when the list
   * landed. A clean or restore acts on THAT repository or on none: while a
   * rescan of the repository now in front is still out, the list is the
   * previous one's, and `currentPath` at click time is not its owner.
   */
  let scanTarget: MutationTarget | null = null;
  let backupsTarget: MutationTarget | null = null;
  // Latest request wins: a response that is not the newest is dropped.
  let scanSeq = 0;
  let pageSeq = 0;
  let backupsSeq = 0;
  let searchDebounceTimer: ReturnType<typeof setTimeout> | null = null;

  function cancelSearchDebounce() {
    if (searchDebounceTimer !== null) {
      clearTimeout(searchDebounceTimer);
      searchDebounceTimer = null;
    }
  }

  function invalidateScanSession() {
    cancelSearchDebounce();
    activeScanId = null;
    pageOffset = 0;
    hasMore = false;
    sessionExpired = false;
    pageSeq += 1;
  }

  /** "Couldn't <verb> <object>. <Reason>." for the banner. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  /** `owner` when it is still the repository in front; otherwise says so and returns null. */
  function liveTarget(owner: MutationTarget | null, what: string): MutationTarget | null {
    if (owner && repoStore.targetIsActive(owner)) return owner;
    toastStore.error(`${what}: the repository changed since this list was read. Rescan, then try again.`);
    return null;
  }

  /**
   * Whether the result belongs on screen. One for a repository that is no
   * longer in front is toasted under that repository's name instead: the
   * banner (and its Undo, which restores into whatever the backups list is
   * showing) is for the list on screen, and the list now is another's.
   * Returns true when the caller should go on and draw the banner.
   */
  function showsHere(owner: MutationTarget, message: string, backupPath: string | null | undefined): boolean {
    if (repoStore.targetIsActive(owner)) return true;
    toastStore.info(`${displayName(owner.path)}: ${message}${backupPath ? ` Backup: ${backupPath}` : ""}`);
    return false;
  }

  const selectableOnPage = $derived(
    pageBranches.filter((b) => !b.is_protected && !b.is_current_or_worktree),
  );

  const allPageSelected = $derived(
    selectableOnPage.length > 0 &&
      selectableOnPage.every((b) => selectedRefs.has(b.full_ref)),
  );

  const somePageSelected = $derived(
    selectableOnPage.some((b) => selectedRefs.has(b.full_ref)) && !allPageSelected,
  );

  const currentPage = $derived(
    totalMatching === 0 ? 1 : Math.floor(pageOffset / pageLimit) + 1,
  );

  const totalPages = $derived(
    Math.max(1, Math.ceil(totalMatching / pageLimit)),
  );

  const rangeStart = $derived(
    totalMatching === 0 || pageBranches.length === 0 ? 0 : pageOffset + 1,
  );

  const rangeEnd = $derived(
    totalMatching === 0 || pageBranches.length === 0 ? 0 : pageOffset + pageBranches.length,
  );

  const nonStandardSummaryText = $derived.by(() => {
    const inv = scanResult?.non_standard_refs;
    if (!inv || inv.namespaces.length === 0) return "";
    return inv.namespaces.map((ns) => `${ns.namespace}/${"*"} (${ns.count})`).join(", ");
  });

  async function loadPage(nextOffset: number, searchQuery: string = query) {
    if (!activeScanId) return;
    const seq = ++pageSeq;
    pageLoading = true;
    try {
      const page = await deadbranchScanPage(
        activeScanId,
        Math.max(0, nextOffset),
        pageLimit,
        searchQuery,
      );
      if (seq !== pageSeq) return;
      pageBranches = page.branches;
      totalMatching = page.total_matching;
      pageOffset = page.offset;
      pageLimit = page.limit;
      hasMore = page.has_more;
      sessionExpired = false;
    } catch (err: unknown) {
      if (seq !== pageSeq) return;
      if (ipcErrorKind(err) === "scan_session_expired") {
        activeScanId = null;
        sessionExpired = true;
      } else {
        actionBanner = {
          text: failure("load", "branch page", err),
          kind: "err",
        };
      }
    } finally {
      if (seq === pageSeq) pageLoading = false;
    }
  }

  function onQueryInput() {
    cancelSearchDebounce();
    if (!activeScanId) return;
    searchDebounceTimer = setTimeout(() => {
      searchDebounceTimer = null;
      void loadPage(0, query);
    }, 200);
  }

  async function runScan() {
    const target = repoStore.captureTarget();
    if (!target) return;
    invalidateScanSession();
    const seq = ++scanSeq;
    loading = true;
    actionBanner = null;
    try {
      const res = await deadbranchScan(
        target.path,
        {
          days_threshold: minDays,
          merged_only: mergedOnly,
          check_squash: checkSquash,
          include_remote: !localOnly,
        },
        DEADBRANCH_PAGE_SIZE,
      );
      if (seq !== scanSeq) return;
      scanResult = res;
      scanTarget = target;
      activeScanId = res.scan_id || null;
      pageBranches = res.branches;
      totalMatching = res.total_matching;
      pageOffset = res.offset;
      pageLimit = res.limit || DEADBRANCH_PAGE_SIZE;
      hasMore = res.has_more;
      sessionExpired = false;

      // By default select the un-protected, non-worktree branches that are merged.
      // A gone upstream alone is not merged, so it is not pre-selected.
      selectedRefs = preselectMerged(res.branches);

      if (query.trim() && activeScanId) {
        await loadPage(0, query);
      }
    } catch (err: unknown) {
      if (seq !== scanSeq) return;
      actionBanner = {
        text: failure("scan", "branches", err),
        kind: "err",
      };
    } finally {
      if (seq === scanSeq) loading = false;
    }
  }

  async function loadBackups() {
    const target = repoStore.captureTarget();
    if (!target) return;
    const seq = ++backupsSeq;
    backupsLoading = true;
    try {
      const listed = await deadbranchListBackups(target.path);
      if (seq !== backupsSeq) return;
      backups = listed;
      backupsTarget = target;
      backupsError = null;
    } catch (err: unknown) {
      if (seq !== backupsSeq) return;
      backups = [];
      backupsTarget = target;
      // An unreadable list is not an empty one: the tab is where deleted
      // branches are recovered, so "no backups" must never stand in for it.
      // Recorded and redacted like every other panel's read failure, under
      // its own name: it opens from the palette, Hygiene, the branch list and
      // Overview's branch and tag cleanup, so no one surface owns it.
      backupsError = reportPanelError("branch-cleanup", err);
    } finally {
      if (seq === backupsSeq) backupsLoading = false;
    }
  }

  /**
   * Scan when the modal opens, or when the repository under it changes —
   * and at no other time.
   *
   * `$repoStore.currentPath` read here subscribed the effect to the whole
   * store, which publishes per commit-message keystroke and per ~6s status
   * poll: every publish rescanned and reset the reader's checkboxes to the
   * default selection. And `runScan` reads the filter state synchronously
   * before its first await, so those reads were tracked too — the filter
   * controls already rescan from their own `onchange`, so that was a second,
   * per-input scan. The path is a strictly-equal derived and the calls are
   * untracked, so only `isOpen` and the repository path drive this.
   */
  const scanRepoPath = $derived($currentRepoPath);
  $effect(() => {
    if (isOpen && scanRepoPath) {
      untrack(() => {
        invalidateScanSession();
        query = "";
        nonStandardExpanded = false;
        void runScan();
        void loadBackups();
      });
    } else if (!isOpen) {
      untrack(() => {
        cancelSearchDebounce();
      });
    }
  });

  function toggleBranch(fullRef: string) {
    const next = new Set(selectedRefs);
    if (next.has(fullRef)) {
      next.delete(fullRef);
    } else {
      next.add(fullRef);
    }
    selectedRefs = next;
  }

  function togglePageSelection() {
    const next = new Set(selectedRefs);
    if (allPageSelected) {
      for (const b of selectableOnPage) {
        next.delete(b.full_ref);
      }
    } else {
      for (const b of selectableOnPage) {
        next.add(b.full_ref);
      }
    }
    selectedRefs = next;
  }

  function clearSelection() {
    selectedRefs = new Set();
  }

  async function executeClean() {
    if (selectedRefs.size === 0 || actionInProgress) return;
    const target = liveTarget(scanTarget, "Couldn't clean the branches");
    if (!target) return;
    actionInProgress = true;
    actionBanner = null;
    const branchesToClean = Array.from(selectedRefs);

    try {
      const outcome = await repoStore.deadbranchClean(branchesToClean, forceDelete, createBackup, target);
      const res = outcome.output;
      if (!reportFailure(outcome, "Couldn't clean the branches") || !res) return;
      if (!showsHere(target, res.message, res.backup_path)) return;

      actionBanner = {
        text: res.message,
        kind: res.failed.length === 0 ? "ok" : "err",
        backupPath: res.backup_path ?? undefined,
      };

      if (res.deleted.length > 0) {
        invalidateScanSession();
        toastStore.info(cleanedToast(res.deleted.length, branchesToClean.length));
        await runScan();
        await loadBackups();
      }
    } catch (err: unknown) {
      actionBanner = {
        text: failure("clean", "branches", err),
        kind: "err",
      };
    } finally {
      actionInProgress = false;
    }
  }

  async function executeRestore(backupPath: string) {
    if (actionInProgress) return;
    const target = liveTarget(backupsTarget, "Couldn't restore the branches");
    if (!target) return;
    actionInProgress = true;
    actionBanner = null;
    try {
      const outcome = await repoStore.deadbranchRestore(backupPath, target);
      const res = outcome.output;
      if (!reportFailure(outcome, "Couldn't restore the branches") || !res) return;
      if (!showsHere(target, res.message, null)) return;
      actionBanner = {
        text: res.message,
        kind: res.failed.length === 0 ? "ok" : "err",
      };
      if (res.restored.length > 0) {
        invalidateScanSession();
        toastStore.info(`Restored ${plural(res.restored.length, "branch", "branches")}.`);
        await runScan();
      }
    } catch (err: unknown) {
      actionBanner = {
        text: failure("restore", "branches", err),
        kind: "err",
      };
    } finally {
      actionInProgress = false;
    }
  }
</script>

{#if isOpen}
  <!-- Backdrop -->
  <!-- Justified: the scrim is a pointer dismiss for the dialog. Escape and the close button are the keyboard path; the scrim itself is presentation, not a focus stop. -->
  <!-- svelte-ignore a11y_click_events_have_key_events -->
  <div
    class="gp-scrim bg-black/40 flex items-center justify-center p-4 select-none gp-gpu"
    style="z-index: {LAYERS.MODAL};"
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    onclick={onClose}
    role="presentation"
  >
    <!-- Card Container -->
    <!-- Justified: the click stops the scrim dismiss from firing when the pointer lands on the dialog. The dialog is focused by trapFocus; this handler activates nothing. -->
    <!-- svelte-ignore a11y_click_events_have_key_events a11y_no_noninteractive_element_interactions -->
    <div
      class="w-full max-w-4xl gp-card shadow-float rounded-2xl flex flex-col max-h-[85vh] overflow-hidden focus:outline-hidden gp-gpu"
      in:scale={cardScale()}
      out:scale={cardScaleOut()}
      onclick={(e) => e.stopPropagation()}
      use:trapFocus
      role="dialog"
      tabindex="-1"
      aria-modal="true"
      aria-labelledby="deadbranch-title"
    >
      <!-- Modal Header -->
      <div class="px-6 py-4 flex items-center justify-between bg-surfaceSecondary/40 shrink-0">
        <div class="flex items-center gap-3">
          <div class="w-8 h-8 rounded-lg bg-ok/10 text-ok flex items-center justify-center">
            <Trash2 size={16} />
          </div>
          <div>
            <h2 id="deadbranch-title" class="text-sm font-semibold text-textPrimary flex items-center gap-2">
              Clean stale branches
              <span class="gp-chip font-mono" data-tone="accent">deadbranch</span>
            </h2>
            <p class="text-xs text-textMuted mt-0.5">
              Safely identify and remove stale or merged Git branches with automatic backups and squash-merge detection.
            </p>
          </div>
        </div>

        <div class="flex items-center gap-2">
          <!-- Tab Navigation -->
          <div class="gp-segmented text-xs">
            <button
              type="button"
              class="gp-seg-btn"
              aria-pressed={activeTab === "clean"}
              data-active={activeTab === "clean" ? "true" : "false"}
              onclick={() => (activeTab = "clean")}
            >
              Scan & clean
            </button>
            <button
              type="button"
              class="gp-seg-btn flex items-center gap-1.5"
              aria-pressed={activeTab === "backups"}
              data-active={activeTab === "backups" ? "true" : "false"}
              onclick={() => (activeTab = "backups")}
            >
              <Archive size={12} />
              Backups ({backupsError ? "?" : backups.length})
            </button>
          </div>

          <button
            type="button"
            class="gp-icon-btn ml-2"
            onclick={onClose}
            aria-label="Close dialog"
          >
            <X size={16} />
          </button>
        </div>
      </div>

      <!-- Action Banner -->
      {#if actionBanner}
        <div
          class="gp-notice mx-0! mt-0! rounded-none! flex items-center justify-between"
          data-tone={actionBanner.kind === "ok" ? "ok" : "danger"}
          role={actionBanner.kind === "ok" ? "status" : "alert"}
        >
          <div class="flex items-center gap-2">
            {#if actionBanner.kind === 'ok'}
              <Check size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
            {:else}
              <AlertCircle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
            {/if}
            <span>{actionBanner.text}</span>
          </div>

          {#if actionBanner.backupPath}
            <button
              type="button"
              class="gp-btn shrink-0 ml-4"
              data-size="sm"
              onclick={() => void executeRestore(actionBanner!.backupPath!)}
            >
              Undo and restore branches
            </button>
          {/if}
        </div>
      {/if}

      {#if activeTab === "clean"}
        <!-- Scan Metrics Header -->
        <div class="grid grid-cols-4 gap-3 px-6 py-3 bg-surface text-xs shrink-0">
          <div class="flex flex-col">
            <span class="gp-label">Branches scanned</span>
            <span class="text-base font-semibold text-textPrimary mt-0.5 tabular-nums">
              {scanResult ? scanResult.total_scanned.toLocaleString() : "—"}
            </span>
            {#if scanResult}
              <span class="text-micro text-textMuted">
                {#if localOnly}
                  Local only{scanResult.remote_skipped_count > 0 ? ` · ${scanResult.remote_skipped_count.toLocaleString()} remote skipped` : ""}
                {:else}
                  Local + remote
                {/if}
              </span>
            {/if}
          </div>
          <div class="flex flex-col">
            <span class="gp-label">Stale (&gt;{minDays}d)</span>
            <span class="text-base font-semibold text-warn mt-0.5 tabular-nums">
              {scanResult ? scanResult.stale_count.toLocaleString() : "—"}
            </span>
          </div>
          <div class="flex flex-col">
            <span class="gp-label">Total merged</span>
            <span class="text-base font-semibold text-ok mt-0.5 tabular-nums">
              {scanResult ? scanResult.merged_count.toLocaleString() : "—"}
            </span>
          </div>
          <div class="flex flex-col">
            <span class="gp-label flex items-center gap-1.5">
              Squash-merged
              <span class="gp-chip font-mono" data-tone="neutral" title="Detected via git merge-tree">merge-tree</span>
            </span>
            <div class="flex items-baseline gap-2 mt-0.5">
              <span class="text-base font-semibold text-ok tabular-nums">
                {scanResult ? scanResult.squash_merged_count.toLocaleString() : "—"}
              </span>
              {#if scanResult && scanResult.unchecked_squash_count > 0}
                <span class="text-micro text-warn tabular-nums">
                  {scanResult.unchecked_squash_count.toLocaleString()} unchecked
                </span>
              {/if}
            </div>
          </div>
        </div>

        <!-- Filter Controls -->
        <div class="px-6 py-2.5 bg-surfaceSecondary/20 flex flex-wrap items-center gap-4 text-xs shrink-0">
          <!-- Search input -->
          <div class="relative flex-1 min-w-44">
            <Search size={13} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted" />
            <input
              type="text"
              bind:value={query}
              oninput={onQueryInput}
              placeholder="Search branches or authors…"
              aria-label="Search branches or authors"
              class="gp-field w-full pl-8"
            />
          </div>

          <!-- Days Number -->
          <div class="flex items-center gap-2">
            <span class="text-textMuted">Min age:</span>
            <input
              type="number"
              min="0"
              max="365"
              bind:value={minDays}
              onchange={() => void runScan()}
              aria-label="Minimum age in days"
              class="gp-field w-16 text-center"
            />
            <span class="text-textMuted">days</span>
          </div>

          <!-- Toggles -->
          <Checkbox
            label="Merged only"
            checked={mergedOnly}
            onchange={(next) => {
              mergedOnly = next;
              void runScan();
            }}
          />

          <span title="Use git merge-tree to check if changes were incorporated via GitHub/GitLab squash merge">
            <Checkbox
              label="Check squash-merges"
              checked={checkSquash}
              onchange={(next) => {
                checkSquash = next;
                void runScan();
              }}
            />
          </span>

          <Checkbox
            label="Local only"
            checked={localOnly}
            onchange={(next) => {
              localOnly = next;
              void runScan();
            }}
          />

          <button
            type="button"
            class="gp-btn ml-auto"
            data-size="sm"
            onclick={() => void runScan()}
            disabled={loading}
          >
            <RefreshCw size={12} class={loading ? "animate-spin text-accent" : ""} />
            <span>Rescan</span>
          </button>
        </div>

        <!-- Warnings, Expired Session Notice, and Non-Standard Refs Disclosure -->
        {#if sessionExpired || (scanResult && scanResult.warnings.length > 0) || (scanResult?.non_standard_refs && scanResult.non_standard_refs.total_refs > 0)}
          <div class="px-6 pt-2.5 pb-1 flex flex-col gap-1.5 bg-surface shrink-0">
            {#if sessionExpired}
              <div class="gp-notice mx-0! mt-0! flex items-center justify-between gap-3" data-tone="warn" role="alert">
                <div class="flex items-center gap-2 min-w-0">
                  <AlertTriangle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
                  <span>This scan session expired. Run a fresh scan to continue browsing pages.</span>
                </div>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  onclick={() => void runScan()}
                  disabled={loading}
                >
                  <RefreshCw size={12} />
                  <span>Rescan</span>
                </button>
              </div>
            {/if}

            {#if scanResult && scanResult.warnings.length > 0}
              <div class="gp-notice mx-0! mt-0! flex items-start gap-2" data-tone="warn" role="status">
                <AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
                <div class="flex flex-col gap-1 min-w-0">
                  {#each scanResult.warnings as warning, idx (idx)}
                    <span>{warning}</span>
                  {/each}
                </div>
              </div>
            {/if}

            {#if scanResult?.non_standard_refs && scanResult.non_standard_refs.total_refs > 0}
              {@const inv = scanResult.non_standard_refs}
              <div class="rounded-lg border border-border/35 bg-surfaceSecondary/30 overflow-hidden">
                <button
                  type="button"
                  class="w-full px-3 py-1.5 flex items-center justify-between gap-2 text-xs text-textMuted hover:text-textPrimary hover:bg-surfaceHover/40 transition-colors text-left"
                  aria-expanded={nonStandardExpanded}
                  onclick={() => (nonStandardExpanded = !nonStandardExpanded)}
                >
                  <span class="flex items-center gap-1.5 min-w-0 truncate">
                    {#if nonStandardExpanded}
                      <ChevronDown size={14} class="shrink-0" />
                    {:else}
                      <ChevronRight size={14} class="shrink-0" />
                    {/if}
                    <span class="truncate">
                      Non-standard refs ({inv.total_refs} read-only) · <span class="font-mono">{nonStandardSummaryText}</span>
                    </span>
                  </span>
                  <span class="text-micro shrink-0">{nonStandardExpanded ? "Hide" : "View"}</span>
                </button>

                {#if nonStandardExpanded}
                  <div class="px-3 pb-2.5 pt-2 bg-surface/60 flex flex-col gap-2 text-meta">
                    <p class="text-textMuted">
                      Read-only inventory of backup and tool refs. These namespaces are never deleted by branch cleanup.
                    </p>
                    <div class="max-h-36 overflow-y-auto flex flex-col gap-2">
                      {#each inv.namespaces as ns (ns.namespace)}
                        <div class="flex flex-col gap-1">
                          <div class="flex items-center justify-between text-xs">
                            <span class="font-mono font-medium text-textPrimary">{ns.namespace}/{"*"}</span>
                            <span class="text-textMuted tabular-nums">{ns.count} ref{ns.count === 1 ? "" : "s"}</span>
                          </div>
                          {#if ns.samples.length > 0}
                            <div class="pl-2 flex flex-col gap-0.5 font-mono text-micro text-textMuted">
                              {#each ns.samples as sample (sample.refname)}
                                <div class="flex items-center justify-between gap-2">
                                  <span class="truncate">{sample.refname}</span>
                                  <span class="shrink-0">{sample.object_id.slice(0, 7)}</span>
                                </div>
                              {/each}
                              {#if ns.truncated}
                                <span class="font-sans text-textMuted">Showing first {ns.samples.length} of {ns.count} refs</span>
                              {/if}
                            </div>
                          {/if}
                        </div>
                      {/each}
                    </div>
                  </div>
                {/if}
              </div>
            {/if}
          </div>
        {/if}

        <!-- Branch Table / List -->
        <div class="flex-1 overflow-y-auto min-h-60 max-h-96 flex flex-col gap-0.5">
          {#if loading}
            <div class="p-6" aria-busy="true">
              <Skeleton variant="tree-row" count={5} />
              <p class="mt-3 text-center text-xs text-textMuted">Scanning branches and squash-merges…</p>
            </div>
          {:else if !scanResult && actionBanner}
            <!-- A scan that could not run is not a clean repository: say it could not be determined. -->
            <div class="p-6">
              <div class="gp-notice mx-0! mt-0! flex items-center gap-2" data-tone="unknown" role="status">
                <AlertCircle size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
                <span class="min-w-0 flex-1">Couldn't scan branches, so none is shown as stale or clean.</span>
                <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void runScan()}>Rescan</button>
              </div>
            </div>
          {:else if pageBranches.length === 0}
            <EmptyState
              compact
              icon={Shield}
              title="No candidate stale branches found"
              hint={query.trim() ? "No scanned branches match your search query." : "Nothing in this repository matches the current filters."}
            />
          {:else}
            <!-- Table Header -->
            <div
              class="sticky top-0 bg-surfaceSecondary px-6 py-2 flex items-center gap-3 text-meta font-semibold text-textMuted"
              style="z-index: {LAYERS.STICKY};"
            >
              <span title="Select all on current page">
                <Checkbox
                  checked={allPageSelected}
                  indeterminate={somePageSelected}
                  onchange={togglePageSelection}
                  ariaLabel="Select all on current page"
                />
              </span>
              <span class="flex-1">Branch</span>
              <span class="w-32">Merge status</span>
              <span class="w-28">Age</span>
              <span class="w-36">Last commit author</span>
            </div>

            <div class={pageLoading ? "opacity-60 pointer-events-none transition-opacity" : ""}>
              {#each pageBranches as branch (branch.full_ref)}
                {@const isSelected = selectedRefs.has(branch.full_ref)}
                {@const badge = severityBadge(branch.severity)}
                {@const disabled = branch.is_protected || branch.is_current_or_worktree}

                <div
                  class="px-6 py-2.5 flex items-center gap-3 text-xs hover:bg-surfaceHover/50 transition-colors {disabled ? 'opacity-50 bg-surfaceSecondary/40' : ''}"
                >
                  <Checkbox
                    checked={isSelected}
                    {disabled}
                    onchange={() => toggleBranch(branch.full_ref)}
                    ariaLabel="Select {branch.short_name}"
                  />

                  <div class="flex-1 min-w-0">
                    <div class="flex items-center gap-2">
                      <GitBranch size={13} class="text-accent shrink-0" />
                      <span class="font-medium font-mono text-textPrimary truncate">{branch.name}</span>
                      {#if branch.is_remote}
                        <span class="gp-chip" data-tone="neutral">remote</span>
                      {/if}
                      {#if branch.is_protected}
                        <span class="gp-chip" data-tone="warn">protected</span>
                      {/if}
                      {#if branch.is_current_or_worktree}
                        <span class="gp-chip" data-tone="warn">worktree in-use</span>
                      {/if}
                      {#if branch.is_wip}
                        <span class="gp-chip" data-tone="info">WIP</span>
                      {/if}
                    </div>
                    {#if branch.last_summary}
                      <p class="text-meta text-textMuted truncate mt-0.5">{branch.last_summary}</p>
                    {/if}
                  </div>

                  <!-- Merge Status Column -->
                  <div class="w-32 shrink-0 flex items-center gap-1.5">
                    {#if branch.merged_by_tree}
                      <span class="gp-chip" data-tone="ok" title="All changes incorporated into trunk via squash/rebase merge">
                        <GitMerge size={10} />
                        Squash-merged
                      </span>
                    {:else if branch.is_merged}
                      <span class="gp-chip" data-tone="ok">
                        <Check size={10} />
                        Merged
                      </span>
                    {:else}
                      <span class="gp-chip" data-tone="warn">
                        Unmerged
                      </span>
                    {/if}
                    {#if branch.upstream_gone && !branch.is_merged}
                      <span class="gp-chip" data-tone="danger" title="The upstream was deleted, but nothing shows this branch's commits reached the default branch">
                        Upstream gone
                      </span>
                    {/if}
                  </div>

                  <!-- Age Column -->
                  <div class="w-28 shrink-0 flex items-center gap-1.5">
                    <span class="inline-flex items-center gap-1 px-2 py-0.5 rounded-full border text-micro font-medium {badge.bgClass} {badge.textClass} {badge.borderClass}">
                      <Clock size={10} />
                      {formatBranchAge(branch.age_days)}
                    </span>
                  </div>

                  <!-- Author Column -->
                  <div class="w-36 shrink-0 truncate text-textMuted">
                    {branch.last_author || "Unknown"}
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </div>

        <!-- Horizontal Pagination Bar -->
        {#if scanResult && !loading}
          <div class="px-6 py-2 bg-surfaceSecondary/20 flex items-center justify-between text-xs text-textMuted shrink-0">
            <span class="tabular-nums">
              {#if totalMatching === 0}
                Showing 0 of 0 matching branches
              {:else}
                Showing {rangeStart.toLocaleString()}-{rangeEnd.toLocaleString()} of {totalMatching.toLocaleString()} matching {totalMatching === 1 ? "branch" : "branches"}
              {/if}
            </span>
            <div class="flex items-center gap-2">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => void loadPage(Math.max(0, pageOffset - pageLimit))}
                disabled={pageOffset === 0 || pageLoading || !activeScanId}
              >
                Previous
              </button>
              <span class="px-2 text-textPrimary tabular-nums">
                Page {currentPage} of {totalPages}
              </span>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                onclick={() => void loadPage(pageOffset + pageLimit)}
                disabled={!hasMore || pageLoading || !activeScanId}
              >
                Next
              </button>
            </div>
          </div>
        {/if}

        <!-- Footer / Clean Execution Bar -->
        <div class="px-6 py-4 bg-surfaceSecondary/40 flex items-center justify-between gap-4 text-xs shrink-0">
          <div class="flex items-center gap-4">
            <Checkbox
              label="Create backup file before deletion"
              checked={createBackup}
              onchange={(next) => (createBackup = next)}
            />

            <Checkbox
              label="Force delete (-D)"
              description="Bypass git's -d refusal for unmerged branches."
              checked={forceDelete}
              onchange={(next) => (forceDelete = next)}
            />
          </div>

          <div class="flex items-center gap-3 shrink-0">
            <div class="flex items-center gap-2">
              <span class="text-textMuted font-medium tabular-nums whitespace-nowrap">
                {selectedRefs.size.toLocaleString()} selected across all pages
              </span>
              {#if selectedRefs.size > 0}
                <button
                  type="button"
                  class="text-accent hover:underline font-medium"
                  onclick={clearSelection}
                >
                  Clear
                </button>
              {/if}
            </div>

            <button
              type="button"
              class="gp-btn"
              data-variant="danger"
              data-size="md"
              onclick={() => void executeClean()}
              disabled={selectedRefs.size === 0 || actionInProgress}
            >
              <Trash2 size={13} />
              <span>{actionInProgress ? "Cleaning…" : `Clean selected (${selectedRefs.size})`}</span>
            </button>
          </div>
        </div>

      {:else}
        <!-- Backups List View -->
        <div class="flex-1 overflow-y-auto min-h-72 p-6 flex flex-col gap-1">
          {#if backupsError}
            <div role="alert" class="gp-notice mx-0! mt-0! flex flex-col items-center justify-center gap-2 py-8 text-center" data-tone="unknown">
              <AlertCircle size={24} style="color: var(--gp-notice-ink)" aria-hidden="true" />
              <p class="text-sm font-medium text-textPrimary">Couldn't read branch backups.</p>
              <p class="text-xs text-textMuted break-words max-w-md">{backupsError}</p>
              <button type="button" class="gp-btn mt-1" data-size="sm" disabled={backupsLoading} onclick={() => void loadBackups()}>
                <RefreshCw size={12} class={backupsLoading ? "animate-spin" : ""} /> {backupsLoading ? "Trying again…" : "Try again"}
              </button>
            </div>
          {:else if backups.length === 0}
            <EmptyState
              compact
              icon={Archive}
              title="No branch backups found"
              hint="Backups are created whenever branches are cleaned with the backup option on."
            />
          {:else}
            <div class="mb-4">
              <h3 class="text-xs font-semibold text-textPrimary">Saved branch backups</h3>
              <p class="text-meta text-textMuted">Backups contain exact branch tips and SHAs for instant restoration.</p>
            </div>

            {#each backups as b (b.path)}
              <div class="py-3 flex items-center justify-between gap-4">
                <div class="flex items-center gap-3 min-w-0">
                  <div class="w-8 h-8 rounded-lg bg-surfaceHover flex items-center justify-center text-accent shrink-0">
                    <Archive size={14} />
                  </div>
                  <div class="min-w-0">
                    <p class="text-xs font-medium text-textPrimary flex items-center gap-2">
                      <span>{b.filename}</span>
                      <span class="gp-chip" data-tone="neutral">
                        {b.branch_count} branch{b.branch_count === 1 ? "" : "es"}
                      </span>
                    </p>
                    <p class="text-meta text-textMuted truncate mt-0.5">
                      Created {formatBackupTimestamp(b.timestamp)} · <span class="font-mono">{b.path}</span>
                    </p>
                  </div>
                </div>

                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  onclick={() => void executeRestore(b.path)}
                  disabled={actionInProgress}
                >
                  <RotateCcw size={12} class="text-accent" />
                  <span>Restore all</span>
                </button>
              </div>
            {/each}
          {/if}
        </div>
      {/if}
    </div>
  </div>
{/if}
