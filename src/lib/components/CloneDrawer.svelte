<script lang="ts">
  import { fly, fade } from "svelte/transition";
  import {
    AlertCircle,
    Ban,
    CheckCircle2,
    ChevronDown,
    ChevronUp,
    Download,
    FolderOpen,
    X,
  } from "@lucide/svelte";
  import { cloneStore, type CloneJob } from "../stores/cloneStore";
  import { repoStore } from "../stores/repoStore";
  import { LAYERS } from "../ui/layers";
  import { motionExitMs, motionMs } from "../motion/tokens";

  const jobs = $derived($cloneStore.jobs);
  const expanded = $derived($cloneStore.drawerExpanded);
  const activeJobs = $derived(
    jobs.filter((job) => job.status === "running" || job.status === "cancelling"),
  );
  const finishedJobs = $derived(
    jobs.filter((job) => job.status !== "running" && job.status !== "cancelling"),
  );
  const primaryActive = $derived(activeJobs[0] ?? null);

  const summaryLabel = $derived.by(() => {
    if (activeJobs.length === 1) {
      return `Cloning ${activeJobs[0].repoName}`;
    }
    if (activeJobs.length > 1) {
      return `Cloning ${activeJobs.length} repositories`;
    }
    if (finishedJobs.length === 1) {
      const only = finishedJobs[0];
      if (only.status === "completed") return `Cloned ${only.repoName}`;
      if (only.status === "cancelled") return `Cancelled ${only.repoName}`;
      return `Clone failed: ${only.repoName}`;
    }
    return `${finishedJobs.length} clone tasks`;
  });

  function statusBadgeClass(status: CloneJob["status"]): string {
    switch (status) {
      case "completed":
        return "text-ok";
      case "failed":
        return "text-danger";
      case "cancelled":
        return "text-textMuted";
      default:
        return "text-accent";
    }
  }

  async function openClonedRepo(path: string | null) {
    if (!path) return;
    await repoStore.openRepo(path);
  }
</script>

