<script lang="ts">
  import { ArrowUpRight, GitBranch, RefreshCw } from "@lucide/svelte";
  import {
    ALL_NON_STANDARD_NAMESPACES,
    formatRelativeAge,
  } from "../../agentHistory/client";
  import {
    nonStandardRefInventory,
    type NonStandardRefInventory,
    type NonStandardRefNamespaceSummary,
  } from "../../ops/model";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let loading = $state(false);
  let errorMsg = $state<string | null>(null);
  let inventory = $state<NonStandardRefInventory | null>(null);
  let lastRepo = $state<string | null>(null);

  const normalizedNamespaces = $derived.by<NonStandardRefNamespaceSummary[]>(() => {
    const byName = new Map<string, NonStandardRefNamespaceSummary>();
    for (const ns of inventory?.namespaces ?? []) {
      byName.set(ns.namespace, ns);
    }
    return ALL_NON_STANDARD_NAMESPACES.map(
      (namespace) =>
        byName.get(namespace) ?? {
          namespace,
          count: 0,
          oldest_timestamp: null,
          newest_timestamp: null,
          oldest_age_secs: null,
          newest_age_secs: null,
          samples: [],
          truncated: false,
        },
    );
  });

  $effect(() => {
    const repo = $currentRepoPath;
    if (repo !== lastRepo) {
      lastRepo = repo;
      inventory = null;
      errorMsg = null;
      if (repo) {
        void refresh();
      }
    }
  });

  async function refresh() {
    const repo = $currentRepoPath;
    if (!repo) return;
    loading = true;
    errorMsg = null;
    try {
      inventory = await nonStandardRefInventory(repo);
    } catch (err) {
      errorMsg = formatError(err);
    } finally {
      loading = false;
    }
  }

  function jumpToGraph(objectId: string, refname: string) {
    repoStore.selectHistoryCommit(objectId, {
      summary: refname,
      pin: true,
      label: refname,
    });
    repoStore.setViewSection("history", "graph");
  }
</script>

<div class="flex-1 flex flex-col min-h-0 gap-3" data-testid="agent-history-git-refs">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div class="flex items-center gap-2">
      <span class="gp-label flex items-center gap-1.5">
        <GitBranch size={12} />
        <span>Non-standard Git refs</span>
      </span>
      {#if inventory}
        <span class="gp-chip" data-tone="neutral">{inventory.total_refs} total refs</span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      onclick={() => void refresh()}
      disabled={loading || !$currentRepoPath}
      data-testid="git-refs-refresh"
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      <span>Refresh</span>
    </button>
  </div>

  {#if !$currentRepoPath}
    <div class="gp-notice text-meta" data-tone="neutral" role="status">
      Open a repository to inspect its non-standard Git ref namespaces.
    </div>
  {:else if errorMsg}
    <div class="gp-notice text-meta" data-tone="danger" role="alert">{errorMsg}</div>
  {:else if loading && !inventory}
    <p class="text-meta text-textMuted">Scanning non-standard ref namespaces…</p>
  {:else}
    <div class="flex-1 overflow-y-auto flex flex-col gap-3 min-h-0" data-testid="git-refs-namespaces">
      {#each normalizedNamespaces as ns (ns.namespace)}
        <section class="gp-card p-3 flex flex-col gap-2" data-testid="git-refs-namespace-card">
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <div class="flex items-center gap-2">
              <span class="font-mono text-xs text-textPrimary">{ns.namespace}</span>
              <span class="gp-chip" data-tone={ns.count > 0 ? "accent" : "neutral"}>
                {ns.count} refs
              </span>
              {#if ns.truncated}
                <span class="gp-chip" data-tone="warn">Sampled</span>
              {/if}
            </div>
            {#if ns.count > 0}
              <span class="text-micro text-textMuted">
                Newest {formatRelativeAge(ns.newest_age_secs)} · Oldest {formatRelativeAge(ns.oldest_age_secs)}
              </span>
            {/if}
          </div>

          {#if ns.truncated}
            <div class="gp-notice text-micro" data-tone="warn" role="status">
              Showing {ns.samples.length} of {ns.count} refs in {ns.namespace}.
            </div>
          {/if}

          {#if ns.samples.length === 0}
            <p class="text-micro text-textMuted">No refs recorded under {ns.namespace}.</p>
          {:else}
            <ul class="flex flex-col gap-1">
              {#each ns.samples as sample (sample.refname)}
                <li
                  class="rounded-lg bg-background px-2.5 py-1.5 flex items-center justify-between gap-2 flex-wrap"
                  data-testid="git-ref-sample-row"
                >
                  <div class="flex items-center gap-2 min-w-0">
                    <span class="font-mono text-xs text-textPrimary truncate">{sample.refname}</span>
                    <span class="font-mono text-micro text-textMuted shrink-0">
                      {sample.object_id.slice(0, 10)}
                    </span>
                    <span class="text-micro text-textMuted shrink-0">
                      {formatRelativeAge(sample.age_secs)}
                    </span>
                  </div>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    onclick={() => jumpToGraph(sample.object_id, sample.refname)}
                    data-testid="git-ref-jump-graph"
                  >
                    <span>View in Graph</span>
                    <ArrowUpRight size={11} />
                  </button>
                </li>
              {/each}
            </ul>
          {/if}
        </section>
      {/each}
    </div>
  {/if}
</div>
