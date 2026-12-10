<script lang="ts">
  import { onDestroy, untrack } from "svelte";
  import { currentRepoPath, repoStore } from "../../stores/repoStore";
  import { describeBackoff } from "../../runtime/autoScan";
  import {
    RefreshCw,
    Package,
    AlertTriangle,
    FolderOpen,
    ShieldCheck,
  } from "@lucide/svelte";
  import { observedTotal } from "../../health/report";
  import { healthScanStore } from "../../health/scanStore";
  import { severityLabel, updateKind } from "../../health/format";
  import { issueNoticeTone, updateKindTextClass } from "./tone";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import EmptyState from "../EmptyState.svelte";
  import PageHeader from "../PageHeader.svelte";
  import { summarizeHealth, type HealthTone } from "../../health/summary";
  import PageBody from "../PageBody.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../../ui/previewList";
  import type { SectionCount } from "../../health/counts";
  import { withoutTrailingPeriod } from "../../format";
  import { keyedList } from "../../ui/eachKeys";
  import HealthSection from "./HealthSection.svelte";
  import HealthTable from "./HealthTable.svelte";
  import ListPreviewToggle from "../ListPreviewToggle.svelte";
  import Skeleton from "../Skeleton.svelte";

  const SCAN_FAILED = describeFailure({ verb: "scan", object: "this repository" }, "").headline;

  const OUTDATED_COLUMNS = Object.freeze([
    { label: "Package" },
    { label: "Current" },
    { label: "Wanted" },
    { label: "Latest" },
    { label: "Type", width: "w-36" },
  ]);

  const COLLAPSED_LISTS = {
    issues: false,
    outdated: false,
    packages: false,
    ecosystems: false,
  };
  type PreviewedList = keyof typeof COLLAPSED_LISTS;
  let expandedLists = $state({ ...COLLAPSED_LISTS });
  function previewed<T>(list: PreviewedList, rows: readonly T[]): T[] {
    return previewSlice(rows, expandedLists[list], LIST_PREVIEW_ROWS);
  }

  let report = $derived($healthScanStore.report);
  let reportPath = $derived($healthScanStore.reportPath);
  let loading = $derived($healthScanStore.loading);
  let pending = $derived($healthScanStore.pending);
  let errorMsg = $derived($healthScanStore.errorMsg);
  let held = $derived($healthScanStore.held);

  let shownReport = $derived(report && reportPath === $currentRepoPath ? report : null);

  let outdatedTotal = $derived(
    report ? observedTotal(report, "outdated npm packages", report.outdated.length) : 0,
  );
  let issuesTotal = $derived(
    report ? observedTotal(report, "health issues", report.issues.length) : 0,
  );

  function ecosystemArtifactTotal(eco: { family: string; manifests: string[] }): number {
    if (!report) return eco.manifests.length;
    return observedTotal(report, `${eco.family} ecosystem artifacts`, eco.manifests.length);
  }

  let summary = $derived.by(() => {
    const current = report;
    if (!current) return null;
    return summarizeHealth({
      report: current,
      dependabot: $healthScanStore.dependabot,
      codeScanning: $healthScanStore.codeScanning,
      codegraph: $healthScanStore.codegraph,
      deadCode: null,
      secrets: $healthScanStore.secretsReport,
    });
  });

  let facetById = $derived.by(
    () => new Map((summary?.facets ?? []).map((facet) => [facet.id, facet])),
  );

  function facetTone(id: string): HealthTone | null {
    return facetById.get(id)?.tone ?? null;
  }

  let issuesCount = $derived.by<SectionCount>(() => ({
    shown: report?.issues.length ?? 0,
    total: issuesTotal,
  }));
  let outdatedCount = $derived.by<SectionCount>(() => ({
    shown: report?.outdated.length ?? 0,
    total: outdatedTotal,
  }));

  async function scanLocal() {
    const repoPath = $repoStore.currentPath;
    if (!repoPath) return;
    await healthScanStore.scanDeps(repoPath);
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
      expandedLists = { ...COLLAPSED_LISTS };
    });
    healthScanStore.ensureDepsScan(path);
  }

  onDestroy(currentRepoPath.subscribe((path) => untrack(() => followRepository(path))));
</script>

