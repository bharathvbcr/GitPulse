<script lang="ts">
  import { onMount } from "svelte";
  import Logo from "./Logo.svelte";
  import LazyView from "./LazyView.svelte";
  import { repoStore } from "../stores/repoStore";
  import {
    getPopoutDescriptor,
    parsePopoutQuery,
    type PopoutTarget,
  } from "../windowing/popout";

  const target = $derived(
    typeof window !== "undefined" ? parsePopoutQuery(window.location.search) : null,
  );

  const descriptor = $derived(target ? getPopoutDescriptor(target.kind) : null);

  const effectiveRepoPath = $derived(target?.repoPath ?? $repoStore.currentPath);

  function resolveSurfaceProps(activeTarget: PopoutTarget): Record<string, unknown> {
    switch (activeTarget.kind) {
      case "diff":
        return {};
      case "terminal":
        return {
          repoPath: effectiveRepoPath,
          visible: true,
          checkouts: $repoStore.openTabs,
        };
      case "files":
        return {
          initialFilePath: activeTarget.filePath ?? null,
        };
      case "mavi":
        return {
          initialThreadKey: activeTarget.threadKey ?? null,
        };
      case "agents":
        return {
          active: true,
        };
      case "html-preview":
        return {
          filePath: activeTarget.filePath ?? "",
          repoPathOverride: effectiveRepoPath,
        };
      case "worktrees":
        return {};
      case "repo-map":
        return {};
      case "tasks":
        return {
          repositoryPath: effectiveRepoPath,
          active: true,
          acceptsOpenRequests: true,
        };
    }
  }

  const surfaceProps = $derived(target ? resolveSurfaceProps(target) : {});

  onMount(() => {
    const repoPath = target?.repoPath;
    if (repoPath && $repoStore.currentPath !== repoPath) {
      void repoStore.openRepo(repoPath);
    }
  });
</script>

{#if target && descriptor}
  <div
    role="banner"
    class="h-9 shrink-0 px-3 flex items-center justify-between bg-surface select-none"
    data-tauri-drag-region
    data-testid="popout-header"
    data-popout-kind={target.kind}
  >
    <div class="flex items-center gap-2 min-w-0">
      <Logo size={16} variant="badge" />
      <span class="text-xs font-semibold text-textPrimary shrink-0">
        {descriptor.headerLabel}
      </span>
      {#if target.filePath}
        <span class="text-micro font-mono text-textSecondary truncate" data-testid="popout-file-path">
          {target.filePath}
        </span>
      {/if}
      {#if effectiveRepoPath}
        <span class="text-micro font-mono text-textMuted truncate" data-testid="popout-repo-path">
          {effectiveRepoPath}
        </span>
      {/if}
    </div>
  </div>
  <main class="flex-1 min-h-0 flex flex-col">
    <LazyView
      load={descriptor.load}
      name={descriptor.headerLabel}
      props={surfaceProps}
    />
  </main>
{/if}
