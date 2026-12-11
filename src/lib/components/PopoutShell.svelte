<script lang="ts">
  import { onMount } from "svelte";
  import { ArrowDownLeft, Link2, Pin } from "@lucide/svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import {
    claimPopoutDescriptor,
    parsePopoutQuery,
    prepareTerminalTransfer,
    registerPopoutDescriptor,
    type DiffPopoutDescriptor,
    type PopoutDescriptor,
    type TerminalPopoutDescriptor,
  } from "../windowing/popout";
  import {
    closeCurrentPopoutWindow,
    currentWindowLabel,
    listenDiffSelectionChanged,
    type DiffSelectionEventPayload,
  } from "../windowing/popoutEvents";
  import type { LauncherKind } from "../terminal/tabs";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  let hydrated = $state(false);
  let claimError = $state<string | null>(null);
  let descriptor = $state<PopoutDescriptor | null>(null);
  let followMain = $state(true);
  let redocking = $state(false);

  const diffDescriptor = $derived<DiffPopoutDescriptor | null>(
    descriptor?.kind === "diff" ? descriptor : null,
  );
  const terminalDescriptor = $derived<TerminalPopoutDescriptor | null>(
    descriptor?.kind === "terminal" ? descriptor : null,
  );
  const activeRepoPath = $derived(
    descriptor?.repo_path ?? target?.repoPath ?? $repoStore.currentPath ?? null,
  );

  async function applyDiffSelection(selection: {
    repoPath: string;
    selectionKind: string;
    filePath: string | null;
    isStaged: boolean;
    commitId: string | null;
    compareBase: string | null;
  }): Promise<void> {
    if (selection.repoPath && $repoStore.currentPath !== selection.repoPath) {
      await repoStore.openRepo(selection.repoPath);
    }
    const { selectionKind, filePath, isStaged, commitId, compareBase } = selection;
    if (selectionKind === "range" && filePath) {
      const [from, to] = filePath.split("...");
      if (from && to) await repoStore.selectRangeDiff(from, to);
      return;
    }
    if (selectionKind === "compare" && compareBase && commitId) {
      if (filePath) await repoStore.selectCompareFileDiff(compareBase, commitId, filePath);
      else await repoStore.selectCompareDiff(compareBase, commitId);
      return;
    }
    if (commitId && filePath) {
      await repoStore.selectCommitFileDiff(commitId, filePath);
      return;
    }
    if (commitId) {
      await repoStore.selectCommitDiff(commitId);
      return;
    }
    if (filePath) {
      await repoStore.selectFileDiff(filePath, isStaged);
    }
  }

  async function handleRedock(): Promise<void> {
    const term = terminalDescriptor;
    if (!term || !term.session_id || redocking) return;
    redocking = true;
    try {
      const sourceWindowLabel = await currentWindowLabel();
      const redockPopoutId = await registerPopoutDescriptor({
        kind: "terminal",
        repo_path: term.repo_path,
        session_id: term.session_id,
        launcher: term.launcher,
        title: term.title,
        source_window_label: sourceWindowLabel,
      });
      await prepareTerminalTransfer({
        sessionId: term.session_id,
        popoutId: redockPopoutId,
        sourceWindowLabel,
        targetWindowLabel: term.source_window_label || "main",
        repoPath: term.repo_path,
        launcher: term.launcher,
        title: term.title,
      });
      await closeCurrentPopoutWindow();
    } catch (err) {
      claimError = err instanceof Error ? err.message : String(err);
      redocking = false;
    }
  }

  onMount(() => {
    let disposed = false;
    const unsubDiffFollow = listenDiffSelectionChanged((payload: DiffSelectionEventPayload) => {
      if (disposed || target?.kind !== "diff" || !followMain) return;
      void applyDiffSelection(payload);
    });

    void (async () => {
      try {
        if (target?.id) {
          const claimed = await claimPopoutDescriptor(target.id);
          if (disposed) return;
          if (!claimed) {
            claimError = "Popout descriptor expired or was already claimed.";
            hydrated = true;
            return;
          }
          descriptor = claimed;
          if (claimed.kind === "diff") {
            followMain = claimed.follow_main;
            await applyDiffSelection({
              repoPath: claimed.repo_path,
              selectionKind: claimed.selection_kind,
              filePath: claimed.file_path,
              isStaged: claimed.is_staged,
              commitId: claimed.commit_id,
              compareBase: claimed.compare_base,
            });
          } else if (claimed.repo_path && $repoStore.currentPath !== claimed.repo_path) {
            await repoStore.openRepo(claimed.repo_path);
          }
        } else if (target?.repoPath && $repoStore.currentPath !== target.repoPath) {
          await repoStore.openRepo(target.repoPath);
        }
      } catch (err) {
        if (!disposed) {
          claimError = err instanceof Error ? err.message : String(err);
        }
      } finally {
        if (!disposed) hydrated = true;
      }
    })();

    return () => {
      disposed = true;
      unsubDiffFollow();
    };
  });
