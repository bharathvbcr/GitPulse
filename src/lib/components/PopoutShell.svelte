<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView, { type ViewLoader } from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import { isTauri } from "../platform";
  import {
    claimTerminalHandoff,
    currentWindowLabel,
    parsePopoutQuery,
    redockTerminalWindow,
    type ClaimedHandoff,
  } from "../windowing/popout";

  const loadDiffViewer: ViewLoader = () => import("./DiffViewer.svelte");
  const loadTerminalPanel: ViewLoader = () => import("./TerminalPanel.svelte");

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  let windowLabel = $state<string | null>(null);
  let claimedHandoff = $state<ClaimedHandoff | null>(null);
  let handoffReady = $state(false);
  let redocking = $state(false);

  onMount(() => {
    const repoPath = target?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }
    if (target?.kind !== "terminal") {
      handoffReady = true;
      return;
    }
    void (async () => {
      const label = await currentWindowLabel();
      windowLabel = label;
      if (isTauri() && target.handoffToken) {
        try {
          const claimed = await claimTerminalHandoff(target.handoffToken);
          claimedHandoff = claimed;
          windowLabel = claimed.window_label || label;
          if (claimed.repo_path && $repoStore.currentPath !== claimed.repo_path) {
            void repoStore.openRepo(claimed.repo_path);
          }
        } catch {
          claimedHandoff = null;
        }
      }
      handoffReady = true;
    })();
  });

  async function handleRedock() {
    if (redocking || !isTauri()) return;
    redocking = true;
    try {
      await redockTerminalWindow({ closeWindow: true });
    } finally {
      redocking = false;
    }
  }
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
      {#if claimedHandoff?.repo_path ?? target.repoPath ?? $repoStore.currentPath}
        <span class="text-micro font-mono text-textMuted truncate">
          {claimedHandoff?.repo_path ?? target.repoPath ?? $repoStore.currentPath}
        </span>
      {/if}
    </div>
    {#if target.kind === "terminal" && isTauri()}
      <button
        type="button"
        class="gp-btn text-micro px-2 py-0.5 shrink-0"
        disabled={redocking}
        data-testid="popout-redock-btn"
        onclick={() => void handleRedock()}
      >
        {redocking ? "Redocking…" : "Redock"}
      </button>
    {/if}
  </div>
  <main class="flex-1 min-h-0 flex flex-col">
    {#if target.kind === "diff"}
      <LazyView load={loadDiffViewer} name="Detached Diff" />
    {:else if handoffReady}
      <LazyView
        load={loadTerminalPanel}
        name="Detached Terminal"
        props={{
          repoPath: claimedHandoff?.repo_path ?? target.repoPath ?? $repoStore.currentPath,
          visible: true,
          checkouts: $repoStore.openTabs,
          popoutMode: true,
          windowLabel,
          handoff: claimedHandoff,
        }}
      />
    {/if}
  </main>
{/if}
