<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { featureStore } from "../features/featureStore";
  import { repoStore } from "../stores/repoStore";
  import { parsePopoutQuery } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  onMount(() => {
    void featureStore.load();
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
        Detached Diff
      </span>
      {#if target.repoPath ?? $repoStore.currentPath}
        <span class="text-micro font-mono text-textMuted truncate">
          {target.repoPath ?? $repoStore.currentPath}
        </span>
      {/if}
    </div>
  </div>
  <main class="flex-1 min-h-0 flex flex-col">
    <LazyView load={loadDiffViewer} name="Detached Diff" props={{ isPopout: true }} />
  </main>
{/if}
