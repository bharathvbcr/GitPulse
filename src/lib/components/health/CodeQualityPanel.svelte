<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { RefreshCw, FolderOpen, Code } from "@lucide/svelte";
  import { formatDeadCodeStatus } from "../../health/report";
  import { healthScanStore } from "../../health/scanStore";
  import EmptyState from "../EmptyState.svelte";
  import PageHeader from "../PageHeader.svelte";
  import PageBody from "../PageBody.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import type { SectionCount } from "../../health/counts";
  import type { HealthTone } from "../../health/summary";
  import { keyedList } from "../../ui/eachKeys";
  import HealthSection from "./HealthSection.svelte";
  import HealthTable from "./HealthTable.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import Skeleton from "../Skeleton.svelte";
  import MissingToolNotice from "../MissingToolNotice.svelte";

  const DEAD_CODE_COLUMNS = Object.freeze([
    { label: "Symbol" },
    { label: "File" },
    { label: "Confidence", width: "w-24" },
    { label: "Status" },
  ]);

  let deadCodeExpanded = $state(false);

  let codegraph = $derived($healthScanStore.codegraph);
  let codegraphReadError = $derived($healthScanStore.codegraphReadError);
  let deadSymbols = $derived($healthScanStore.deadSymbols);
  let deadSymbolsAvailable = $derived($healthScanStore.deadSymbolsAvailable);
  let deadSymbolsReason = $derived($healthScanStore.deadSymbolsReason);
  let deadSymbolsTotal = $derived($healthScanStore.deadSymbolsTotal);
  let deadSymbolsTruncated = $derived($healthScanStore.deadSymbolsTruncated);
  let deadSymbolsIncomplete = $derived($healthScanStore.deadSymbolsIncomplete);
  let loading = $derived($healthScanStore.codeQualityLoading);

  let previewedDeadSymbols = $derived(
    previewSlice(deadSymbols, deadCodeExpanded, LIST_PREVIEW_ROWS),
  );

  let deadCodeCount = $derived.by<SectionCount>(() => ({
    shown: deadSymbols.length,
    total: deadSymbolsTotal,
    atLeast: deadSymbolsTruncated,
  }));

  let deadCodeTone = $derived.by<HealthTone | null>(() => {
    if (codegraph?.available && !deadSymbolsAvailable) return "unknown";
    if (!deadSymbolsAvailable) return null;
    if (deadSymbolsIncomplete) return "warn";
    if (deadSymbols.length > 0) return "warn";
    if (deadSymbolsTruncated) return "warn";
    return "clean";
  });

  let deadCodeCaveat = $derived.by<string | null>(() => {
    if (!deadSymbolsAvailable) return null;
    if (deadSymbolsIncomplete) {
      return `Dead-code analysis is incomplete: ${deadSymbolsIncomplete}. Missing callers can produce false positives; this is not an all-clear.`;
    }
    if (deadSymbolsTruncated && deadSymbols.length > 0) {
      return "The dead-symbol query stopped at its token budget, so this list is a floor, not the complete set.";
    }
    return null;
  });

  async function rescan() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return;
    await healthScanStore.scanCodeQuality(repoPath);
  }

  let followedPath = "";

  function followRepository(path: string | null) {
    if (!path) {
      followedPath = "";
      healthScanStore.syncRepo(null);
      return;
    }
    if (path === followedPath) return;
    followedPath = path;
    untrack(() => {
      deadCodeExpanded = false;
    });
    healthScanStore.ensureCodeQualityScan(path);
  }

  onDestroy(currentRepoPath.subscribe((path) => untrack(() => followRepository(path))));
</script>

