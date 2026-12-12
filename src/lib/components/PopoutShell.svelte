<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import { featureStore } from "../features/featureStore";
  import { isTauri } from "../platform";
  import { parsePopoutQuery, popoutBlockedReason } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );
  const featuresReady = $derived($featureStore.loaded || $featureStore.error !== null);
  const blockedReason = $derived(
    target ? popoutBlockedReason(target.kind, $featureStore.disabled) : null,
  );

  async function closeWindow() {
    if (isTauri()) {
      try {
        const { getCurrentWindow } = await import("@tauri-apps/api/window");
        await getCurrentWindow().close();
        return;
      } catch {
        // Fall through to browser close if the Tauri window handle is unavailable.
      }
    }
    if (typeof window !== "undefined") {
      window.close();
    }
  }

  onMount(() => {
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
        props={{ isPopout: true }}
      />
    {:else if !featuresReady}
      <div
        class="flex-1 flex items-center justify-center p-6 text-xs text-textMuted"
        data-testid="popout-features-loading"
        role="status"
      >
        Loading feature settings…
      </div>
    {:else if blockedReason}
      <div
        class="flex-1 flex flex-col items-center justify-center gap-3 p-6 text-center"
        data-testid="popout-feature-disabled"
        role="status"
      >
        <p class="text-sm font-semibold text-textPrimary">
          Terminal popout is disabled
        </p>
        <p class="text-xs text-textMuted max-w-sm">
          {blockedReason}. Re-enable the terminal dock in Settings → Features to use detached terminal windows.
        </p>
        <button
          type="button"
          class="gp-btn"
          data-variant="secondary"
          data-testid="popout-close-btn"
          onclick={() => void closeWindow()}
        >
          Close Window
        </button>
      </div>
    {:else}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: target.repoPath ?? $repoStore.currentPath,
          visible: true,
          checkouts: $repoStore.openTabs,
          isPopout: true,
        }}
      />
    {/if}
  </main>
{/if}