</script>

{#if target}
  <div
    role="banner"
    class="h-9 shrink-0 px-3 flex items-center justify-between gap-2 bg-surface select-none"
    data-tauri-drag-region
    data-testid="popout-header"
  >
    <div class="flex items-center gap-2 min-w-0">
      <Logo size={16} variant="badge" />
      <span class="text-xs font-semibold text-textPrimary shrink-0">
        {target.kind === "diff" ? "Detached Diff" : "Detached Terminal"}
      </span>
      {#if activeRepoPath}
        <span class="text-micro font-mono text-textMuted truncate">
          {activeRepoPath}
        </span>
      {/if}
    </div>

    <div class="flex items-center gap-1.5 shrink-0">
      {#if target.kind === "diff"}
        <button
          type="button"
          class="gp-btn h-6 px-2 text-micro flex items-center gap-1"
          data-testid="popout-follow-toggle"
          aria-pressed={followMain}
          title={followMain
            ? "Following main window diff selection — click to pin"
            : "Pinned to current diff — click to follow main window"}
          onclick={() => (followMain = !followMain)}
        >
          {#if followMain}
            <Link2 size={12} />
            <span>Follow</span>
          {:else}
            <Pin size={12} />
            <span>Pinned</span>
          {/if}
        </button>
      {:else if terminalDescriptor?.session_id}
        <button
          type="button"
          class="gp-btn h-6 px-2 text-micro flex items-center gap-1"
          data-testid="popout-redock-btn"
          disabled={redocking}
          title="Transfer this live terminal back to the main window dock"
          onclick={() => void handleRedock()}
        >
          <ArrowDownLeft size={12} />
          <span>{redocking ? "Re-docking…" : "Re-dock"}</span>
        </button>
      {/if}
    </div>
  </div>

  <main class="flex-1 min-h-0 flex flex-col">
    {#if claimError}
      <div
        class="p-4 text-xs text-textMuted flex items-center justify-center flex-1"
        data-testid="popout-claim-error"
      >
        {claimError}
      </div>
    {:else if !hydrated}
      <div
        class="p-4 text-xs text-textMuted flex items-center justify-center flex-1"
        data-testid="popout-loading"
      >
        Connecting detached window…
      </div>
    {:else if target.kind === "diff"}
      <LazyView
        load={loadDiffViewer}
        name="Detached Diff"
        props={{
          initialViewMode: diffDescriptor?.view_mode,
          popoutMode: true,
        }}
      />
    {:else}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: activeRepoPath,
          visible: true,
          checkouts: $repoStore.openTabs,
          popoutMode: true,
          initialTransfer:
            terminalDescriptor && target.id && terminalDescriptor.session_id
              ? {
                  popoutId: target.id,
                  sessionId: terminalDescriptor.session_id,
                  launcher: (terminalDescriptor.launcher || "shell") as LauncherKind,
                  title: terminalDescriptor.title,
                }
              : null,
        }}
      />
    {/if}
  </main>
{/if}
