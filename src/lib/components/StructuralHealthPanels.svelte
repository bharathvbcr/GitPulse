<script lang="ts">
  import { AlertTriangle, Flame, GitBranch, Layers, Network, RefreshCw, Skull } from "@lucide/svelte";
  import type {
    CodeintelStatus,
    DiagnosticsReport,
    GraphHealthReport,
    SidecarResult,
  } from "../codeintel/types";
  import MissingToolNotice from "./MissingToolNotice.svelte";

  interface Props {
    repoPath: string | null;
    diagnostics?: SidecarResult<DiagnosticsReport> | null;
    graphHealth?: SidecarResult<GraphHealthReport> | null;
    graphStatus?: CodeintelStatus | null;
    loading?: boolean;
    feature?: string;
    onFocusNode?: (nodeId: string, path?: string) => void;
    onRetry?: () => void;
  }

  let {
    repoPath,
    diagnostics = null,
    graphHealth = null,
    graphStatus = null,
    loading = false,
    feature = "structural health panels (god nodes, circular imports, hotspots, and dead clusters)",
    onFocusNode,
    onRetry,
  }: Props = $props();

  const diagPayload = $derived(diagnostics?.available ? diagnostics.payload : null);
  const healthPayload = $derived<GraphHealthReport | null>(
    diagPayload?.graph_health ?? (graphHealth?.available ? graphHealth.payload : null),
  );

  const sidecarAvailable = $derived(
    Boolean(diagnostics?.available || graphHealth?.available),
  );
  const unavailableReason = $derived(
    diagnostics && !diagnostics.available
      ? (diagnostics.reason ?? "devmap diagnostics sidecar unavailable")
      : graphHealth && !graphHealth.available
        ? (graphHealth.reason ?? "devmap graph health sidecar unavailable")
        : null,
  );
  const unavailableEnvelope = $derived(
    !sidecarAvailable && (diagnostics !== null || graphHealth !== null),
  );

  const godNodes = $derived(healthPayload?.god_nodes ?? []);
  const circularImports = $derived(healthPayload?.circular_imports ?? []);
  const hotspots = $derived(healthPayload?.hotspots ?? []);
  const deadClusters = $derived(diagPayload?.dead_clusters ?? []);
  const excluded = $derived(diagPayload?.excluded ?? null);
  const clones = $derived(diagPayload?.clones ?? null);
</script>

