<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { elementHidden, HIDDEN_REASON } from "../features/clamp";
  import { featureStore } from "../features/featureStore";
  import { repoStore } from "../stores/repoStore";
  import { parsePopoutQuery } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );
  const featuresReady = $derived($featureStore.loaded || $featureStore.error !== null);
  const terminalHidden = $derived(elementHidden("terminal", $featureStore.disabled));

  onMount(() => {
    document.getElementById("gp-boot")?.remove();
    if (!$featureStore.loaded) {
      void featureStore.load();
    }
    const repoPath = target?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }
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
        props={{ allowPopout: false }}
      />
    {:else if !featuresReady}
      <div
        class="flex-1 flex items-center justify-center p-6 text-center font-sans text-meta text-textMuted"
        role="status"
        aria-busy="true"
        data-testid="popout-loading"
      >
        Loading workspace settings…
      </div>
    {:else if terminalHidden}
      <div
        class="flex-1 flex flex-col items-center justify-center gap-2 p-6 text-center font-sans"
        role="status"
        data-testid="popout-terminal-unavailable"
      >
        <span class="text-sm font-semibold text-textPrimary">Detached Terminal is unavailable</span>
        <span class="text-meta text-textMuted max-w-md">
          {HIDDEN_REASON}. Re-enable the terminal dock in Settings → Features to use detached terminal windows.
        </span>
      </div>
    {:else}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: target.repoPath ?? $repoStore.currentPath,
          visible: true,
          checkouts: $repoStore.openTabs,
          allowPopout: false,
        }}
      />
    {/if}
  </main>
{/if}