<div class="flex-1 flex flex-col bg-background h-full text-xs font-sans overflow-hidden" data-testid="code-quality-panel">
  <PageHeader title="Code Quality">
    {#snippet actions()}
      <button
        type="button"
        onclick={() => void rescan()}
        disabled={loading || !$currentRepoPath}
        class="gp-btn" data-size="md"
        title="Refresh code map status and dead-code candidates"
      >
        <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
        Rescan
      </button>
    {/snippet}
  </PageHeader>

  <PageBody>
    {#if !$currentRepoPath}
      <EmptyState icon={FolderOpen} title="Open a repository to inspect code quality" />
    {:else if loading && !codegraph}
      <div class="space-y-4">
        <Skeleton variant="card" count={2} />
        <Skeleton variant="text" count={3} height="2rem" />
      </div>
    {:else}
      <HealthSection id="code-graph">
        {#if codegraph?.available}
          <div class="rounded-2xl border border-edge bg-surface p-3 shadow-card">
            <div class="grid grid-cols-3 gap-2 text-center">
              <div>
                <div class="text-base font-semibold text-textPrimary">{codegraph.total_files ?? "—"}</div>
                <div class="gp-label">Files</div>
              </div>
              <div>
                <div class="text-base font-semibold text-textPrimary">{codegraph.total_symbols ?? "—"}</div>
                <div class="gp-label">Symbols</div>
              </div>
              <div>
                <div class="text-base font-semibold text-textPrimary">{codegraph.total_edges ?? "—"}</div>
                <div class="gp-label">Edges</div>
              </div>
            </div>
            <p class="mt-2 text-meta text-textMuted">
              Agents query this map for symbol search, impact, traces and dead symbols. A dash means that count was
              not stored, not that it is zero.
            </p>
          </div>
        {:else if codegraph}
          {#if codegraphReadError}
            <div role="status" class="gp-notice" data-tone="unknown">
              <div class="min-w-0 flex-1">
                Couldn't read the code map status: {codegraphReadError}. That is not the same as
                there being no code map.
              </div>
            </div>
          {:else}
            <MissingToolNotice
              repoPath={$currentRepoPath}
              graph={codegraph}
              reason={codegraph.reason}
              feature="impact edges, symbol search and dead-code detection"
              onBuilt={() => void rescan()}
            />
          {/if}
        {:else}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">Code map status has not been read for this repository.</div>
          </div>
        {/if}
      </HealthSection>

      <HealthSection
        id="dead-code"
        count={deadSymbols.length > 0 ? deadCodeCount : null}
        tone={deadCodeTone}
        caveat={deadCodeCaveat}
      >
        {#if codegraph?.available && !deadSymbolsAvailable}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">
              Dead-code check couldn't run{#if deadSymbolsReason}: {deadSymbolsReason}{/if}.
              That is not the same as finding no unreferenced symbols.
            </div>
          </div>
        {:else if deadSymbolsAvailable && deadSymbols.length === 0 && !deadSymbolsIncomplete}
          {#if deadSymbolsTruncated}
            <div role="status" class="gp-notice" data-tone="warn">
              <div class="min-w-0 flex-1">
                The dead-symbol query stopped at its token budget before returning anything; this is not an all-clear.
              </div>
            </div>
          {:else}
            <EmptyState icon={Code} title="No dead-code candidates in the indexed graph." compact />
          {/if}
        {:else if deadSymbolsAvailable && deadSymbols.length > 0}
          <HealthTable caption="Symbols the code map found no reference to" columns={DEAD_CODE_COLUMNS}>
            {#each keyedList(previewedDeadSymbols, (sym) => `${sym.file_path}:${sym.symbol_name}`) as { item: sym, key } (key)}
              <tr>
                <td class="px-3 py-1.5 font-mono text-textPrimary font-medium truncate" title={sym.symbol_name}>{sym.symbol_name}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted truncate" title={sym.file_path}>{sym.file_path}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted">{(sym.confidence * 100).toFixed(0)}%</td>
                <td class="px-3 py-1.5 text-textMuted">
                  {#if sym.is_exempt}
                    <span class="gp-chip" data-kind="label" data-tone="neutral">
                      Exempt{sym.exemption_reason ? `: ${sym.exemption_reason}` : ""}
                    </span>
                  {:else}
                    <span class="gp-chip" data-kind="label" data-tone="warn">
                      {formatDeadCodeStatus(sym)}
                    </span>
                  {/if}
                </td>
              </tr>
            {/each}
          </HealthTable>
          <ListPreviewToggle
            total={deadSymbols.length}
            noun="candidates"
            bind:expanded={deadCodeExpanded}
          />
        {:else if codegraph && !codegraph.available && !codegraphReadError}
          <MissingToolNotice
            repoPath={$currentRepoPath}
            graph={codegraph}
            feature="the dead-code table"
            onBuilt={() => void rescan()}
          />
        {:else}
          <div role="status" class="gp-notice" data-tone="unknown">
            <div class="min-w-0 flex-1">No dead-code result for this repository yet.</div>
          </div>
        {/if}
      </HealthSection>
    {/if}
  </PageBody>
</div>