<div class="space-y-3" data-testid="structural-health-panels">
  {#if loading && !sidecarAvailable}
    <div class="gp-notice" data-tone="unknown" role="status">
      <div class="min-w-0 flex-1">Querying devmap sidecar for structural health…</div>
    </div>
  {:else if unavailableEnvelope}
    <div data-testid="structural-health-unavailable">
      <MissingToolNotice
        {repoPath}
        graph={graphStatus}
        reason={unavailableReason}
        {feature}
        otherText={unavailableReason
          ? `Structural health unavailable (devmap sidecar): ${unavailableReason}. This is not an all-clear.`
          : "Structural health unavailable. This is not an all-clear."}
        onBuilt={onRetry}
      >
        {#if onRetry}
          <button
            type="button"
            class="gp-btn text-meta px-2 py-1 inline-flex items-center gap-1"
            onclick={onRetry}
          >
            <RefreshCw class="h-3.5 w-3.5" />
            Retry
          </button>
        {/if}
      </MissingToolNotice>
    </div>
  {:else if healthPayload || diagPayload}
    {#if healthPayload?.incomplete_reason}
      <div class="gp-notice" data-tone="warn" role="status" data-testid="structural-health-incomplete">
        <AlertTriangle class="h-4 w-4 shrink-0 text-warn" />
        <div class="min-w-0 flex-1">
          Graph intelligence is incomplete: {healthPayload.incomplete_reason}.
        </div>
      </div>
    {/if}

    <div class="grid grid-cols-1 gap-3 lg:grid-cols-2">
      <!-- God Nodes -->
      <section
        class="rounded-2xl border border-edge bg-surface p-3 shadow-card"
        data-testid="panel-god-nodes"
        aria-label="God nodes"
      >
        <div class="flex items-center justify-between gap-2 mb-2">
          <div class="flex items-center gap-1.5 min-w-0">
            <Network class="h-4 w-4 text-accent shrink-0" />
            <h4 class="text-sm font-semibold text-textPrimary truncate">God nodes</h4>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            {#if healthPayload?.god_nodes_truncated}
              <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="god-nodes-truncated">
                {godNodes.length} of {healthPayload.god_nodes_total}
              </span>
            {:else if healthPayload?.god_nodes_computed}
              <span class="gp-chip" data-kind="label" data-tone="neutral">
                {healthPayload.god_nodes_total}
              </span>
            {:else}
              <span class="gp-chip" data-kind="label" data-tone="unknown">not computed</span>
            {/if}
          </div>
        </div>

        {#if healthPayload && !healthPayload.god_nodes_computed}
          <p class="text-meta text-textMuted">God-node analysis was not computed for this generation.</p>
        {:else if godNodes.length === 0}
          <p class="text-meta text-textMuted">No god nodes detected above threshold.</p>
        {:else}
          <ul class="space-y-1.5">
            {#each godNodes as node (node.id)}
              <li class="flex items-center justify-between gap-2 rounded-lg border border-edge/60 bg-background/40 px-2.5 py-1.5">
                <div class="min-w-0 flex-1">
                  <div class="font-mono text-xs text-textPrimary truncate" title={node.id}>
                    {node.name}
                  </div>
                  <div class="text-micro text-textMuted truncate" title={node.path}>
                    {node.path} · deg {node.degree} (in {node.fan_in} / out {node.fan_out}){#if node.body_nodes != null} · {node.body_nodes} AST nodes{/if}
                  </div>
                </div>
                {#if onFocusNode}
                  <button
                    type="button"
                    class="gp-btn text-micro px-2 py-0.5 shrink-0"
                    data-testid="focus-god-node"
                    onclick={() => onFocusNode(node.id, node.path)}
                  >
                    Focus
                  </button>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <!-- Circular Imports -->
      <section
        class="rounded-2xl border border-edge bg-surface p-3 shadow-card"
        data-testid="panel-circular-imports"
        aria-label="Circular imports"
      >
        <div class="flex items-center justify-between gap-2 mb-2">
          <div class="flex items-center gap-1.5 min-w-0">
            <GitBranch class="h-4 w-4 text-warn shrink-0" />
            <h4 class="text-sm font-semibold text-textPrimary truncate">Circular imports</h4>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            {#if healthPayload?.circular_imports_truncated}
              <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="circular-imports-truncated">
                {circularImports.length} of {healthPayload.circular_imports_total}
              </span>
            {:else if healthPayload?.circular_imports_computed}
              <span class="gp-chip" data-kind="label" data-tone="neutral">
                {healthPayload.circular_imports_total}
              </span>
            {:else}
              <span class="gp-chip" data-kind="label" data-tone="unknown">not computed</span>
            {/if}
          </div>
        </div>

        {#if healthPayload && !healthPayload.circular_imports_computed}
          <p class="text-meta text-textMuted">Circular-import detection was not computed for this generation.</p>
        {:else if circularImports.length === 0}
          <p class="text-meta text-textMuted">No circular import cycles detected.</p>
        {:else}
          <ul class="space-y-1.5">
            {#each circularImports as cycle, idx (`${idx}:${cycle.nodes.join("->")}`)}
              <li class="flex items-start justify-between gap-2 rounded-lg border border-edge/60 bg-background/40 px-2.5 py-1.5">
                <div class="min-w-0 flex-1">
                  <div class="font-mono text-xs text-textPrimary break-all">
                    {cycle.nodes.join(" → ")}
                  </div>
                  <div class="text-micro text-textMuted">
                    {cycle.length}-node import cycle
                  </div>
                </div>
                {#if onFocusNode && cycle.nodes.length > 0}
                  <button
                    type="button"
                    class="gp-btn text-micro px-2 py-0.5 shrink-0"
                    data-testid="focus-circular-import"
                    onclick={() => onFocusNode(cycle.nodes[0], cycle.nodes[0])}
                  >
                    Focus
                  </button>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <!-- Hotspots -->
      <section
        class="rounded-2xl border border-edge bg-surface p-3 shadow-card"
        data-testid="panel-hotspots"
        aria-label="Hotspots"
      >
        <div class="flex items-center justify-between gap-2 mb-2">
          <div class="flex items-center gap-1.5 min-w-0">
            <Flame class="h-4 w-4 text-danger shrink-0" />
            <h4 class="text-sm font-semibold text-textPrimary truncate">Hotspots</h4>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            {#if healthPayload?.hotspots_churn_truncated}
              <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="hotspots-churn-truncated">
                churn capped
              </span>
            {/if}
            {#if healthPayload?.hotspots_truncated}
              <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="hotspots-truncated">
                {hotspots.length} of {healthPayload.hotspots_total}
              </span>
            {:else if healthPayload?.hotspots_computed}
              <span class="gp-chip" data-kind="label" data-tone="neutral">
                {healthPayload.hotspots_total}
              </span>
            {:else}
              <span class="gp-chip" data-kind="label" data-tone="unknown" data-testid="hotspots-unavailable">
                unavailable
              </span>
            {/if}
          </div>
        </div>

        {#if healthPayload && !healthPayload.hotspots_computed}
          <p class="text-meta text-textMuted" data-testid="hotspots-unavailable-reason">
            Hotspots were not computed{#if healthPayload.hotspots_unavailable_reason}: {healthPayload.hotspots_unavailable_reason}{/if}.
          </p>
        {:else if hotspots.length === 0}
          <p class="text-meta text-textMuted">No churn × coupling hotspots detected.</p>
        {:else}
          <ul class="space-y-1.5">
            {#each hotspots as hotspot (hotspot.path)}
              <li class="flex items-center justify-between gap-2 rounded-lg border border-edge/60 bg-background/40 px-2.5 py-1.5">
                <div class="min-w-0 flex-1">
                  <div class="font-mono text-xs text-textPrimary truncate" title={hotspot.path}>
                    {hotspot.path}
                  </div>
                  <div class="text-micro text-textMuted">
                    score {hotspot.score.toFixed(2)} · churn {hotspot.churn} · fan-in {hotspot.fan_in}{#if hotspot.call_fan_in} ({hotspot.call_fan_in} calls){/if}
                  </div>
                </div>
                {#if onFocusNode}
                  <button
                    type="button"
                    class="gp-btn text-micro px-2 py-0.5 shrink-0"
                    data-testid="focus-hotspot"
                    onclick={() => onFocusNode(hotspot.path, hotspot.path)}
                  >
                    Focus
                  </button>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>

      <!-- Dead Clusters -->
      <section
        class="rounded-2xl border border-edge bg-surface p-3 shadow-card"
        data-testid="panel-dead-clusters"
        aria-label="Dead clusters"
      >
        <div class="flex items-center justify-between gap-2 mb-2">
          <div class="flex items-center gap-1.5 min-w-0">
            <Skull class="h-4 w-4 text-textMuted shrink-0" />
            <h4 class="text-sm font-semibold text-textPrimary truncate">Dead clusters</h4>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            {#if diagPayload && diagPayload.dead_clusters_truncated > 0}
              <span class="gp-chip" data-kind="label" data-tone="warn" data-testid="dead-clusters-truncated">
                +{diagPayload.dead_clusters_truncated} truncated
              </span>
            {/if}
            {#if diagPayload?.dead_clusters_computed}
              <span class="gp-chip" data-kind="label" data-tone="neutral">
                {deadClusters.length}
              </span>
            {:else}
              <span class="gp-chip" data-kind="label" data-tone="unknown">not computed</span>
            {/if}
          </div>
        </div>

        {#if diagPayload?.dead_clusters_incomplete}
          <p class="text-meta text-warn mb-1.5" data-testid="dead-clusters-incomplete">
            Abandoned cycles incomplete: {diagPayload.dead_clusters_incomplete}
          </p>
        {/if}

        {#if !diagPayload || !diagPayload.dead_clusters_computed}
          <p class="text-meta text-textMuted">
            Dead-cluster pass did not run for this response.
          </p>
        {:else if deadClusters.length === 0}
          <p class="text-meta text-textMuted">No abandoned symbol cycles detected.</p>
        {:else}
          <ul class="space-y-1.5">
            {#each deadClusters as cluster (cluster.cluster_id)}
              <li class="rounded-lg border border-edge/60 bg-background/40 px-2.5 py-1.5 space-y-1">
                <div class="flex items-center justify-between gap-2">
                  <div class="text-xs font-medium text-textPrimary">
                    Cluster #{cluster.cluster_id} · {cluster.size} symbol{cluster.size === 1 ? "" : "s"} ({Math.round(cluster.confidence * 100)}%)
                  </div>
                  {#if onFocusNode && cluster.members.length > 0}
                    <button
                      type="button"
                      class="gp-btn text-micro px-2 py-0.5 shrink-0"
                      data-testid="focus-dead-cluster"
                      onclick={() => onFocusNode(cluster.members[0], cluster.members[0].split("::")[0])}
                    >
                      Focus
                    </button>
                  {/if}
                </div>
                {#if cluster.reason}
                  <div class="text-micro text-textMuted">{cluster.reason}</div>
                {/if}
                {#if cluster.members.length > 0}
                  <div class="flex flex-wrap gap-1">
                    {#each cluster.members.slice(0, 4) as member (member)}
                      <span class="font-mono text-micro text-textMuted bg-surface px-1.5 py-0.5 rounded border border-edge/50 truncate max-w-full" title={member}>
                        {member}
                      </span>
                    {/each}
                    {#if cluster.size > Math.min(cluster.members.length, 4)}
                      <span class="text-micro text-textMuted px-1 py-0.5">
                        +{cluster.size - Math.min(cluster.members.length, 4)} more
                      </span>
                    {/if}
                  </div>
                {/if}
              </li>
            {/each}
          </ul>
        {/if}
      </section>
    </div>

    {#if excluded || clones}
      <div class="flex flex-wrap items-center gap-3 rounded-xl border border-edge/70 bg-surface/60 px-3 py-2 text-meta text-textMuted" data-testid="diagnostics-provenance-strip">
        <Layers class="h-3.5 w-3.5 shrink-0" />
        {#if excluded}
          <span>
            Excluded from dead-code scan: {excluded.not_examined} exported, {excluded.exempt} exempt
          </span>
        {/if}
        {#if clones}
          <span>
            Clones: {clones.groups.length}{#if clones.truncated} of {clones.total} (truncated){/if} group{clones.groups.length === 1 ? "" : "s"} ({clones.signed_symbols} signed, {clones.unsigned_symbols} unsigned)
          </span>
        {/if}
      </div>
    {/if}
  {:else}
    <div class="gp-notice" data-tone="unknown" role="status">
      <div class="min-w-0 flex-1">Structural health has not been queried for this repository yet.</div>
    </div>
  {/if}
</div>
