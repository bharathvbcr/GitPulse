<script lang="ts">
  import { untrack } from "svelte";
  import {
    ArrowLeft,
    ArrowRight,
    CornerLeftUp,
    FileCode,
    FileDiff,
    GitCommitHorizontal,
    History,
    Play,
    RotateCcw,
    ScanSearch,
    Search,
    X,
  } from "@lucide/svelte";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { invoke } from "../ipc/invoke";
  import { formatError } from "../ui/formatError";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { cancelCodeintelQuery, newCodeintelCancelToken } from "../codeintel/client";
  import { formatAge } from "../storage/format";
  import { shortHash } from "../format";
  import type { BlameLine, BlameOptions } from "../files/types";
  import type {
    FileHistoryEntry,
    FileHistoryReport,
    InspectorTab,
    InvestigationMode,
    LineHistoryEntry,
    LineHistoryReport,
    PickaxeHit,
    PickaxeReport,
  } from "../investigation/types";
  import {
    activeInvestigation,
    describeStepLabel,
    investigationStore,
  } from "../investigation/investigationStore";
  import Checkbox from "./Checkbox.svelte";
  import EmptyState from "./EmptyState.svelte";

  interface DiffPayload {
    text: string;
    truncated: boolean;
    truncation_reason?: string | null;
  }

  const MODES: { id: InvestigationMode; label: string; hint: string }[] = [
    { id: "pickaxe_s", label: "Pickaxe -S", hint: "Commits that added or removed occurrences of a string" },
    { id: "pickaxe_g", label: "Regex -G", hint: "Commits whose patch lines match a regular expression" },
    { id: "file_history", label: "File --follow", hint: "Rename-following commit history for a file" },
    { id: "line_history", label: "Lines -L", hint: "Evolution of a line range over time" },
    { id: "blame", label: "Blame", hint: "Filtered blame with -w, -M, -C, and --ignore-revs-file" },
  ];

  const PAGE_SIZE = 50;

  let repoPath = $derived($currentRepoPath);
  let investigation = $derived($activeInvestigation);
  let draft = $derived(investigation.draft);
  let steps = $derived(investigation.steps);
  let cursor = $derived(investigation.cursor);
  let canGoBack = $derived(cursor > 0);
  let canGoForward = $derived(cursor >= 0 && cursor < steps.length - 1);

  // Query execution state (left column)
  let running = $state(false);
  let queryError = $state<string | null>(null);
  let pickaxeReport = $state.raw<PickaxeReport | null>(null);
  let fileHistoryReport = $state.raw<FileHistoryReport | null>(null);
  let lineHistoryReport = $state.raw<LineHistoryReport | null>(null);
  let loadingMore = $state(false);
  let queryGuard: AsyncGuard | null = null;
  let queryCancelToken: string | null = null;

  // Right inspector state
  let inspectorLoading = $state(false);
  let inspectorError = $state<string | null>(null);
  let diffPayload = $state.raw<DiffPayload | null>(null);
  let blameLines = $state.raw<BlameLine[]>([]);
  let inspectorGuard: AsyncGuard | null = null;
  let lastRunNonce = 0;

  const now = $derived(Date.now());

  const activeTruncation = $derived.by((): { truncated: boolean; reason: string | null } => {
    if (draft.mode === "pickaxe_s" || draft.mode === "pickaxe_g") {
      return {
        truncated: pickaxeReport?.truncated === true,
        reason: pickaxeReport?.truncated_reason ?? null,
      };
    }
    if (draft.mode === "file_history") {
      return {
        truncated: fileHistoryReport?.truncated === true,
        reason: fileHistoryReport?.truncated_reason ?? null,
      };
    }
    if (draft.mode === "line_history") {
      return {
        truncated: lineHistoryReport?.truncated === true,
        reason: lineHistoryReport?.truncated_reason ?? null,
      };
    }
    return { truncated: false, reason: null };
  });

  const selectedLineHistoryEntry = $derived.by((): LineHistoryEntry | null => {
    if (draft.mode !== "line_history" || !lineHistoryReport) return null;
    if (draft.selectedCommitId) {
      return lineHistoryReport.entries.find((e) => e.id === draft.selectedCommitId) ?? null;
    }
    return lineHistoryReport.entries[0] ?? null;
  });

  function describeTruncationReason(reason: string | null): string {
    switch (reason) {
      case "cancelled":
        return "Query cancelled — showing partial results collected before termination.";
      case "deadline":
        return "Query reached the time limit — showing partial results.";
      case "output_cap":
        return "Output reached the safety byte cap — showing partial results.";
      default:
        return "Results were truncated for safety.";
    }
  }

  function buildBlameOptions(): BlameOptions {
    const revs = draft.blameFlags.ignore_revs_file.trim();
    return {
      ignore_whitespace: draft.blameFlags.ignore_whitespace,
      detect_moved: draft.blameFlags.detect_moved,
      detect_copied: draft.blameFlags.detect_copied,
      ignore_revs_file: revs.length > 0 ? revs : null,
    };
  }

  function stopQuery() {
    queryGuard?.cancel();
    if (queryCancelToken) {
      void cancelCodeintelQuery(queryCancelToken).catch(() => false);
      queryCancelToken = null;
    }
  }

  function cancelRunningQuery() {
    if (queryCancelToken) {
      void cancelCodeintelQuery(queryCancelToken).catch(() => false);
    }
  }

  function stopInspector() {
    inspectorGuard?.cancel();
  }

  // Bind repository when repo switches; keep trails per repo in the store.
  $effect(() => {
    const repo = repoPath;
    untrack(() => {
      stopQuery();
      stopInspector();
      running = false;
      loadingMore = false;
      queryError = null;
      inspectorError = null;
      pickaxeReport = null;
      fileHistoryReport = null;
      lineHistoryReport = null;
      diffPayload = null;
      blameLines = [];
      investigationStore.bindRepo(repo);
      lastRunNonce = repo ? ($activeInvestigation.pendingRunNonce ?? 0) : 0;
    });
  });

  // Auto-run when deep-linked with autoRun: true.
  $effect(() => {
    const nonce = investigation.pendingRunNonce;
    const repo = repoPath;
    if (repo && nonce > lastRunNonce) {
      untrack(() => {
        lastRunNonce = nonce;
        void runInvestigation(true);
      });
    }
  });

  $effect(() => () => {
    stopQuery();
    stopInspector();
  });

  function canRun(): boolean {
    if (!repoPath) return false;
    if (draft.mode === "pickaxe_s" || draft.mode === "pickaxe_g") {
      return draft.query.trim().length > 0;
    }
    if (draft.mode === "file_history" || draft.mode === "blame") {
      return draft.filePath.trim().length > 0;
    }
    if (draft.mode === "line_history") {
      return (
        draft.filePath.trim().length > 0 &&
        draft.lineStart >= 1 &&
        draft.lineEnd >= draft.lineStart
      );
    }
    return false;
  }

  async function runInvestigation(recordStep = true, appendSkip = 0) {
    const repo = repoPath;
    if (!repo || !canRun()) return;
    if (appendSkip === 0) {
      stopQuery();
    }
    const guard = createAsyncGuard();
    queryGuard = guard;
    const token = newCodeintelCancelToken();
    queryCancelToken = token;
    if (appendSkip > 0) loadingMore = true;
    else running = true;
    queryError = null;

    const currentMode = draft.mode;
    const rev = draft.revision.trim() || null;
    const path = draft.filePath.trim();
    const pattern = draft.query.trim();

    if (recordStep && appendSkip === 0) {
      investigationStore.pushStep(repo, {
        selectedPath: path || draft.selectedPath,
      });
    }

    try {
      if (currentMode === "pickaxe_s" || currentMode === "pickaxe_g") {
        const report = await invoke<PickaxeReport>("cmd_investigate_pickaxe", {
          repoPath: repo,
          pattern,
          options: {
            mode: currentMode === "pickaxe_s" ? "string" : "regex",
            ignore_case: draft.ignoreCase,
            file_path: path || null,
            revision: rev,
            max_commits: PAGE_SIZE,
            skip: appendSkip,
          },
          cancelToken: token,
        });
        if (!guard.isLive()) return;
        if (appendSkip > 0 && pickaxeReport) {
          pickaxeReport = {
            ...report,
            hits: [...pickaxeReport.hits, ...report.hits],
          };
        } else {
          pickaxeReport = report;
          if (report.hits.length > 0) {
            const first = report.hits[0];
            const firstFile = path || first.files[0]?.path || null;
            investigationStore.updateDraft(repo, {
              selectedCommitId: first.id,
              selectedPath: firstFile,
            });
            void loadInspector(repo, first.id, firstFile, draft.inspectorTab);
          }
        }
      } else if (currentMode === "file_history") {
        const report = await invoke<FileHistoryReport>("cmd_investigate_file_history", {
          repoPath: repo,
          filePath: path,
          options: {
            revision: rev,
            max_commits: PAGE_SIZE,
            skip: appendSkip,
            follow: draft.followRenames,
          },
          cancelToken: token,
        });
        if (!guard.isLive()) return;
        if (appendSkip > 0 && fileHistoryReport) {
          fileHistoryReport = {
            ...report,
            entries: [...fileHistoryReport.entries, ...report.entries],
          };
        } else {
          fileHistoryReport = report;
          if (report.entries.length > 0) {
            const first = report.entries[0];
            investigationStore.updateDraft(repo, {
              selectedCommitId: first.id,
              selectedPath: first.path,
            });
            void loadInspector(repo, first.id, first.path, draft.inspectorTab);
          }
        }
      } else if (currentMode === "line_history") {
        const report = await invoke<LineHistoryReport>("cmd_investigate_line_history", {
          repoPath: repo,
          filePath: path,
          startLine: Math.max(1, Math.trunc(draft.lineStart) || 1),
          endLine: Math.max(1, Math.trunc(draft.lineEnd) || 1),
          options: {
            revision: rev,
            max_commits: PAGE_SIZE,
            skip: appendSkip,
          },
          cancelToken: token,
        });
        if (!guard.isLive()) return;
        if (appendSkip > 0 && lineHistoryReport) {
          lineHistoryReport = {
            ...report,
            entries: [...lineHistoryReport.entries, ...report.entries],
          };
        } else {
          lineHistoryReport = report;
          if (report.entries.length > 0) {
            const first = report.entries[0];
            investigationStore.updateDraft(repo, {
              selectedCommitId: first.id,
              selectedPath: path,
              inspectorTab: "diff",
            });
            diffPayload = { text: first.patch, truncated: first.patch_clipped, truncation_reason: first.patch_clipped ? "patch clipped at 16,000 chars" : null };
          }
        }
      } else if (currentMode === "blame") {
        investigationStore.updateDraft(repo, {
          selectedPath: path,
          inspectorTab: "blame",
        });
        await loadInspector(repo, rev, path, "blame");
      }
    } catch (err) {
      if (guard.isLive()) {
        queryError = formatError(err);
      }
    } finally {
      if (queryCancelToken === token) {
        queryCancelToken = null;
        running = false;
        loadingMore = false;
      }
    }
  }

  async function loadInspector(
    repo: string,
    commitOrRev: string | null,
    targetPath: string | null,
    tab: InspectorTab,
  ) {
    stopInspector();
    const guard = createAsyncGuard();
    inspectorGuard = guard;
    inspectorLoading = true;
    inspectorError = null;

    try {
      if (tab === "blame") {
        const blameFile = targetPath || draft.filePath.trim();
        if (!blameFile) {
          blameLines = [];
          inspectorLoading = false;
          return;
        }
        const revision = commitOrRev?.trim() || (draft.revision.trim() || null);
        const lines = await invoke<BlameLine[]>("cmd_get_file_blame", {
          repoPath: repo,
          filePath: blameFile,
          revision,
          options: buildBlameOptions(),
        });
        if (!guard.isLive()) return;
        blameLines = lines;
      } else {
        if (draft.mode === "line_history" && lineHistoryReport && commitOrRev) {
          const entry = lineHistoryReport.entries.find((e) => e.id === commitOrRev);
          if (entry) {
            diffPayload = {
              text: entry.patch,
              truncated: entry.patch_clipped,
              truncation_reason: entry.patch_clipped ? "patch clipped at 16,000 chars" : null,
            };
            inspectorLoading = false;
            return;
          }
        }
        if (!commitOrRev) {
          diffPayload = null;
          inspectorLoading = false;
          return;
        }
        const payload = targetPath
          ? await invoke<DiffPayload>("cmd_get_commit_file_diff", {
              repoPath: repo,
              commitId: commitOrRev,
              filePath: targetPath,
              requestId: null,
            })
          : await invoke<DiffPayload>("cmd_get_commit_diff", {
              repoPath: repo,
              commitId: commitOrRev,
              requestId: null,
            });
        if (!guard.isLive()) return;
        diffPayload = payload;
      }
    } catch (err) {
      if (guard.isLive()) {
        inspectorError = formatError(err);
      }
    } finally {
      if (guard.isLive()) inspectorLoading = false;
    }
  }

  function selectPickaxeHit(hit: PickaxeHit, specificPath?: string) {
    const repo = repoPath;
    if (!repo) return;
    const targetPath = specificPath ?? (draft.filePath.trim() || hit.files[0]?.path || null);
    investigationStore.pushStep(repo, {
      selectedCommitId: hit.id,
      selectedPath: targetPath,
    });
    void loadInspector(repo, hit.id, targetPath, draft.inspectorTab);
  }

  function selectFileHistoryEntry(entry: FileHistoryEntry) {
    const repo = repoPath;
    if (!repo) return;
    investigationStore.pushStep(repo, {
      selectedCommitId: entry.id,
      selectedPath: entry.path,
    });
    void loadInspector(repo, entry.id, entry.path, draft.inspectorTab);
  }

  function selectLineHistoryEntry(entry: LineHistoryEntry) {
    const repo = repoPath;
    if (!repo) return;
    investigationStore.pushStep(repo, {
      selectedCommitId: entry.id,
      selectedPath: draft.filePath.trim() || null,
    });
    if (draft.inspectorTab === "diff") {
      diffPayload = {
        text: entry.patch,
        truncated: entry.patch_clipped,
        truncation_reason: entry.patch_clipped ? "patch clipped at 16,000 chars" : null,
      };
      inspectorError = null;
    } else {
      void loadInspector(repo, entry.id, draft.filePath.trim() || null, "blame");
    }
  }

  function switchInspectorTab(tab: InspectorTab) {
    const repo = repoPath;
    if (!repo) return;
    investigationStore.updateDraft(repo, { inspectorTab: tab });
    void loadInspector(
      repo,
      draft.selectedCommitId ?? (draft.revision.trim() || null),
      draft.selectedPath ?? (draft.filePath.trim() || null),
      tab,
    );
  }

  function pivotToBlame(commitOrRev: string | null, targetPath: string | null) {
    const repo = repoPath;
    if (!repo || !targetPath) return;
    investigationStore.pushStep(repo, {
      mode: "blame",
      filePath: targetPath,
      revision: commitOrRev ?? "",
      selectedCommitId: commitOrRev,
      selectedPath: targetPath,
      inspectorTab: "blame",
    });
    void loadInspector(repo, commitOrRev, targetPath, "blame");
  }

  function pivotToLineHistory(targetPath: string | null, start: number, end: number, rev?: string | null) {
    const repo = repoPath;
    if (!repo || !targetPath) return;
    investigationStore.pushStep(repo, {
      mode: "line_history",
      filePath: targetPath,
      lineStart: Math.max(1, start),
      lineEnd: Math.max(Math.max(1, start), end),
      revision: rev ?? draft.revision,
      selectedPath: targetPath,
      inspectorTab: "diff",
    });
    void runInvestigation(false);
  }

  function stepBlameToParent(line: BlameLine) {
    if (!line.previous_commit || !line.previous_path) return;
    pivotToBlame(line.previous_commit, line.previous_path);
  }

  function handleStepBack() {
    const repo = repoPath;
    if (!repo || !canGoBack) return;
    investigationStore.goBack(repo);
    void runInvestigation(false);
  }

  function handleStepForward() {
    const repo = repoPath;
    if (!repo || !canGoForward) return;
    investigationStore.goForward(repo);
    void runInvestigation(false);
  }

  function handleJumpToStep(index: number) {
    const repo = repoPath;
    if (!repo) return;
    investigationStore.jumpToStep(repo, index);
    void runInvestigation(false);
  }

  function openInDiffView() {
    if (!draft.selectedCommitId) return;
    const path = draft.selectedPath ?? draft.filePath.trim();
    if (path) {
      void repoStore.selectCommitFileDiff(draft.selectedCommitId, path);
    } else {
      void repoStore.selectCommitDiff(draft.selectedCommitId);
      repoStore.setActiveTab("history", "diff");
    }
  }

  function diffLineClass(line: string): string {
    if (line.startsWith("+++") || line.startsWith("---")) return "text-textMuted font-semibold";
    if (line.startsWith("@@")) return "text-info bg-info/10";
    if (line.startsWith("+")) return "text-success bg-success/10";
    if (line.startsWith("-")) return "text-danger bg-danger/10";
    return "text-textPrimary";
  }

  function reapplyBlameFlags() {
    const repo = repoPath;
    if (!repo) return;
    if (draft.inspectorTab === "blame" || draft.mode === "blame") {
      const targetPath = draft.selectedPath ?? (draft.filePath.trim() || null);
      const rev = draft.selectedCommitId ?? (draft.revision.trim() || null);
      if (targetPath) {
        investigationStore.pushStep(repo);
        void loadInspector(repo, rev, targetPath, "blame");
      }
    }
  }