{#if jobs.length > 0}
  <aside
    class="fixed bottom-4 left-4 w-80 max-w-[calc(100vw-2rem)] select-none"
    style="z-index: {LAYERS.TOUR};"
    aria-label="Background clone tasks"
    data-testid="clone-drawer"
    in:fly={{ y: 12, duration: motionMs("panel") }}
    out:fade={{ duration: motionExitMs("panel") }}
  >
    <div class="gp-card shadow-float rounded-2xl overflow-hidden font-sans text-xs">
      <!-- Compact header / activity indicator -->
      <div class="px-3 py-2.5 flex items-center justify-between gap-2 bg-surfaceHover/30">
        <button
          type="button"
          onclick={() => cloneStore.toggleDrawer()}
          class="flex-1 min-w-0 flex items-center gap-2 text-left cursor-pointer"
          aria-expanded={expanded}
          aria-controls="clone-drawer-list"
        >
          {#if activeJobs.length > 0}
            <Download size={14} class="text-accent shrink-0 animate-pulse" />
          {:else if finishedJobs.some((j) => j.status === "failed")}
            <AlertCircle size={14} class="text-danger shrink-0" />
          {:else if finishedJobs.some((j) => j.status === "completed")}
            <CheckCircle2 size={14} class="text-ok shrink-0" />
          {:else}
            <Ban size={14} class="text-textMuted shrink-0" />
          {/if}
          <span class="font-medium text-textPrimary truncate">{summaryLabel}</span>
          {#if activeJobs.length === 1 && primaryActive?.percent != null}
            <span class="text-micro text-textMuted tabular-nums shrink-0">
              {primaryActive.percent}%
            </span>
          {/if}
        </button>

        <div class="flex items-center gap-1 shrink-0">
          {#if finishedJobs.length > 0 && activeJobs.length === 0}
            <button
              type="button"
              onclick={() => cloneStore.clearFinished()}
              class="gp-btn px-1.5! py-0.5! text-micro"
              title="Dismiss all finished clones"
            >
              Clear
            </button>
          {/if}
          <button
            type="button"
            onclick={() => cloneStore.toggleDrawer()}
            class="gp-btn px-1.5! py-1!"
            aria-label={expanded ? "Collapse clone tasks" : "Expand clone tasks"}
            title={expanded ? "Collapse" : "Expand"}
          >
            {#if expanded}
              <ChevronDown size={13} />
            {:else}
              <ChevronUp size={13} />
            {/if}
          </button>
        </div>
      </div>

      <!-- Compact inline progress bar when collapsed and active -->
      {#if !expanded && primaryActive}
        <div class="px-3 pb-2.5 pt-1 space-y-1">
          <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
            <span class="truncate">{primaryActive.phase}</span>
            {#if primaryActive.status === "running"}
              <button
                type="button"
                onclick={() => cloneStore.cancel(primaryActive.id)}
                class="text-danger hover:underline cursor-pointer shrink-0"
              >
                Cancel
              </button>
            {:else}
              <span class="shrink-0">Cancelling…</span>
            {/if}
          </div>
          <div class="h-1.5 rounded-full bg-surfaceHover overflow-hidden">
            {#if primaryActive.percent != null}
              <div
                class="h-full w-full origin-left bg-accent transition-transform"
                style="transform: scaleX({primaryActive.percent / 100})"
              ></div>
            {:else}
              <div class="h-full w-1/3 bg-accent/60 animate-pulse"></div>
            {/if}
          </div>
        </div>
      {/if}

      <!-- Expanded task list -->
      {#if expanded}
        <div
          id="clone-drawer-list"
          class="max-h-72 overflow-y-auto p-2 space-y-2 gp-section-edge"
          role="list"
        >
          {#each jobs as job (job.id)}
            <div class="p-2.5 rounded-xl bg-surfaceHover/25 space-y-1.5" role="listitem" data-testid="clone-job-{job.status}">
              <div class="flex items-start justify-between gap-2">
                <div class="min-w-0 flex-1">
                  <div class="flex items-center gap-1.5">
                    <span class="font-medium text-textPrimary truncate">{job.repoName}</span>
                    <span class="text-micro font-medium {statusBadgeClass(job.status)} shrink-0">
                      {#if job.status === "running"}
                        {job.percent != null ? `${job.percent}%` : "Running"}
                      {:else if job.status === "cancelling"}
                        Cancelling…
                      {:else if job.status === "completed"}
                        Done
                      {:else if job.status === "cancelled"}
                        Cancelled
                      {:else}
                        Failed
                      {/if}
                    </span>
                  </div>
                  <p class="text-micro text-textMuted font-mono truncate" title={job.clonedPath ?? job.targetDir}>
                    {job.clonedPath ?? job.targetDir}
                  </p>
                </div>

                <div class="flex items-center gap-1 shrink-0">
                  {#if job.status === "running"}
                    <button
                      type="button"
                      onclick={() => cloneStore.cancel(job.id)}
                      class="gp-btn px-2! py-0.5! text-micro text-danger"
                    >
                      Cancel
                    </button>
                  {:else if job.status === "cancelling"}
                    <button
                      type="button"
                      disabled
                      class="gp-btn px-2! py-0.5! text-micro opacity-50 cursor-not-allowed"
                    >
                      Cancelling…
                    </button>
                  {:else}
                    {#if job.status === "completed" && job.clonedPath}
                      <button
                        type="button"
                        onclick={() => openClonedRepo(job.clonedPath)}
                        class="gp-btn-primary px-2! py-0.5! text-micro"
                      >
                        <FolderOpen size={11} />
                        <span>Open</span>
                      </button>
                    {/if}
                    <button
                      type="button"
                      onclick={() => cloneStore.dismiss(job.id)}
                      class="gp-btn px-1.5! py-0.5! text-micro"
                      aria-label={`Dismiss ${job.repoName}`}
                      title="Dismiss"
                    >
                      <X size={12} />
                    </button>
                  {/if}
                </div>
              </div>

              {#if job.status === "running" || job.status === "cancelling"}
                <div role="status" aria-live="polite" class="space-y-1">
                  <div class="flex justify-between text-micro text-textMuted">
                    <span class="truncate">{job.phase}</span>
                    {#if job.percent != null}
                      <span class="tabular-nums">{job.percent}%</span>
                    {/if}
                  </div>
                  <div class="h-1.5 rounded-full bg-surfaceHover overflow-hidden">
                    {#if job.percent != null}
                      <div
                        class="h-full w-full origin-left bg-accent transition-transform"
                        style="transform: scaleX({job.percent / 100})"
                      ></div>
                    {:else}
                      <div class="h-full w-1/3 bg-accent/60 animate-pulse"></div>
                    {/if}
                  </div>
                </div>
              {:else if job.status === "failed" && job.error}
                <p class="text-micro text-danger break-words">{job.error}</p>
              {/if}
            </div>
          {/each}
        </div>

        {#if finishedJobs.length > 0 && activeJobs.length > 0}
          <div class="px-3 py-1.5 bg-surfaceHover/20 flex justify-end gp-section-edge">
            <button
              type="button"
              onclick={() => cloneStore.clearFinished()}
              class="text-micro text-textMuted hover:text-textPrimary cursor-pointer"
            >
              Clear finished
            </button>
          </div>
        {/if}
      {/if}
    </div>
  </aside>
{/if}
