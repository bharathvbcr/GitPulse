<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import { parsePopoutQuery } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  onMount(() => {
    let cancelled = false;
    void (async () => {
      const current = target;
      if (!current) return;
      const repoPath = current.repoPath;
      if (repoPath && $repoStore.currentPath !== repoPath) {
        const opened = await repoStore.openRepo(repoPath);
        if (cancelled || !opened) return;
      }
      if (cancelled || current.kind !== "diff") return;
      if (current.selectionKind === "range" && current.file) {
        const [from, to] = current.file.split("...");
        if (from && to) void repoStore.selectRangeDiff(from, to);
      } else if (current.selectionKind === "compare" && current.compareBase && current.commit) {
        if (current.file) void repoStore.selectCompareFileDiff(current.compareBase, current.commit, current.file);
        else void repoStore.selectCompareDiff(current.compareBase, current.commit);
      } else if (current.commit && current.file) {
        void repoStore.selectCommitFileDiff(current.commit, current.file);
      } else if (current.commit) {
        void repoStore.selectCommitDiff(current.commit);
      } else if (current.file) {
        void repoStore.selectFileDiff(current.file, current.staged ?? false);
      }
    })();
    return () => {
      cancelled = true;
    };
  });
</script>

{#if target}
  <div
    role="banner"
    class="h-9 shrink-0 px-3 flex items-center justify-between bg-surface select-none"
    data-tauri-drag-region
    data-testid="popout-header"
  >
    <div class="flex items-center gap-2 min-w-0">
      <Logo size={16} variant="badge" />
      <span class="text-xs font-semibold text-textPrimary">
        {target.kind === "diff" ? "Detached Diff" : "Detached Terminal"}
      </span>
      {#if target.repoPath ?? $repoStore.currentPath}
        <span class="text-micro font-mono text-textMuted truncate">
          {target.repoPath ?? $repoStore.currentPath}
        </span>
      {/if}
    </div>
  </div>
  <main class="flex-1 min-h-0 flex flex-col">
    {#if target.kind === "diff"}
      <LazyView
        load={loadDiffViewer}
        name="Detached Diff"
        props={target.viewMode ? { initialViewMode: target.viewMode } : {}}
      />
    {:else}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: target.repoPath ?? $repoStore.currentPath,
          visible: true,
          checkouts: $repoStore.openTabs,
          popoutMode: true,
          initialAttachSessionId: target.sessionId ?? null,
          initialLauncher: target.launcher ?? null,
          initialTitle: target.title ?? null,
        }}
      />
    {/if}
  </main>
{/if}
