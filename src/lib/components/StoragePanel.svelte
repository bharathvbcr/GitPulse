<script lang="ts">
  import { keyedList } from "../ui/eachKeys";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";
  import ListPreviewToggle from "./ListPreviewToggle.svelte";
  import { commitGraphHint } from "../health/commitGraph";
  import { untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { manviFocusHint } from "../ui/manviFocus";
  import { openManviFocus } from "../ui/openManviFocus";
  import {
    HardDrive,
    RefreshCw,
    Clipboard,
    AlertTriangle,
    Trash2,
    GitBranch,
    Boxes,
    Clock,
    Sparkles,
    FolderTree,
  } from "@lucide/svelte";
  import type { StorageReport } from "../storage/types";
  import { storageMetric } from "../metrics/repoMetrics";
  import { describeStaleness, type MetricSnapshot } from "../metrics/freshness";
  import { createCopyFlash } from "../desktop/clipboard";
  import PageHeader from "./PageHeader.svelte";
  import PageBody from "./PageBody.svelte";
  import Skeleton from "./Skeleton.svelte";
  import EmptyState from "./EmptyState.svelte";
  import { describeFailure, unknownState } from "../ui/copy/describeFailure";
  import HygienePanel from "./HygienePanel.svelte";
  import CommitGraphWrite from "./CommitGraphWrite.svelte";
  import StaleWorktrees from "./StaleWorktrees.svelte";
  import TuningApply from "./TuningApply.svelte";
  import { identityKey, isCaseInsensitiveFs } from "../repos/paths";
  import type { ArtifactDir } from "../storage/types";
  import {
    deltaClass,
    formatAge,
    formatDelta,
    formatSnapshotTime,
    humanBytes,
    pctOf,
  } from "../storage/format";
  import { worktreeCountText, worktreeSizeText } from "../storage/worktreeSize";
  import {
    clearRepoHistory,
    deltaOver,
    deltaVsPrevious,
    historyFor,
    loadHistory,
    recordSnapshot,
    saveHistory,
    type StorageHistoryMap,
    type StorageSnapshot,
  } from "../storage/history";
  import type { StorageLike } from "../repos/persist";

  let report = $state<StorageReport | null>(null);
  /**
   * Which long lists the reader expanded. Each opens on its first
   * LIST_PREVIEW_ROWS rows and collapses again for the next repository; the
   * headings keep the scan's own counts.
   */
  const COLLAPSED_LISTS = {
    gaps: false,
    reclaim: false,
    artifacts: false,
    largest: false,
    worktrees: false,
  };
  let expandedLists = $state({ ...COLLAPSED_LISTS });
  let listsFor = "";
  /** The header's one line: what the scan found, in three totals. */
  const summary = $derived(
    report
      ? `${humanBytes(report.totals.grand_bytes)} total · ${humanBytes(report.totals.git_dir_bytes)} git · ${humanBytes(report.totals.build_artifacts_bytes + report.totals.cache_artifacts_bytes)} artifacts`
      : undefined,
  );
  let loading = $state(false);
  let errorMsg = $state<string | null>(null);
  let staleNote = $state<string | null>(null);
  let copied = $state(false);

  // Bump counter for the persisted-history derive. The next value is kept in a
  // plain `let` so bumping never READS the reactive one: applySnapshot runs
  // inside the storage subscription, which delivers its current snapshot
  // synchronously from the $effect that registered it, and a `historyVersion
  // += 1` there made that effect depend on state it writes — the effect then
  // re-invalidated itself until Svelte aborted with
  // effect_update_depth_exceeded and the pane crashed.
  let historySeq = 0;
  let historyVersion = $state(0);

  function bumpHistory() {
    historyVersion = ++historySeq;
  }

  // The last measurement whose snapshot was written to usage history. Keyed on
  // the measurement time so re-renders of the same scan do not append a
  // duplicate point to the sparkline.
  let recordedAt: number | null = null;
  const copyFlash = createCopyFlash((value) => (copied = value));

  /** Injected for tests; the app uses localStorage when available. */
  let storageOverride: StorageLike | null | undefined = undefined;

  function persistentStorage(): StorageLike | null {
    if (storageOverride !== undefined) return storageOverride;
    try {
      return typeof localStorage === "undefined" ? null : localStorage;
    } catch {
      return null;
    }
  }

  function repoKey(path: string): string {
    return identityKey(path, { caseInsensitive: isCaseInsensitiveFs() });
  }

  function readHistory(): StorageHistoryMap {
    return loadHistory(persistentStorage());
  }

  /**
   * Rescan on demand.
   *
   * Forced, so it always does something: the metric's cost floor exists to stop
   * a file-watcher storm from pinning a 20-second tree walk, not to ignore the
   * user.
   */
  async function scan(path?: string) {
    const repoPath = path ?? $repoStore.currentPath;
    if (!repoPath) return;
    await storageMetric.refresh(repoPath, { force: true });
  }

  /**
   * Mirrors one metric snapshot into local view state.
   *
   * `value` and `stale` are read together on purpose: a failed refresh keeps
   * the last report so the panel does not blank out, and `staleNote` is what
   * stops that retained report from reading as a current measurement.
   */
  function applySnapshot(repoPath: string, snap: MetricSnapshot<StorageReport>) {
    if (repoPath !== listsFor) {
      listsFor = repoPath;
      expandedLists = { ...COLLAPSED_LISTS };
    }
    report = snap.value;
    loading = snap.state === "loading";
    errorMsg = snap.state === "failed" && snap.value === null ? snap.error : null;
    staleNote = describeStaleness(snap, Date.now());
    if (snap.state === "failed" && snap.value !== null && snap.error) {
      // A refresh failed but a previous report survives: report the failure as
      // staleness rather than replacing the panel with an error page.
      staleNote = snap.error;
    }
    if (snap.value && snap.measuredAt !== null && snap.measuredAt !== recordedAt) {
      recordedAt = snap.measuredAt;
      const map = recordSnapshot(readHistory(), repoKey(repoPath), toSnapshot(snap.value));
      saveHistory(persistentStorage(), map);
      bumpHistory();
    }
  }

  function toSnapshot(next: StorageReport): StorageSnapshot {
    return {
      t: Math.max(1, next.generated_at_epoch_secs * 1000 || Date.now()),
      grand: next.totals.grand_bytes,
      git: next.totals.git_dir_bytes,
      build: next.totals.build_artifacts_bytes,
      cache: next.totals.cache_artifacts_bytes,
    };
  }

  let series = $derived.by(() => {
    void historyVersion;
    const path = $repoStore.currentPath;
    if (!path) return [] as StorageSnapshot[];
    return historyFor(readHistory(), repoKey(path));
  });

  let lastDelta = $derived(deltaVsPrevious(series));
  let weekDelta = $derived(deltaOver(series, 7 * 24 * 60 * 60 * 1000));

  // ---- Derived report slices -------------------------------------------

  let otherWorktreeBytes = $derived.by(() => {
    const current = report;
    if (!current) return 0;
    const { worktree_bytes, build_artifacts_bytes, cache_artifacts_bytes } = current.totals;
    return Math.max(0, worktree_bytes - build_artifacts_bytes - cache_artifacts_bytes);
  });

  interface Segment {
    label: string;
    bytes: number;
    class: string;
  }

  let segments = $derived.by(() => {
    const current = report;
    if (!current) return [] as Segment[];
    return [
      { label: "Git data", bytes: current.totals.git_dir_bytes, class: "bg-accent" },
      {
        label: "Build output",
        bytes: current.totals.build_artifacts_bytes,
        class: "bg-warn",
      },
      { label: "Caches", bytes: current.totals.cache_artifacts_bytes, class: "bg-info" },
      { label: "Other files", bytes: otherWorktreeBytes, class: "bg-ok" },
    ].filter((s) => s.bytes > 0) as Segment[];
  });

  let commitGraph = $derived(commitGraphHint(report?.commit_graph));
  // The headline is built from the action alone; the metric's error text is the reason.
  let failure = $derived(
    errorMsg ? describeFailure({ verb: "scan", object: "disk usage" }, errorMsg) : null,
  );
  let hygieneGaps = $derived.by(() => {
    const current = report;
    if (!current) return [] as ArtifactDir[];
    return current.artifacts.filter(
      (a) => a.unignored || a.tracked_files > 0 || a.checks_unexamined || !a.scan_complete,
    );
  });

  function artifactBar(bytes: number): number {
    const max = report?.artifacts[0]?.bytes ?? 1;
    return pctOf(bytes, max);
  }

  // ---- History sparkline ------------------------------------------------

  let sparkPoints = $derived.by(() => {
    const points = series;
    if (points.length < 2) return "";
    const width = 100;
    const height = 28;
    const minT = points[0].t;
    const maxT = points[points.length - 1].t;
    const spanT = Math.max(1, maxT - minT);
    let minV = Number.POSITIVE_INFINITY;
    let maxV = Number.NEGATIVE_INFINITY;
    for (const p of points) {
      minV = Math.min(minV, p.grand);
      maxV = Math.max(maxV, p.grand);
    }
    const spanV = Math.max(1, maxV - minV);
    return points
      .map((p, i) => {
        const x = i === 0 ? 0 : ((p.t - minT) / spanT) * width;
        const y = height - ((p.grand - minV) / spanV) * (height - 2) - 1;
        return `${x.toFixed(2)},${y.toFixed(2)}`;
      })
      .join(" ");
  });

  function clearHistory() {
    const path = $repoStore.currentPath;
    if (!path) return;
    saveHistory(persistentStorage(), clearRepoHistory(readHistory(), repoKey(path)));
    bumpHistory();
  }

  // ---- Copy-as-text ------------------------------------------------------

  function renderedReport(): string | null {
    const current = report;
    if (!current) return null;
    const lines: string[] = [];
    lines.push(`Storage report — ${current.repo_path}`);
    lines.push(
      `Scanned ${formatSnapshotTime(current.generated_at_epoch_secs * 1000)} in ${current.scan.elapsed_ms} ms${current.scan.truncated ? " (TRUNCATED)" : ""}`,
    );
    lines.push("");
    lines.push(`Total: ${humanBytes(current.totals.grand_bytes)}`);
    lines.push(`  Git data:     ${humanBytes(current.totals.git_dir_bytes)}`);
    lines.push(`  Build output: ${humanBytes(current.totals.build_artifacts_bytes)}`);
    lines.push(`  Caches:       ${humanBytes(current.totals.cache_artifacts_bytes)}`);
    lines.push(`  Other files:  ${humanBytes(otherWorktreeBytes)}`);
    lines.push("");
    lines.push("Git internals:");
    lines.push(
      `  packfiles: ${humanBytes(current.git.pack_bytes)} in ${current.git.pack_file_count} pack(s)`,
    );
    lines.push(
      `  loose objects: ${humanBytes(current.git.loose_bytes)} (${current.git.loose_object_count})${current.git.gc_recommended ? " — git gc recommended" : ""}`,
    );
    lines.push(`  reflogs: ${humanBytes(current.git.reflog_bytes)}`);
    if (current.git.lfs_bytes > 0) lines.push(`  LFS: ${humanBytes(current.git.lfs_bytes)}`);
    if (current.git.modules_bytes > 0)
      lines.push(`  submodules (.git/modules): ${humanBytes(current.git.modules_bytes)}`);
    if (current.git.worktrees_admin_bytes > 0)
      lines.push(`  worktree admin: ${humanBytes(current.git.worktrees_admin_bytes)}`);
    lines.push(`  index: ${humanBytes(current.git.index_bytes)}`);
    lines.push(`  other: ${humanBytes(current.git.other_bytes)}`);
    if (current.artifacts.length > 0) {
      lines.push("");
      lines.push("Build & cache directories:");
      for (const a of current.artifacts) {
        const flags = [
          a.checks_unexamined ? "NOT CHECKED" : a.unignored ? "NOT IGNORED" : null,
          a.scan_complete ? null : "NOT READ IN FULL",
          a.tracked_files > 0 ? `${a.tracked_files} tracked` : null,
        ]
          .filter(Boolean)
          .join(", ");
        lines.push(`  ${a.path}: ${humanBytes(a.bytes)} [${a.kind}]${flags ? ` (${flags})` : ""}`);
      }
    }
    if (current.largest_files.length > 0) {
      lines.push("");
      lines.push("Largest working-tree files:");
      for (const f of current.largest_files) lines.push(`  ${f.path}: ${humanBytes(f.bytes)}`);
    }
    if (current.worktrees.length > 0) {
      lines.push("");
      lines.push("Linked worktrees:");
      for (const w of current.worktrees) {
        lines.push(`  ${w.name} (${w.branch ?? "detached"}): ${worktreeSizeText(w)}`);
      }
    }
    lines.push("");
    lines.push(
      `Branches: ${current.branches.local_count} local, ${current.branches.remote_tracking_count} remote-tracking; ${current.branches.merged_stale_count} merged-stale, ${current.branches.gone_upstream_count} upstream-gone`,
    );
    if (series.length >= 2) {
      lines.push("");
      for (const [label, delta] of [
        ["since previous scan", lastDelta],
        ["past week", weekDelta],
      ] as const) {
        if (delta) lines.push(`${label}: ${formatDelta(delta.bytes)}`);
      }
    }
    return lines.join("\n");
  }

  async function copyReport() {
    const text = renderedReport();
    if (!text) return;
    await copyFlash.copy(text);
  }

  function openManviCleanup() {
    // Names the card, not just the view: branch and tag cleanup is a
    // collapsed disclosure on Overview, below the joined rows.
    openManviFocus("cleanup");
  }

  $effect(() => {
    return () => {
      copyFlash.dispose();
    };
  });

  // One subscription per repository. The metric measures once however many
  // panels are watching, revalidates when the watcher reports a change, and
  // hands back the last known report immediately on a remount. Keyed on the
  // repository alone, so the store's other publishes do not resubscribe.
  $effect(() => {
    const path = $currentRepoPath;
    if (!path) {
      report = null;
      errorMsg = null;
      staleNote = null;
      loading = false;
      recordedAt = null;
      return;
    }
    recordedAt = null;
    return untrack(() => storageMetric.subscribe(path, (snap) => applySnapshot(path, snap)));
  });
</script>

<div class="flex-1 flex flex-col bg-background h-full text-xs font-sans overflow-hidden">
  <PageHeader title="Storage" description={summary}>
    {#snippet meta()}
      {#if report}
        {#if report.scan.truncated}
          <span class="gp-chip shrink-0" data-tone="warn" data-kind="label">Partial scan</span>
        {/if}
        {#if staleNote && !report.scan.truncated}
          <!--
            A retained report from before the last change must not read as a
            current measurement. This badge is the difference between the two.
          -->
          <span class="gp-chip shrink-0" data-tone="warn" data-kind="label" title={staleNote}>
            {loading ? "Rescanning" : "Out of date"}
          </span>
        {/if}
      {/if}
    {/snippet}
    {#snippet actions()}
      {#if report}
        <button
          type="button"
          onclick={copyReport}
          class="gp-btn"
          data-size="sm"
          title="Copy the full storage report as text"
        >
          <Clipboard size={13} />
          {copied ? "Copied" : "Copy report"}
        </button>
      {/if}
      <button
        type="button"
        onclick={() => scan()}
        class="gp-btn"
        data-size="sm"
        title="Rescan disk usage"
      >
        <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
        Rescan
      </button>
    {/snippet}
  </PageHeader>

  <PageBody>
    {#if loading && !report}
      <div class="space-y-4">
        <div class="grid grid-cols-2 @2xl:grid-cols-4 gap-2">
          <Skeleton variant="card" count={4} />
        </div>
        <div class="space-y-2 pt-2">
          <Skeleton variant="text" count={5} height="2rem" />
        </div>
      </div>
    {:else if errorMsg && failure}
      <div class="gp-notice" data-tone="danger" role="alert">
        <AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
        <div class="min-w-0 flex-1">
          <p class="font-medium">{failure.headline}</p>
          {#if failure.detail}
            <p class="mt-1 text-textMuted wrap-break-word">{failure.detail}</p>
          {/if}
        </div>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => scan()}>
          {failure.retryLabel}
        </button>
      </div>
    {:else if report}
      <!-- Overview -->
      <section class="space-y-3">
        <div class="grid grid-cols-2 @2xl:grid-cols-4 gap-2">
          <div class="gp-card p-3">
            <div class="gp-label">Total</div>
            <div class="text-base font-semibold text-textPrimary">
              {humanBytes(report.totals.grand_bytes)}
            </div>
          </div>
          <div class="gp-card p-3">
            <div class="gp-label">Git data</div>
            <div class="text-base font-semibold text-textPrimary">
              {humanBytes(report.totals.git_dir_bytes)}
            </div>
          </div>
          <div class="gp-card p-3">
            <div class="gp-label">Build + caches</div>
            <div class="text-base font-semibold text-warn">
              {humanBytes(
                report.totals.build_artifacts_bytes + report.totals.cache_artifacts_bytes,
              )}
            </div>
          </div>
          <div class="gp-card p-3">
            <div class="gp-label">Reclaimable hints</div>
            <div class="text-base font-semibold text-textPrimary">
              {hygieneGaps.length}{report.git.gc_recommended ? "+gc" : ""}
            </div>
          </div>
        </div>

        <div class="gp-card p-3 space-y-2">
          <h3 class="gp-label">Where the bytes are</h3>
          <div class="h-3 w-full rounded-full overflow-hidden flex bg-surfaceHover">
            {#each segments as segment (segment.label)}
              <div
                class={segment.class}
                style="width: {pctOf(segment.bytes, report.totals.grand_bytes).toFixed(2)}%"
              ></div>
            {/each}
          </div>
          <div class="flex flex-wrap gap-x-4 gap-y-1 text-meta text-textMuted">
            {#each segments as segment (segment.label)}
              <span class="inline-flex items-center gap-1.5">
                <span class="inline-block h-2 w-2 rounded-sm {segment.class}"></span>
                {segment.label}
                <span class="font-mono text-textSecondary">{humanBytes(segment.bytes)}</span>
                <span>({pctOf(segment.bytes, report.totals.grand_bytes).toFixed(0)}%)</span>
              </span>
            {/each}
          </div>
        </div>
      </section>

      <!-- Hygiene gaps -->
      {#if hygieneGaps.length > 0}
        <section class="gp-page-section">
          <h3 class="gp-label flex items-center gap-1.5">
            <AlertTriangle size={11} class="text-warn" />
            Hygiene gaps ({hygieneGaps.length})
          </h3>
          {#each previewSlice(hygieneGaps, expandedLists.gaps, LIST_PREVIEW_ROWS) as artifact (artifact.path)}
            <div class="gp-notice" data-tone="warn">
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-2">
                  <span class="font-mono text-textPrimary truncate">{artifact.path}</span>
                  <span class="gp-chip shrink-0 capitalize" data-tone="neutral" data-kind="label">
                    {artifact.kind}
                  </span>
                  {#if artifact.checks_unexamined}
                    <span class="gp-chip shrink-0" data-tone="warn" data-kind="label">
                      Not checked
                    </span>
                  {:else if artifact.unignored}
                    <span class="gp-chip shrink-0" data-tone="warn" data-kind="label">
                      Not ignored
                    </span>
                  {/if}
                  {#if !artifact.scan_complete}
                    <span class="gp-chip shrink-0" data-tone="warn" data-kind="label">
                      Not read in full
                    </span>
                  {/if}
                  {#if artifact.tracked_files > 0}
                    <span class="gp-chip shrink-0" data-tone="danger" data-kind="label">
                      {artifact.tracked_files} file{artifact.tracked_files === 1 ? "" : "s"} committed
                    </span>
                  {/if}
                  <span class="ml-auto font-mono text-textMuted">{humanBytes(artifact.bytes)}</span>
                </div>
                {#if artifact.checks_unexamined}
                  <p class="mt-1 text-meta text-textMuted">
                    Git did not answer whether this directory is ignored or tracked, so it is not
                    treated as disposable.
                  </p>
                {:else if !artifact.scan_complete}
                  <p class="mt-1 text-meta text-textMuted">
                    The walk did not reach the end of this directory, so its size is a floor and
                    what the rest of it holds is unknown.
                  </p>
                {:else if artifact.unignored}
                  <p class="mt-1 text-meta text-textMuted">
                    No ignore rule covers this directory — it shows up in every status listing and
                    can slip into commits.
                  </p>
                {:else}
                  <p class="mt-1 text-meta text-textMuted">
                    Ignored today, but committed copies stay in history forever. Removing them needs
                    a history rewrite.
                  </p>
                {/if}
              </div>
            </div>
          {/each}
          <ListPreviewToggle
            total={hygieneGaps.length}
            noun="hygiene gaps"
            bind:expanded={expandedLists.gaps}
          />
        </section>
      {/if}

      <!-- Git internals -->
      <section class="gp-page-section">
        <h3 class="gp-label flex items-center gap-1.5">
          <FolderTree size={11} />
          Git internals · {humanBytes(report.git.total_bytes)}
        </h3>
        <div class="gp-card overflow-hidden">
          <table class="w-full text-left">
            <tbody>
              <tr class="even:bg-surfaceHover/40">
                <td class="px-3 py-1.5 text-textPrimary">Packfiles</td>
                <td class="px-3 py-1.5 font-mono text-textSecondary">
                  {humanBytes(report.git.pack_bytes)}
                </td>
                <td class="px-3 py-1.5 font-mono text-textMuted">
                  {report.git.pack_file_count} pack(s)
                </td>
              </tr>
              <tr class="even:bg-surfaceHover/40">
                <td class="px-3 py-1.5 text-textPrimary">
                  Loose objects
                  {#if report.git.gc_recommended}
                    <span class="gp-chip ml-1" data-tone="warn" data-kind="label">
                      git gc advised
                    </span>
                  {/if}
                </td>
                <td class="px-3 py-1.5 font-mono text-textSecondary">
                  {humanBytes(report.git.loose_bytes)}
                </td>
                <td class="px-3 py-1.5 font-mono text-textMuted">
                  {report.git.loose_object_count} object(s)
                </td>
              </tr>
              <tr class="even:bg-surfaceHover/40">
                <td class="px-3 py-1.5 text-textPrimary">Reflogs</td>
                <td class="px-3 py-1.5 font-mono text-textSecondary">
                  {humanBytes(report.git.reflog_bytes)}
                </td>
                <td class="px-3 py-1.5 font-mono text-textMuted">grows until expired</td>
              </tr>
              {#if report.git.lfs_bytes > 0}
                <tr class="even:bg-surfaceHover/40">
                  <td class="px-3 py-1.5 text-textPrimary">Git LFS</td>
                  <td class="px-3 py-1.5 font-mono text-textSecondary">
                    {humanBytes(report.git.lfs_bytes)}
                  </td>
                  <td></td>
                </tr>
              {/if}
              {#if report.git.modules_bytes > 0}
                <tr class="even:bg-surfaceHover/40">
                  <td class="px-3 py-1.5 text-textPrimary">Submodules (.git/modules)</td>
                  <td class="px-3 py-1.5 font-mono text-textSecondary">
                    {humanBytes(report.git.modules_bytes)}
                  </td>
                  <td></td>
                </tr>
              {/if}
              {#if report.git.worktrees_admin_bytes > 0}
                <tr class="even:bg-surfaceHover/40">
                  <td class="px-3 py-1.5 text-textPrimary">Linked-worktree admin</td>
                  <td class="px-3 py-1.5 font-mono text-textSecondary">
                    {humanBytes(report.git.worktrees_admin_bytes)}
                  </td>
                  <td></td>
                </tr>
              {/if}
              <tr class="even:bg-surfaceHover/40">
                <td class="px-3 py-1.5 text-textPrimary">Index</td>
                <td class="px-3 py-1.5 font-mono text-textSecondary">
                  {humanBytes(report.git.index_bytes)}
                </td>
                <td></td>
              </tr>
              <tr class="even:bg-surfaceHover/40">
                <td class="px-3 py-1.5 text-textPrimary">Other (.git)</td>
                <td class="px-3 py-1.5 font-mono text-textSecondary">
                  {humanBytes(report.git.other_bytes)}
                </td>
                <td class="px-3 py-1.5 font-mono text-textMuted">hooks, info, temp objects</td>
              </tr>
            </tbody>
          </table>
        </div>
        {#if commitGraph}
          <!-- The hint itself is display text; the confirmed, gated write is CommitGraphWrite below. -->
          <div
            class="gp-card p-3 space-y-1"
            data-testid="commit-graph-hint"
            data-tone={commitGraph.tone}
          >
            <div
              class="text-meta font-semibold {commitGraph.tone === 'advice'
                ? 'text-warn'
                : 'text-textSecondary'}"
            >
              {commitGraph.title}
            </div>
            <p class="text-meta text-textMuted">{commitGraph.detail}</p>
            {#if commitGraph.command}
              <p class="text-meta text-textMuted">Run this in the repository to build one:</p>
              <code
                class="block select-all font-mono text-meta text-textPrimary"
                data-testid="commit-graph-command"
              >
                {commitGraph.command}
              </code>
            {/if}
          </div>
        {/if}
        {#key report.repo_path}
          <CommitGraphWrite
            report={report.commit_graph}
            repoPath={report.repo_path}
            onwritten={() => scan(report?.repo_path)}
          />
        {/key}
        {#key report.repo_path}
          <TuningApply
            advice={report.tuning}
            repoPath={report.repo_path}
            onapplied={() => scan(report?.repo_path)}
          />
        {/key}
      </section>

      <!--
        Reclaim audit.

        The sections below this one report sizes; this one reports decisions.
        Its headline deliberately counts only bytes that were MEASURED and are
        SAFE to delete: estimates (a repack's saving depends on the content)
        and items needing a human (committed output, the reflog, a large file
        that may be someone's dataset) are carried as separate figures rather
        than folded into a number the repository cannot actually deliver.
      -->
      {#if report.reclaim.length > 0}
        <section class="gp-page-section">
          <h3 class="gp-label flex items-center gap-1.5">
            <Trash2 size={11} />
            Reclaim audit ({report.reclaim_summary.item_count})
          </h3>
          <div class="flex flex-wrap items-baseline gap-x-4 gap-y-1 text-xs">
            <span class="text-textPrimary font-semibold">
              {humanBytes(report.reclaim_summary.reclaimable_bytes)} safely recoverable
            </span>
            {#if report.reclaim_summary.estimated_bytes > 0}
              <span class="text-textMuted">
                up to {humanBytes(report.reclaim_summary.estimated_bytes)} more, estimated
              </span>
            {/if}
            {#if report.reclaim_summary.needs_review_bytes > 0}
              <span class="text-textMuted">
                {humanBytes(report.reclaim_summary.needs_review_bytes)} needs review
              </span>
            {/if}
            {#if report.reclaim_summary.partial}
              <span class="text-warn"> scan was cut short — this is a floor, not a total </span>
            {/if}
          </div>
          <div class="space-y-1">
            {#each keyedList( previewSlice(report.reclaim, expandedLists.reclaim, LIST_PREVIEW_ROWS), (item) => JSON.stringify( [item.category, item.label] ) ) as { item, key: renderKey } (renderKey)}
              <div class="rounded-xl bg-surface px-3 py-2 space-y-1">
                <div class="flex items-baseline justify-between gap-3">
                  <span class="font-mono text-textPrimary truncate" title={item.label}>
                    {item.label}
                  </span>
                  <span class="shrink-0 text-textMuted">
                    {item.bytes > 0 ? humanBytes(item.bytes) : "—"}
                    {#if item.confidence === "estimated"}
                      <span class="text-micro">est.</span>
                    {/if}
                  </span>
                </div>
                <div class="text-textMuted">{item.detail}</div>
                <div class="flex flex-wrap items-center gap-2">
                  <code class="text-meta text-accent">{item.action}</code>
                  {#if item.safety === "needs_review"}
                    <span class="gp-chip" data-tone="warn" data-kind="label">Needs review</span>
                  {/if}
                </div>
                {#if item.blocked_reason}
                  <div class="text-warn">{item.blocked_reason}</div>
                {/if}
              </div>
            {/each}
          </div>
          <ListPreviewToggle
            total={report.reclaim.length}
            noun="reclaim candidates"
            bind:expanded={expandedLists.reclaim}
          />
        </section>
      {/if}

      {#key report.repo_path}
        <HygienePanel {report} onchanged={() => scan(report?.repo_path)} />
      {/key}

      <!-- Build & cache dirs -->
      {#if report.artifacts.length > 0}
        <section class="gp-page-section">
          <h3 class="gp-label flex items-center gap-1.5">
            <Boxes size={11} />
            Build &amp; cache directories ({report.artifacts.length})
          </h3>
          <div class="space-y-1">
            {#each previewSlice(report.artifacts, expandedLists.artifacts, LIST_PREVIEW_ROWS) as artifact (artifact.path)}
              <div class="flex items-center gap-2 px-3 py-1.5 rounded-xl bg-surface">
                <span class="font-mono text-textPrimary truncate max-w-[40%]" title={artifact.path}>
                  {artifact.path}
                </span>
                <div class="flex-1 h-1.5 rounded-full bg-surfaceHover overflow-hidden min-w-16">
                  <div
                    class={artifact.kind === "build" ? "bg-warn" : "bg-info"}
                    style="width: {artifactBar(artifact.bytes).toFixed(1)}%"
                  ></div>
                </div>
                <span class="font-mono text-textSecondary w-20 text-right">
                  {humanBytes(artifact.bytes)}
                </span>
                {#if artifact.checks_unexamined}<span
                    title="Git did not answer whether this directory is ignored or tracked"
                  >
                    <AlertTriangle size={12} class="text-warn" />
                  </span>{:else if !artifact.scan_complete}<span
                    title="The walk did not reach the end of this directory, so its size is a floor"
                  >
                    <AlertTriangle size={12} class="text-warn" />
                  </span>{:else if artifact.unignored}<span title="Not covered by .gitignore">
                    <AlertTriangle size={12} class="text-warn" />
                  </span>{/if}
                {#if artifact.tracked_files > 0}
                  <span
                    class="text-micro font-mono text-danger"
                    title="Committed files inside an artifact directory"
                  >
                    {artifact.tracked_files}✓
                  </span>
                {/if}
              </div>
            {/each}
          </div>
          <ListPreviewToggle
            total={report.artifacts.length}
            noun="directories"
            bind:expanded={expandedLists.artifacts}
          />
        </section>
      {/if}

      <!-- Largest files -->
      {#if report.largest_files.length > 0}
        <section class="gp-page-section">
          <h3 class="gp-label">
            Largest working-tree files ({report.largest_files.length}, ≥10 MB)
          </h3>
          <div class="gp-card overflow-hidden">
            <table class="w-full text-left">
              <tbody>
                {#each previewSlice(report.largest_files, expandedLists.largest, LIST_PREVIEW_ROWS) as file (file.path)}
                  <tr class="even:bg-surfaceHover/40">
                    <td
                      class="px-3 py-1.5 font-mono text-textPrimary truncate max-w-md"
                      data-width-cap="a truncating path cell in a table, wider than a column but not the pane"
                      title={file.path}
                    >
                      {file.path}
                    </td>
                    <td
                      class="px-3 py-1.5 font-mono text-textSecondary text-right whitespace-nowrap"
                    >
                      {humanBytes(file.bytes)}
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
          <ListPreviewToggle
            total={report.largest_files.length}
            noun="files"
            bind:expanded={expandedLists.largest}
          />
        </section>
      {/if}

      <!-- Linked worktrees -->
      {#if report.worktrees.length > 0}
        <section class="gp-page-section">
          <h3 class="gp-label">
            Linked worktrees ({worktreeCountText(report)})
          </h3>
          <div class="gp-card overflow-hidden">
            <table class="w-full text-left">
              <tbody>
                {#each previewSlice(report.worktrees, expandedLists.worktrees, LIST_PREVIEW_ROWS) as worktree (worktree.path)}
                  <tr class="even:bg-surfaceHover/40">
                    <td
                      class="px-3 py-1.5 font-mono text-textPrimary truncate"
                      title={worktree.path}
                    >
                      {worktree.name}
                    </td>
                    <td class="px-3 py-1.5 text-textSecondary">{worktree.branch ?? "detached"}</td>
                    <td
                      class="px-3 py-1.5 font-mono text-textSecondary text-right whitespace-nowrap"
                    >
                      {worktreeSizeText(worktree)}
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
          <ListPreviewToggle
            total={report.worktrees.length}
            noun="worktrees"
            bind:expanded={expandedLists.worktrees}
          />
        </section>
      {/if}

      <StaleWorktrees repoPath={report.repo_path} storage={report} />

      <!-- Branch weight -->
      <section class="gp-page-section">
        <h3 class="gp-label flex items-center gap-1.5">
          <GitBranch size={11} />
          Branch weight
        </h3>
        {#if report.branches.error}
          <!-- The summary did not run, so the counts are unknown rather than zero. -->
          {@const unknown = unknownState("branch weight", report.branches.error)}
          <div class="gp-notice" data-tone="unknown" role="status">
            <AlertTriangle size={14} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
            <div class="min-w-0 flex-1">
              <p class="font-medium">{unknown.title}</p>
              <p class="mt-1 text-textMuted wrap-break-word">{unknown.reason}</p>
            </div>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => scan()}>
              {unknown.actionLabel}
            </button>
          </div>
        {:else}
          <div class="px-3 py-2 rounded-xl bg-surface flex flex-wrap items-center gap-x-4 gap-y-1">
            <span>
              <span class="font-semibold text-textPrimary">{report.branches.local_count}</span>
              <span class="text-textMuted">local</span>
            </span>
            <span>
              <span class="font-semibold text-textPrimary">
                {report.branches.remote_tracking_count}
              </span> <span class="text-textMuted">remote-tracking</span>
            </span>
            <span>
              <span class="font-semibold text-warn">{report.branches.merged_stale_count}</span>
              <span class="text-textMuted">merged-stale</span>
            </span>
            {#if report.branches.merged_unchecked_count > 0}
              <span
                class="text-warn"
                title="Their squash/rebase comparison did not run, so merged-stale may undercount"
              >
                {report.branches.merged_unchecked_count} not checked for squash merges
              </span>
            {/if}
            <span>
              <span class="font-semibold text-danger">{report.branches.gone_upstream_count}</span>
              <span class="text-textMuted">upstream gone</span>
            </span>
            {#if report.branches.merged_stale_count > 0}
              <button
                type="button"
                onclick={openManviCleanup}
                class="gp-btn ml-auto"
                data-size="sm"
                title={`Review the conservative cleanup plan. ${manviFocusHint("cleanup")}`}
              >
                <Sparkles size={11} />
                Clean up branches
              </button>
            {/if}
          </div>
          {#if report.branches.sample_merged_stale.length > 0}
            <p class="text-meta text-textMuted font-mono truncate">
              merged-stale: {report.branches.sample_merged_stale.join(", ")}
            </p>
          {/if}
        {/if}
      </section>

      <!-- Usage history -->
      <section class="gp-page-section">
        <div class="flex items-center justify-between">
          <h3 class="gp-label flex items-center gap-1.5">
            <Clock size={11} />
            Usage history
            {#if series.length > 0}
              <span class="font-normal text-textMuted">
                · {series.length} snapshot{series.length === 1 ? "" : "s"}, since {formatAge(
                  series[0].t,
                )}
              </span>
            {/if}
          </h3>
          {#if series.length > 0}
            <button
              type="button"
              onclick={clearHistory}
              class="gp-btn"
              data-size="sm"
              title="Forget this repository's stored snapshots"
            >
              <Trash2 size={11} />
              Clear
            </button>
          {/if}
        </div>
        {#if series.length === 0}
          <EmptyState
            compact
            icon={Clock}
            title="No snapshots yet"
            hint="Every completed scan records one here."
          />
        {:else if series.length === 1}
          <p class="text-textMuted">
            One snapshot so far — rescan later (≥15 minutes apart) to start the trend.
          </p>
        {:else}
          <div class="gp-card p-3 space-y-2">
            <svg
              viewBox="0 0 100 28"
              preserveAspectRatio="none"
              class="w-full h-14 text-accent"
              role="img"
              aria-label="Total size over time"
            >
              <polyline
                points={sparkPoints}
                fill="none"
                stroke="currentColor"
                stroke-width="1.2"
                vector-effect="non-scaling-stroke"
              />
            </svg>
            <div class="flex flex-wrap items-center gap-x-4 gap-y-1 text-meta">
              <span class="text-textMuted">
                {formatDelta(lastDelta?.bytes ?? 0)}
                <span class="opacity-70">
                  since {formatAge(series[series.length - 2].t, series[series.length - 1].t) ===
                  "just now"
                    ? "previous scan"
                    : `previous scan (${formatSnapshotTime(series[series.length - 2].t)})`}
                </span>
              </span>
              {#if weekDelta}
                <span class={deltaClass(weekDelta.bytes)}>
                  {formatDelta(weekDelta.bytes)} this week
                </span>
              {/if}
              <span class="ml-auto font-mono text-textMuted">
                now {humanBytes(series[series.length - 1].grand)}
              </span>
            </div>
          </div>
        {/if}
        {#if report.scan.permission_denied > 0 || report.scan.unreadable > 0 || report.scan.unaudited > 0 || report.scan.non_utf8 > 0 || report.scan.truncated}
          <div class="gp-notice" data-tone="warn" role="status">
            <p class="min-w-0 flex-1 text-meta">
              {report.scan.permission_denied > 0
                ? `${report.scan.permission_denied} location(s) unreadable. `
                : ""}
              {report.scan.unreadable > 0
                ? `${report.scan.unreadable} location(s) couldn't be read and are not counted. `
                : ""}
              {report.scan.unaudited > 0
                ? `${report.scan.unaudited} item(s) were beyond an audit cap and not examined. `
                : ""}
              {report.scan.non_utf8 > 0
                ? `${report.scan.non_utf8} name(s) are not valid UTF-8 (measured, shown approximately). `
                : ""}
              {report.scan.truncated
                ? "Scan hit a safety budget or skipped unreadable locations; totals are floors."
                : ""}
            </p>
          </div>
        {:else}
          <p class="text-meta text-textMuted">
            {report.scan.files_visited.toLocaleString()} files visited in {report.scan.elapsed_ms} ms.
          </p>
        {/if}
      </section>
    {:else}
      <EmptyState
        icon={HardDrive}
        title="No storage report yet"
        hint="Open a repository to measure its disk usage."
      />
    {/if}
  </PageBody>
</div>