</script>

<div
  class="flex-1 flex flex-col min-h-0 min-w-0 bg-background text-xs select-none overflow-hidden"
  data-investigation-workbench
>
  <!-- Region 1: Unified Query & Flag Bar -->
  <form
    class="px-3 py-2 gp-section-edge bg-surface/40 flex flex-col gap-2 shrink-0"
    onsubmit={(event) => {
      event.preventDefault();
      void runInvestigation(true);
    }}
  >
    <div class="flex flex-wrap items-center gap-2">
      <!-- Mode selector -->
      <div class="flex items-center gap-1 rounded-md bg-background/70 p-0.5 border border-border/65" role="tablist" aria-label="Investigation mode">
        {#each MODES as mode (mode.id)}
          <button
            type="button"
            role="tab"
            aria-selected={draft.mode === mode.id}
            title={mode.hint}
            data-investigation-mode={mode.id}
            onclick={() => {
              investigationStore.updateDraft(repoPath, {
                mode: mode.id,
                inspectorTab: mode.id === "blame" ? "blame" : draft.inspectorTab,
              });
            }}
            class="px-2 py-1 rounded text-meta font-medium transition-colors {draft.mode === mode.id
              ? 'bg-accent/15 text-accent'
              : 'text-textMuted hover:text-textPrimary hover:bg-surfaceHover'}"
          >
            {mode.label}
          </button>
        {/each}
      </div>

      <!-- Contextual inputs -->
      <div class="flex-1 flex flex-wrap items-center gap-1.5 min-w-56">
        {#if draft.mode === "pickaxe_s" || draft.mode === "pickaxe_g"}
          <input
            class="gp-field flex-1 min-w-44 font-mono"
            placeholder={draft.mode === "pickaxe_s" ? "Pickaxe string (-S)…" : "Diff regex (-G)…"}
            aria-label="Pickaxe search pattern"
            data-investigation-query
            value={draft.query}
            oninput={(e) => investigationStore.updateDraft(repoPath, { query: e.currentTarget.value })}
          />
        {/if}
        <input
          class="gp-field flex-1 min-w-44 font-mono"
          placeholder={draft.mode === "pickaxe_s" || draft.mode === "pickaxe_g"
            ? "File path filter (optional, spaces OK)"
            : "Repository-relative file path (spaces OK)"}
          aria-label="File path"
          data-investigation-path
          value={draft.filePath}
          oninput={(e) => investigationStore.updateDraft(repoPath, { filePath: e.currentTarget.value })}
        />
        <input
          class="gp-field w-32 font-mono"
          placeholder="Revision (HEAD)"
          aria-label="Revision"
          data-investigation-revision
          value={draft.revision}
          oninput={(e) => investigationStore.updateDraft(repoPath, { revision: e.currentTarget.value })}
        />
        {#if draft.mode === "line_history"}
          <div class="flex items-center gap-1">
            <span class="text-meta text-textMuted">L</span>
            <input
              type="number"
              min="1"
              class="gp-field w-16 font-mono tabular-nums"
              aria-label="Start line"
              data-investigation-line-start
              value={draft.lineStart}
              oninput={(e) =>
                investigationStore.updateDraft(repoPath, {
                  lineStart: Math.max(1, Number.parseInt(e.currentTarget.value, 10) || 1),
                })}
            />
            <span class="text-meta text-textMuted">–</span>
            <input
              type="number"
              min="1"
              class="gp-field w-16 font-mono tabular-nums"
              aria-label="End line"
              data-investigation-line-end
              value={draft.lineEnd}
              oninput={(e) =>
                investigationStore.updateDraft(repoPath, {
                  lineEnd: Math.max(1, Number.parseInt(e.currentTarget.value, 10) || 1),
                })}
            />
          </div>
        {/if}
      </div>

      <!-- Run / Cancel -->
      <div class="flex items-center gap-1.5 shrink-0">
        {#if running}
          <button
            type="button"
            class="gp-btn flex items-center gap-1 text-danger"
            data-size="sm"
            data-investigation-cancel
            onclick={cancelRunningQuery}
          >
            <X size={12} /> Cancel
          </button>
        {:else}
          <button
            type="submit"
            class="gp-btn flex items-center gap-1 text-accent"
            data-size="sm"
            data-investigation-run
            disabled={!canRun()}
          >
            <Play size={12} /> Run
          </button>
        {/if}
      </div>
    </div>

    <!-- Flag bar -->
    <div class="flex flex-wrap items-center gap-x-3 gap-y-1.5 text-meta text-textMuted">
      {#if draft.mode === "pickaxe_s" || draft.mode === "pickaxe_g"}
        <label class="flex items-center gap-1 cursor-pointer">
          <Checkbox
            ariaLabel="Ignore case (-i)"
            checked={draft.ignoreCase}
            onchange={(next) => investigationStore.updateDraft(repoPath, { ignoreCase: next })}
          />
          <span>-i ignore case</span>
        </label>
      {/if}
      {#if draft.mode === "file_history"}
        <label class="flex items-center gap-1 cursor-pointer">
          <Checkbox
            ariaLabel="Follow renames (--follow)"
            checked={draft.followRenames}
            onchange={(next) => investigationStore.updateDraft(repoPath, { followRenames: next })}
          />
          <span>--follow renames</span>
        </label>
      {/if}

      <span class="text-faint">Blame flags:</span>
      <label class="flex items-center gap-1 cursor-pointer" title="Ignore whitespace changes (-w)">
        <Checkbox
          ariaLabel="Ignore whitespace (-w)"
          checked={draft.blameFlags.ignore_whitespace}
          onchange={(next) => {
            investigationStore.updateDraft(repoPath, {
              blameFlags: { ...draft.blameFlags, ignore_whitespace: next },
            });
            reapplyBlameFlags();
          }}
        />
        <span class="font-mono">-w</span>
      </label>
      <label class="flex items-center gap-1 cursor-pointer" title="Detect lines moved within the file (-M)">
        <Checkbox
          ariaLabel="Detect moved lines (-M)"
          checked={draft.blameFlags.detect_moved}
          onchange={(next) => {
            investigationStore.updateDraft(repoPath, {
              blameFlags: { ...draft.blameFlags, detect_moved: next },
            });
            reapplyBlameFlags();
          }}
        />
        <span class="font-mono">-M</span>
      </label>
      <label class="flex items-center gap-1 cursor-pointer" title="Detect lines copied from other files (-C)">
        <Checkbox
          ariaLabel="Detect copied lines (-C)"
          checked={draft.blameFlags.detect_copied}
          onchange={(next) => {
            investigationStore.updateDraft(repoPath, {
              blameFlags: { ...draft.blameFlags, detect_copied: next },
            });
            reapplyBlameFlags();
          }}
        />
        <span class="font-mono">-C</span>
      </label>
      <div class="flex items-center gap-1">
        <span class="font-mono">--ignore-revs-file</span>
        <input
          class="gp-field w-44 font-mono text-micro"
          placeholder=".git-blame-ignore-revs"
          aria-label="Ignore revs file path"
          data-investigation-ignore-revs
          value={draft.blameFlags.ignore_revs_file}
          oninput={(e) =>
            investigationStore.updateDraft(repoPath, {
              blameFlags: { ...draft.blameFlags, ignore_revs_file: e.currentTarget.value },
            })}
          onblur={reapplyBlameFlags}
        />
      </div>
    </div>

    <!-- Breadcrumb Session Trail Bar -->
    {#if steps.length > 0}
      <div
        class="flex items-center gap-1.5 pt-1.5 overflow-x-auto"
        data-investigation-trail-bar
      >
        <button
          type="button"
          class="gp-btn px-1.5! shrink-0"
          data-variant="ghost"
          data-size="sm"
          disabled={!canGoBack}
          onclick={handleStepBack}
          title="Step back in investigation trail"
          data-trail-back
        >
          <ArrowLeft size={11} />
        </button>
        <button
          type="button"
          class="gp-btn px-1.5! shrink-0"
          data-variant="ghost"
          data-size="sm"
          disabled={!canGoForward}
          onclick={handleStepForward}
          title="Step forward in investigation trail"
          data-trail-forward
        >
          <ArrowRight size={11} />
        </button>
        <div class="flex items-center gap-1 min-w-0">
          {#each steps as step, idx (step.id)}
            {#if idx > 0}
              <span class="text-faint">/</span>
            {/if}
            <button
              type="button"
              onclick={() => handleJumpToStep(idx)}
              data-trail-step={idx}
              class="px-1.5 py-0.5 rounded font-mono text-micro whitespace-nowrap transition-colors {idx === cursor
                ? 'bg-accent/15 text-accent font-semibold'
                : 'text-textMuted hover:text-textPrimary hover:bg-surfaceHover'}"
              title={step.label}
            >
              {step.label}
            </button>
          {/each}
        </div>
        <button
          type="button"
          class="gp-btn px-1.5! ml-auto shrink-0 text-textMuted"
          data-variant="ghost"
          data-size="sm"
          onclick={() => investigationStore.clearTrail(repoPath)}
          title="Clear session trail"
        >
          <RotateCcw size={11} />
        </button>
      </div>
    {/if}
  </form>

  <!-- Main Coordinated Split: Left Results & Trail Column + Right Inspector -->
  <div class="flex-1 flex gap-1 min-h-0 min-w-0 overflow-hidden bg-surface/15">
    <!-- Region 2: Left Results & Session Trail Column -->
    <aside
      class="w-80 lg:w-96 shrink-0 flex flex-col min-h-0 bg-surface/35"
      data-investigation-results
    >
      {#if activeTruncation.truncated}
        <div
          class="px-3 py-1.5 bg-warn/10 text-warn text-meta shrink-0"
          role="status"
          data-investigation-truncated
        >
          {describeTruncationReason(activeTruncation.reason)}
        </div>
      {/if}

      <div class="flex-1 min-h-0 overflow-y-auto p-2 flex flex-col gap-1">
        {#if queryError}
          <div class="p-2.5 rounded bg-danger/10 text-danger text-meta" role="alert">
            {queryError}
          </div>
        {:else if running}
          <div class="p-3 text-textMuted text-meta" role="status">
            Running {describeStepLabel(draft)}…
          </div>
        {:else if draft.mode === "pickaxe_s" || draft.mode === "pickaxe_g"}
          {#if !pickaxeReport}
            <EmptyState
              icon={Search}
              title="Run a pickaxe query"
              hint="Search commit history for added/removed occurrences (-S) or patch regex matches (-G)."
            />
          {:else if pickaxeReport.hits.length === 0}
            <EmptyState
              icon={Search}
              title="No matching commits"
              hint="No commits matched the pickaxe query in this revision range."
            />
          {:else}
            {#each pickaxeReport.hits as hit (hit.id)}
              {@const active = draft.selectedCommitId === hit.id}
              <div
                class="rounded border p-2 flex flex-col gap-1 transition-colors {active
                  ? 'border-accent bg-accent/10'
                  : 'border-border/35 hover:bg-surfaceHover/60'}"
                data-pickaxe-hit={hit.id}
              >
                <button
                  type="button"
                  class="text-left flex flex-col gap-0.5 min-w-0"
                  onclick={() => selectPickaxeHit(hit)}
                >
                  <div class="flex items-center justify-between gap-2 text-micro">
                    <span class="font-mono font-semibold text-accent">{hit.short_id}</span>
                    <span class="font-mono text-textMuted">{formatAge(hit.timestamp * 1000, now)}</span>
                  </div>
                  <div class="text-meta text-textPrimary truncate" title={hit.summary}>
                    {hit.summary || "(no message)"}
                  </div>
                  <div class="text-micro text-textMuted truncate">{hit.author_name}</div>
                </button>
                {#if hit.files.length > 0}
                  <div class="flex flex-wrap gap-1 pt-0.5">
                    {#each hit.files.slice(0, 6) as f (f.path)}
                      <button
                        type="button"
                        class="px-1.5 py-0.5 rounded bg-background/80 border border-border/35 font-mono text-micro text-textMuted hover:text-accent truncate max-w-full"
                        onclick={() => selectPickaxeHit(hit, f.path)}
                        title="{f.status} {f.path}"
                      >
                        <span class="text-accent mr-1">{f.status}</span>{f.path}
                      </button>
                    {/each}
                  </div>
                {/if}
                {#if active}
                  <div class="flex items-center gap-1.5 pt-1.5">
                    <button
                      type="button"
                      class="gp-btn text-micro px-1.5!"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() =>
                        pivotToBlame(`${hit.id}^`, draft.selectedPath ?? hit.files[0]?.path ?? null)}
                      disabled={!(draft.selectedPath ?? hit.files[0]?.path)}
                    >
                      <CornerLeftUp size={11} /> Blame parent
                    </button>
                    <button
                      type="button"
                      class="gp-btn text-micro px-1.5!"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() =>
                        pivotToLineHistory(
                          draft.selectedPath ?? hit.files[0]?.path ?? null,
                          draft.lineStart,
                          draft.lineEnd,
                          hit.id,
                        )}
                      disabled={!(draft.selectedPath ?? hit.files[0]?.path)}
                    >
                      <History size={11} /> Line -L
                    </button>
                  </div>
                {/if}
              </div>
            {/each}
            {#if pickaxeReport.has_more}
              <button
                type="button"
                class="gp-btn mt-1 self-center"
                data-size="sm"
                disabled={loadingMore}
                onclick={() => void runInvestigation(false, pickaxeReport?.hits.length ?? 0)}
              >
                {loadingMore ? "Loading…" : "Load more commits"}
              </button>
            {/if}
          {/if}
        {:else if draft.mode === "file_history"}
          {#if !fileHistoryReport}
            <EmptyState
              icon={History}
              title="Inspect file history"
              hint="Enter a repository-relative path (spaces supported) to walk rename-following history."
            />
          {:else if fileHistoryReport.entries.length === 0}
            <EmptyState
              icon={History}
              title="No commits found"
              hint="No commits touched this file path in the requested revision."
            />
          {:else}
            {#each fileHistoryReport.entries as entry (entry.id)}
              {@const active = draft.selectedCommitId === entry.id}
              <button
                type="button"
                onclick={() => selectFileHistoryEntry(entry)}
                data-file-history-entry={entry.id}
                class="text-left rounded border p-2 flex flex-col gap-0.5 transition-colors {active
                  ? 'border-accent bg-accent/10'
                  : 'border-border/35 hover:bg-surfaceHover/60'}"
              >
                <div class="flex items-center justify-between gap-2 text-micro">
                  <span class="flex items-center gap-1.5">
                    <span class="font-mono font-semibold text-accent">{entry.short_id}</span>
                    <span class="px-1 rounded bg-background/80 font-mono text-textMuted">{entry.status}</span>
                  </span>
                  <span class="font-mono text-textMuted">{formatAge(entry.timestamp * 1000, now)}</span>
                </div>
                <div class="text-meta text-textPrimary truncate" title={entry.summary}>
                  {entry.summary || "(no message)"}
                </div>
                <div class="text-micro text-textMuted truncate">{entry.author_name}</div>
                {#if entry.previous_path}
                  <div class="text-micro font-mono text-info truncate" title="Renamed from {entry.previous_path} to {entry.path}">
                    {entry.previous_path} → {entry.path}
                  </div>
                {:else if entry.path !== draft.filePath.trim()}
                  <div class="text-micro font-mono text-textMuted truncate" title={entry.path}>
                    at {entry.path}
                  </div>
                {/if}
              </button>
            {/each}
            {#if fileHistoryReport.has_more}
              <button
                type="button"
                class="gp-btn mt-1 self-center"
                data-size="sm"
                disabled={loadingMore}
                onclick={() => void runInvestigation(false, fileHistoryReport?.entries.length ?? 0)}
              >
                {loadingMore ? "Loading…" : "Load more commits"}
              </button>
            {/if}
          {/if}
        {:else if draft.mode === "line_history"}
          {#if !lineHistoryReport}
            <EmptyState
              icon={GitCommitHorizontal}
              title="Trace line-range evolution"
              hint="Specify a file path and start–end line numbers to run git log -L."
            />
          {:else if lineHistoryReport.entries.length === 0}
            <EmptyState
              icon={GitCommitHorizontal}
              title="No line history entries"
              hint="No commits matched that line range."
            />
          {:else}
            {#each lineHistoryReport.entries as entry (entry.id)}
              {@const active = (draft.selectedCommitId ?? lineHistoryReport.entries[0]?.id) === entry.id}
              <button
                type="button"
                onclick={() => selectLineHistoryEntry(entry)}
                data-line-history-entry={entry.id}
                class="text-left rounded border p-2 flex flex-col gap-0.5 transition-colors {active
                  ? 'border-accent bg-accent/10'
                  : 'border-border/35 hover:bg-surfaceHover/60'}"
              >
                <div class="flex items-center justify-between gap-2 text-micro">
                  <span class="font-mono font-semibold text-accent">{entry.short_id}</span>
                  <span class="font-mono text-textMuted">{formatAge(entry.timestamp * 1000, now)}</span>
                </div>
                <div class="text-meta text-textPrimary truncate" title={entry.summary}>
                  {entry.summary || "(no message)"}
                </div>
                <div class="text-micro text-textMuted truncate">{entry.author_name}</div>
              </button>
            {/each}
            {#if lineHistoryReport.has_more}
              <button
                type="button"
                class="gp-btn mt-1 self-center"
                data-size="sm"
                disabled={loadingMore}
                onclick={() => void runInvestigation(false, lineHistoryReport?.entries.length ?? 0)}
              >
                {loadingMore ? "Loading…" : "Load more entries"}
              </button>
            {/if}
          {/if}
        {:else}
          <div class="p-2 flex flex-col gap-2 text-meta text-textMuted">
            <p class="text-textPrimary font-medium">Filtered Blame Mode</p>
            <p>
              Toggle <span class="font-mono">-w</span>, <span class="font-mono">-M</span>,
              <span class="font-mono">-C</span>, or set <span class="font-mono">--ignore-revs-file</span>
              above to re-blame in the right inspector.
            </p>
            {#if draft.filePath.trim()}
              <div class="flex flex-wrap gap-1.5 pt-1">
                <button
                  type="button"
                  class="gp-btn text-micro"
                  data-size="sm"
                  onclick={() => {
                    investigationStore.pushStep(repoPath, { mode: "file_history", inspectorTab: "diff" });
                    void runInvestigation(false);
                  }}
                >
                  <History size={11} /> File --follow
                </button>
                <button
                  type="button"
                  class="gp-btn text-micro"
                  data-size="sm"
                  onclick={() => pivotToLineHistory(draft.filePath.trim(), draft.lineStart, draft.lineEnd)}
                >
                  <GitCommitHorizontal size={11} /> Line -L
                </button>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      <!-- Session Trail Summary List -->
      {#if steps.length > 0}
        <div class="p-2 max-h-40 overflow-y-auto shrink-0 bg-background/60">
          <div class="gp-label mb-1">
            Session trail ({steps.length})
          </div>
          <div class="flex flex-col gap-0.5">
            {#each steps as step, idx (step.id)}
              <button
                type="button"
                onclick={() => handleJumpToStep(idx)}
                class="text-left px-1.5 py-0.5 rounded font-mono text-micro truncate transition-colors {idx === cursor
                  ? 'bg-accent/15 text-accent font-semibold'
                  : 'text-textMuted hover:text-textPrimary hover:bg-surfaceHover'}"
              >
                {idx + 1}. {step.label}
              </button>
            {/each}
          </div>
        </div>
      {/if}
    </aside>

    <!-- Region 3: Right Synced Diff / Filtered Blame Inspector -->
    <section class="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden bg-background" data-investigation-inspector>
      <div class="px-3 py-1.5 gp-section-edge flex flex-wrap items-center justify-between gap-2 bg-surface/35 shrink-0">
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            onclick={() => switchInspectorTab("diff")}
            data-inspector-tab="diff"
            class="gp-btn text-meta flex items-center gap-1 {draft.inspectorTab === 'diff'
              ? 'text-accent bg-accent/15 border-accent!'
              : 'text-textMuted'}"
            data-size="sm"
          >
            <FileDiff size={12} /> Commit Diff
          </button>
          <button
            type="button"
            onclick={() => switchInspectorTab("blame")}
            data-inspector-tab="blame"
            class="gp-btn text-meta flex items-center gap-1 {draft.inspectorTab === 'blame'
              ? 'text-accent bg-accent/15 border-accent!'
              : 'text-textMuted'}"
            data-size="sm"
          >
            <FileCode size={12} /> Filtered Blame
          </button>
        </div>

        <div class="flex items-center gap-2 min-w-0 text-micro text-textMuted font-mono">
          {#if draft.selectedCommitId}
            <span class="text-accent font-semibold">{shortHash(draft.selectedCommitId)}</span>
          {/if}
          {#if draft.selectedPath || draft.filePath.trim()}
            <span class="truncate max-w-xs" title={draft.selectedPath ?? draft.filePath.trim()}>
              {draft.selectedPath ?? draft.filePath.trim()}
            </span>
          {/if}
          {#if draft.selectedCommitId}
            <button
              type="button"
              class="gp-btn font-sans text-micro"
              data-variant="ghost"
              data-size="sm"
              onclick={openInDiffView}
            >
              Open in Diff
            </button>
          {/if}
        </div>
      </div>

      <div class="flex-1 min-h-0 overflow-auto font-mono text-xs select-text">
        {#if inspectorError}
          <div class="p-4 text-danger font-sans" role="alert">{inspectorError}</div>
        {:else if inspectorLoading}
          <div class="p-4 text-textMuted font-sans" role="status">Loading inspector…</div>
        {:else if draft.inspectorTab === "diff"}
          {@const activeText =
            draft.mode === "line_history" && selectedLineHistoryEntry
              ? selectedLineHistoryEntry.patch
              : (diffPayload?.text ?? "")}
          {#if !activeText}
            <div class="p-6">
              <EmptyState
                icon={ScanSearch}
                title="Select a commit or run a query"
                hint="Pick a pickaxe hit, file-history commit, or line-history entry to inspect its diff or filtered blame."
              />
            </div>
          {:else}
            {#if diffPayload?.truncated}
              <div class="px-3 py-1.5 bg-warn/10 text-warn font-sans text-meta">
                Diff truncated{diffPayload.truncation_reason ? `: ${diffPayload.truncation_reason}` : ""}.
              </div>
            {/if}
            <pre class="p-3 m-0 leading-5 whitespace-pre">{#each activeText.split("\n") as line, idx (idx)}<div class="px-1 {diffLineClass(line)}">{line || " "}</div>{/each}</pre>
          {/if}
        {:else if blameLines.length === 0}
          <div class="p-6">
            <EmptyState
              icon={FileCode}
              title="No blame loaded"
              hint="Specify a file path and click Run or switch to Filtered Blame from a commit hit."
            />
          </div>
        {:else}
          <div class="flex flex-col gap-px py-1" data-investigation-blame-lines>
            {#each blameLines as line (line.line_no)}
              <div class="flex items-center gap-2 px-2 py-0.5 hover:bg-surfaceHover/60 group">
                <span class="w-10 text-right text-faint tabular-nums shrink-0">{line.line_no}</span>
                <span class="w-16 text-accent shrink-0" title={line.commit_id}>
                  {shortHash(line.commit_id)}
                </span>
                <span class="w-28 truncate text-textMuted shrink-0" title={line.author_name}>
                  {line.author_name}
                </span>
                {#if line.ignored}
                  <span
                    class="px-1 rounded bg-warn/15 text-warn text-micro shrink-0"
                    title="Original commit ignored via --ignore-revs-file"
                  >
                    ignored
                  </span>
                {/if}
                <span class="flex-1 whitespace-pre text-textPrimary overflow-x-auto">
                  {line.content}
                </span>
                <span class="opacity-0 group-hover:opacity-100 flex items-center gap-1 shrink-0 font-sans">
                  {#if line.previous_commit && line.previous_path}
                    <button
                      type="button"
                      class="gp-btn px-1! py-0! text-micro"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() => stepBlameToParent(line)}
                      title="Blame parent commit {shortHash(line.previous_commit)} ({line.previous_path})"
                    >
                      <CornerLeftUp size={10} /> Parent
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn px-1! py-0! text-micro"
                    data-variant="ghost"
                    data-size="sm"
                    onclick={() =>
                      pivotToLineHistory(
                        draft.selectedPath ?? draft.filePath.trim(),
                        line.line_no,
                        line.line_no,
                      )}
                    title="Trace git log -L for line {line.line_no}"
                  >
                    -L
                  </button>
                </span>
              </div>
            {/each}
          </div>
        {/if}
      </div>
    </section>
  </div>
</div>