<div class="flex-1 flex flex-col bg-background h-full text-xs font-sans overflow-hidden" data-testid="dependencies-panel">
  {#snippet scanFailureBanner()}
    <div role="alert" class="gp-notice flex-wrap items-center justify-between" data-tone="danger">
      <span class="min-w-0 wrap-break-word"
        ><span class="font-medium">{SCAN_FAILED}</span> {withoutTrailingPeriod(errorMsg ?? "")}{report ? ". Showing results from the previous scan." : "."}{#if held}
          <span class="block opacity-80" data-testid="health-backoff">{describeBackoff(held)}</span>{/if}</span
      >
      <span class="flex items-center gap-2 shrink-0">
        <button type="button" onclick={() => void scanLocal()} disabled={loading} class="gp-btn" data-size="sm">
          Try again
        </button>
        <button
          type="button"
          onclick={() => window.dispatchEvent(new CustomEvent("gitpulse:diagnostics"))}
          class="gp-btn"
          data-size="sm"
        >
          Open Diagnostics
        </button>
      </span>
    </div>
  {/snippet}

  <PageHeader title="Dependencies">
    {#snippet actions()}
      <button
        type="button"
        onclick={() => void scanLocal()}
        disabled={loading}
        class="gp-btn" data-size="md"
        title="Rescan outdated packages, manifests, and repository issues"
      >
        <RefreshCw size={13} class={loading ? "animate-spin" : ""} />
        Scan local
      </button>
    {/snippet}
  </PageHeader>

  <PageBody>
    {#if (loading || pending) && !shownReport}
      <div class="space-y-4">
        <div class="grid grid-cols-1 @2xl:grid-cols-2 gap-3">
          <Skeleton variant="card" count={2} />
        </div>
        <div class="space-y-2 pt-2">
          <Skeleton variant="text" count={4} height="2rem" />
        </div>
      </div>
    {:else if errorMsg && !shownReport}
      {@render scanFailureBanner()}
    {:else if shownReport}
      {#if errorMsg}
        {@render scanFailureBanner()}
      {/if}

      <HealthSection id="issues" count={issuesCount} tone={facetTone("issues")}>
        {#if shownReport.issues.length === 0}
          <EmptyState icon={ShieldCheck} title="No repository configuration issues were reported by this scan." compact />
        {:else}
          <div class="space-y-1.5">
            {#each keyedList(previewed("issues", shownReport.issues), (issue) => `${issue.code}:${issue.path ?? ""}:${issue.message}`) as { item: issue, key } (key)}
              <div class="gp-notice flex-col" data-tone={issueNoticeTone(issue.severity)}>
                <div class="flex items-center gap-2 min-w-0 w-full">
                  <AlertTriangle size={12} class="shrink-0" style="color: var(--gp-notice-ink)" aria-hidden="true" />
                  <span class="font-medium text-micro shrink-0">{severityLabel(issue.severity)}</span>
                  <span class="font-mono text-micro opacity-70 truncate min-w-0">{issue.code}</span>
                  {#if issue.path}
                    <span class="font-mono truncate opacity-70 min-w-0">{issue.path}</span>
                  {/if}
                </div>
                <p class="w-full min-w-0 leading-relaxed [overflow-wrap:anywhere]">{issue.message}</p>
              </div>
            {/each}
          </div>
          <ListPreviewToggle total={shownReport.issues.length} noun="issues" bind:expanded={expandedLists.issues} />
        {/if}
      </HealthSection>

      <HealthSection id="outdated" count={outdatedCount} tone={facetTone("outdated")}>
        {#if shownReport.outdated.length === 0}
          {#if shownReport.npm_cli_present}
            <EmptyState icon={Package} title="No outdated npm packages reported." compact />
          {:else}
            <div role="status" class="gp-notice" data-tone="unknown">
              <div class="min-w-0 flex-1">Outdated checks need npm on PATH.</div>
            </div>
          {/if}
        {:else}
          <HealthTable caption="npm packages behind their latest published release" columns={OUTDATED_COLUMNS}>
            {#each keyedList(previewed("outdated", shownReport.outdated), (pkg) => `${pkg.location}:${pkg.name}:${pkg.current}`) as { item: pkg, key } (key)}
              {@const kind = updateKind(pkg.current, pkg.latest)}
              <tr>
                <td class="px-3 py-1.5 font-mono text-textPrimary truncate" title={pkg.name}>{pkg.name}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted">{pkg.current}</td>
                <td class="px-3 py-1.5 font-mono text-textMuted">{pkg.wanted}</td>
                <td class="px-3 py-1.5 font-mono {updateKindTextClass(kind)}">
                  {pkg.latest}
                  <span class="text-micro ml-1">{kind}</span>
                </td>
                <td class="px-3 py-1.5 text-textMuted">{pkg.dep_type || "—"}</td>
              </tr>
            {/each}
          </HealthTable>
          <ListPreviewToggle
            total={shownReport.outdated.length}
            noun="outdated packages"
            bind:expanded={expandedLists.outdated}
          />
        {/if}
      </HealthSection>

      <HealthSection id="packages">
        {#snippet actions()}
          <span class="text-meta text-textMuted font-mono">
            {shownReport?.node_version ? `node ${shownReport.node_version}` : "node —"}
            ·
            {shownReport?.npm_version ? `npm ${shownReport.npm_version}` : "npm —"}
          </span>
        {/snippet}
        {#if shownReport.manifests.length === 0}
          <EmptyState
            icon={Package}
            title="No package.json found"
            hint="Other ecosystems are listed below when detected."
            compact
          />
        {:else}
          <div class="grid gap-2 @2xl:grid-cols-2">
            {#each keyedList(previewed("packages", shownReport.manifests), (pkg) => pkg.path) as { item: pkg, key } (key)}
              <div class="p-3.5 rounded-2xl border border-edge bg-surface shadow-card min-w-0 [overflow-wrap:anywhere]">
                <div class="flex items-center gap-2 text-textPrimary font-medium">
                  <Package size={13} class="text-accent shrink-0" aria-hidden="true" />
                  <span class="truncate">{pkg.name || pkg.path}</span>
                  {#if pkg.version}
                    <span class="font-mono text-textMuted font-normal">{pkg.version}</span>
                  {/if}
                  {#if pkg.private}
                    <span class="gp-chip" data-kind="label" data-tone="neutral">private</span>
                  {/if}
                </div>
                <div class="mt-1.5 text-meta text-textMuted font-mono space-y-0.5">
                  <div>{pkg.path} · {pkg.package_manager}{pkg.lockfile ? ` · ${pkg.lockfile}` : ""}</div>
                  <div>
                    {pkg.dep_count} deps · {pkg.dev_dep_count} dev
                    {#if pkg.has_workspaces} · workspaces{/if}
                    {#if pkg.license} · {pkg.license}{/if}
                  </div>
                  {#if pkg.engines_node}
                    <div>engines.node {pkg.engines_node}</div>
                  {/if}
                  {#if pkg.lifecycle_scripts.length > 0}
                    <div class="text-warn">scripts: {pkg.lifecycle_scripts.join(", ")}</div>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
          <ListPreviewToggle
            total={shownReport.manifests.length}
            noun="package manifests"
            bind:expanded={expandedLists.packages}
          />
        {/if}
        {#if shownReport.ecosystems.length > 0}
          <dl class="pt-1 space-y-1.5">
            {#each keyedList(previewed("ecosystems", shownReport.ecosystems), (eco) => eco.family) as { item: eco, key } (key)}
              {@const shown = eco.manifests.slice(0, 4)}
              {@const seen = ecosystemArtifactTotal(eco)}
              <div class="grid grid-cols-[6rem_minmax(0,1fr)] gap-x-3 gap-y-0.5 items-baseline">
                <dt class="text-textPrimary font-medium truncate">{eco.family}</dt>
                <dd class="text-textMuted min-w-0">
                  <div>{eco.note}</div>
                  <ul class="mt-0.5 flex flex-wrap gap-x-2 gap-y-0.5 font-mono text-micro opacity-70 [overflow-wrap:anywhere]">
                    {#each keyedList(shown, (path) => path) as { item: path, key: pathKey } (pathKey)}
                      <li class="min-w-0 max-w-full">{path}</li>
                    {/each}
                    {#if seen > shown.length}
                      <li class="text-warn">+{seen - shown.length} more</li>
                    {/if}
                  </ul>
                </dd>
              </div>
            {/each}
          </dl>
          <ListPreviewToggle
            total={shownReport.ecosystems.length}
            noun="ecosystems"
            bind:expanded={expandedLists.ecosystems}
          />
        {/if}
      </HealthSection>
    {:else}
      <EmptyState icon={FolderOpen} title="Open a repository to inspect dependencies" />
    {/if}
  </PageBody>
</div>
