<script lang="ts">
  import {
    AlertTriangle,
    FileCode2,
    GitFork,
    Lock,
    Radar,
    RefreshCw,
    X,
  } from "@lucide/svelte";
  import type {
    CollisionItem,
    CollisionParty,
    EntityCollisionKind,
    FileClaim,
    LocalBlastEntry,
  } from "../insights/types";
  import {
    collisionRadarStore,
    type RadarFilter,
  } from "../stores/collisionRadarStore";
  import { LAYERS } from "../ui/layers";

  interface Props {
    onInspectDiff?: (filePath: string, worktreePath?: string) => void;
    onFocusWorktree?: (worktreePath: string) => void;
    onJumpToAgent?: (party: CollisionParty) => void;
  }

  let {
    onInspectDiff,
    onFocusWorktree,
    onJumpToAgent,
  }: Props = $props();

  type SeverityBadge = {
    label: string;
    tone: "danger" | "warn" | "ok" | "accent" | "neutral";
  };

  interface RadarRow {
    path: string;
    shortName: string;
    item: CollisionItem | null;
    claims: FileClaim[];
    blastOut: LocalBlastEntry[];
    blastIn: LocalBlastEntry[];
    badge: SeverityBadge;
    countLabel: string;
    isConflict: boolean;
    hasBlast: boolean;
    hasClaims: boolean;
    severityRank: number;
  }

  function badgeForKind(kind: EntityCollisionKind | undefined): SeverityBadge {
    switch (kind) {
      case "shared_symbol":
        return { label: "Shared symbol", tone: "danger" };
      case "contended_line":
        return { label: "Contended line", tone: "warn" };
      case "structural_duplicate":
        return { label: "Structural duplicate", tone: "accent" };
      case "disjoint_symbols":
        return { label: "Disjoint symbols", tone: "ok" };
      default:
        return { label: "File overlap", tone: "warn" };
    }
  }

  function rankForKind(kind: EntityCollisionKind | undefined): number {
    switch (kind) {
      case "shared_symbol":
        return 0;
      case "contended_line":
        return 1;
      case "file_level":
      case undefined:
        return 2;
      case "structural_duplicate":
        return 3;
      case "disjoint_symbols":
        return 4;
    }
  }

  function shortPath(path: string): string {
    if (!path) return "";
    const parts = path.split("/");
    if (parts.length <= 2) return path;
    const file = parts[parts.length - 1];
    const parent = parts[parts.length - 2];
    if (file === "mod.rs" || file === "index.ts" || file === "index.js") {
      return `${parent}/${file}`;
    }
    return file;
  }

  function formatRelativeAge(tsMs: number): string {
    const diffSec = Math.max(0, Math.floor((Date.now() - tsMs) / 1000));
    if (diffSec < 60) return "just now";
    const mins = Math.floor(diffSec / 60);
    if (mins < 60) return `${mins}m ago`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return `${hours}h ago`;
    return `${Math.floor(hours / 24)}d ago`;
  }

  function partyLabel(party: CollisionParty): string {
    const agent = party.agent_kind || "worktree";
    const branch = party.branch || party.path.split("/").pop() || party.path;
    return `${agent} (${branch})`;
  }

  function claimOwner(claim: FileClaim): string {
    return claim.session_id || claim.run_id || claim.worktree.split("/").pop() || "agent";
  }

  function shortSha(sha: string | undefined): string {
    if (!sha) return "";
    return sha.slice(0, 7);
  }

  const state = $derived($collisionRadarStore);
  const risk = $derived(state.snapshot?.risk ?? null);

  const allRows = $derived.by((): RadarRow[] => {
    if (!risk) return [];
    const claimsByPath = new Map<string, FileClaim[]>();
    for (const claim of risk.file_claims ?? []) {
      const list = claimsByPath.get(claim.path) ?? [];
      list.push(claim);
      claimsByPath.set(claim.path, list);
    }

    const blastBySource = new Map<string, LocalBlastEntry[]>();
    const blastByTarget = new Map<string, LocalBlastEntry[]>();
    for (const entry of risk.local_blast ?? []) {
      const outList = blastBySource.get(entry.source_file) ?? [];
      outList.push(entry);
      blastBySource.set(entry.source_file, outList);

      const inList = blastByTarget.get(entry.target_file) ?? [];
      inList.push(entry);
      blastByTarget.set(entry.target_file, inList);
    }

    const rows: RadarRow[] = [];
    const seen = new Set<string>();

    for (const item of risk.items) {
      seen.add(item.path);
      const kind = item.entity?.kind;
      const claims = claimsByPath.get(item.path) ?? [];
      const blastOut = blastBySource.get(item.path) ?? [];
      const blastIn = blastByTarget.get(item.path) ?? [];
      const isConflict =
        kind === "shared_symbol" ||
        kind === "contended_line" ||
        kind === "file_level" ||
        kind === undefined;
      const agents = item.worktrees.length;
      rows.push({
        path: item.path,
        shortName: shortPath(item.path),
        item,
        claims,
        blastOut,
        blastIn,
        badge: badgeForKind(kind),
        countLabel: `${agents} ${agents === 1 ? "agent" : "agents"}`,
        isConflict,
        hasBlast: blastOut.length > 0 || blastIn.length > 0,
        hasClaims: claims.length > 0,
        severityRank: rankForKind(kind),
      });
    }

    for (const [targetFile, entries] of blastByTarget.entries()) {
      if (seen.has(targetFile)) continue;
      seen.add(targetFile);
      const claims = claimsByPath.get(targetFile) ?? [];
      rows.push({
        path: targetFile,
        shortName: shortPath(targetFile),
        item: null,
        claims,
        blastOut: [],
        blastIn: entries,
        badge: { label: "Blast radius", tone: "neutral" },
        countLabel: `${entries.length} ${entries.length === 1 ? "caller" : "callers"}`,
        isConflict: false,
        hasBlast: true,
        hasClaims: claims.length > 0,
        severityRank: 5,
      });
    }

    for (const [claimPath, claims] of claimsByPath.entries()) {
      if (seen.has(claimPath)) continue;
      seen.add(claimPath);
      rows.push({
        path: claimPath,
        shortName: shortPath(claimPath),
        item: null,
        claims,
        blastOut: [],
        blastIn: [],
        badge: { label: "Active claim", tone: "accent" },
        countLabel: `${claims.length} ${claims.length === 1 ? "claim" : "claims"}`,
        isConflict: false,
        hasBlast: false,
        hasClaims: true,
        severityRank: 6,
      });
    }

    rows.sort((a, b) => a.severityRank - b.severityRank || a.path.localeCompare(b.path));
    return rows;
  });

  const filterCounts = $derived({
    all: allRows.length,
    conflicts: allRows.filter((r) => r.isConflict).length,
    blast: allRows.filter((r) => r.hasBlast).length,
    claims: allRows.filter((r) => r.hasClaims).length,
  });

  const filteredRows = $derived.by(() => {
    switch (state.filter) {
      case "conflicts":
        return allRows.filter((r) => r.isConflict);
      case "blast":
        return allRows.filter((r) => r.hasBlast);
      case "claims":
        return allRows.filter((r) => r.hasClaims);
      default:
        return allRows;
    }
  });

  const selectedRow = $derived.by(() => {
    if (filteredRows.length === 0) return null;
    if (state.selectedPath) {
      const exact = filteredRows.find((r) => r.path === state.selectedPath);
      if (exact) return exact;
    }
    return filteredRows[0];
  });

  const primaryWorktreePath = $derived(
    selectedRow?.item?.worktrees[0]?.path ??
      selectedRow?.claims[0]?.worktree ??
      state.repoPath ??
      undefined,
  );

  const FILTERS: { id: RadarFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "conflicts", label: "Conflicts" },
    { id: "blast", label: "Blast radius" },
    { id: "claims", label: "Claims" },
  ];

  function onKeydown(event: KeyboardEvent) {
    if (state.open && event.key === "Escape") {
      event.preventDefault();
      collisionRadarStore.closeDrawer();
    }
  }
</script>

<svelte:window onkeydown={onKeydown} />

{#if state.open}
  <div
    class="fixed inset-0 flex justify-end gp-scrim"
    style:z-index={LAYERS.MODAL}
    data-testid="collision-radar-backdrop"
  >
    <button
      type="button"
      class="flex-1 cursor-default bg-transparent border-0 p-0"
      aria-label="Close Collision Radar"
      onclick={() => collisionRadarStore.closeDrawer()}
    ></button>

    <section
      aria-label="Collision Radar"
      data-testid="collision-radar-drawer"
      class="h-full w-[65%] min-w-[34rem] max-w-[58rem] bg-surface flex flex-col shadow-2xl"
    >
      <!-- Drawer Header -->
      <div class="px-4 py-3 bg-surface flex items-center justify-between gap-3 shrink-0">
        <div class="flex items-center gap-3 min-w-0">
          <div class="flex items-center gap-2 shrink-0">
            <Radar size={16} class="text-danger shrink-0" aria-hidden="true" />
            <h2 class="text-section font-semibold text-textPrimary m-0">Collision Radar</h2>
          </div>

          <div class="gp-segmented shrink-0" role="tablist" aria-label="Collision severity filters">
            {#each FILTERS as tab (tab.id)}
              <button
                type="button"
                role="tab"
                aria-selected={state.filter === tab.id}
                data-active={state.filter === tab.id ? "true" : "false"}
                data-testid="radar-filter-{tab.id}"
                class="gp-seg-btn text-micro! inline-flex items-center gap-1"
                onclick={() => collisionRadarStore.setFilter(tab.id)}
              >
                <span>{tab.label}</span>
                <span class="tabular-nums text-textMuted">{filterCounts[tab.id]}</span>
              </button>
            {/each}
          </div>
        </div>

        <div class="flex items-center gap-1 shrink-0">
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Refresh Collision Radar"
            title="Refresh Collision Radar"
            disabled={state.loading}
            onclick={() => collisionRadarStore.refresh()}
          >
            <RefreshCw size={14} class={state.loading ? "animate-spin" : ""} />
          </button>
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Close Collision Radar"
            data-testid="collision-radar-close"
            onclick={() => collisionRadarStore.closeDrawer()}
          >
            <X size={15} />
          </button>
        </div>
      </div>

      {#if state.error}
        <div class="mx-4 mb-2 px-3 py-2 rounded-lg border border-edge bg-danger/10 text-danger text-meta flex items-center gap-2">
          <AlertTriangle size={14} class="shrink-0" />
          <span class="truncate">{state.error}</span>
        </div>
      {/if}

      <!-- Two-Pane Split Layout -->
      <div class="flex flex-1 min-h-0">
        <!-- Left Pane: File List -->
        <div
          class="w-[38%] bg-background flex flex-col overflow-y-auto p-2.5 gap-1"
          data-testid="collision-radar-list"
        >
          {#if filteredRows.length === 0}
            <div class="flex-1 flex flex-col items-center justify-center p-6 text-center text-meta text-textMuted">
              {#if state.loading}
                <p class="m-0">Scanning worktrees and AST symbols…</p>
              {:else}
                <p class="m-0">No matching collisions, claims, or blast-radius files.</p>
              {/if}
            </div>
          {:else}
            {#each filteredRows as row (row.path)}
              {@const active = selectedRow?.path === row.path}
              <button
                type="button"
                data-testid="collision-radar-row"
                data-path={row.path}
                aria-current={active ? "true" : undefined}
                class="w-full text-left px-3 py-2.5 rounded-lg border flex flex-col gap-1.5 transition-colors {active
                  ? 'bg-surface border-edge'
                  : 'bg-transparent border-transparent hover:bg-surfaceHover/60'}"
                onclick={() => collisionRadarStore.selectPath(row.path)}
              >
                <div class="flex items-center justify-between gap-2 min-w-0">
                  <span class="font-mono text-meta font-medium text-textPrimary truncate">{row.shortName}</span>
                  <span class="text-micro text-textMuted shrink-0 tabular-nums">{row.countLabel}</span>
                </div>
                <div class="flex items-center gap-1.5 flex-wrap">
                  <span class="gp-chip" data-tone={row.badge.tone}>{row.badge.label}</span>
                </div>
              </button>
            {/each}
          {/if}
        </div>

        <!-- Right Pane: Selected File Inspector -->
        <div class="flex-1 flex flex-col min-w-0 bg-surface" data-testid="collision-radar-inspector">
          {#if selectedRow}
            <div class="flex-1 overflow-y-auto p-4 flex flex-col gap-4">
              <!-- File Path Header -->
              <div class="flex items-center justify-between pb-1 gap-2">
                <div class="flex items-center gap-2 min-w-0">
                  <FileCode2 size={15} class="text-textMuted shrink-0" aria-hidden="true" />
                  <span class="font-mono text-meta text-textPrimary truncate" title={selectedRow.path}>
                    {selectedRow.path}
                  </span>
                </div>
                {#if selectedRow.item?.entity?.source}
                  <span class="gp-chip shrink-0" data-tone="neutral">
                    {selectedRow.item.entity.source === "ast" ? "In-process AST" : "DevMap"}
                  </span>
                {/if}
              </div>

              <!-- Top Verdict Summary -->
              <div class="p-3 rounded-lg bg-background border border-edge flex flex-col gap-2.5">
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <span class="gp-chip" data-tone={selectedRow.badge.tone}>{selectedRow.badge.label}</span>
                  {#if selectedRow.item?.entity?.merge_base}
                    <span class="font-mono text-micro text-textMuted">
                      Verified against common merge-base
                      <span class="text-textPrimary">{shortSha(selectedRow.item.entity.merge_base)}</span>
                    </span>
                  {/if}
                </div>

                {#if selectedRow.item?.entity?.shared_symbols.length}
                  <div class="flex items-center gap-2 flex-wrap pt-1">
                    <span class="text-micro text-textMuted">AST symbol</span>
                    {#each selectedRow.item.entity.shared_symbols as sym (sym)}
                      <code class="px-2 py-0.5 rounded bg-surface border border-edge font-mono text-meta text-accent">
                        {sym}
                      </code>
                    {/each}
                  </div>
                {:else if selectedRow.item?.entity?.contended_lines?.length}
                  <div class="flex items-center gap-2 flex-wrap pt-1">
                    <span class="text-micro text-textMuted">Contended lines</span>
                    {#each selectedRow.item.entity.contended_lines as [start, end], idx (`${start}-${end}-${idx}`)}
                      <code class="px-2 py-0.5 rounded bg-surface border border-edge font-mono text-meta text-warn">
                        {start === end ? `L${start}` : `L${start}–L${end}`}
                      </code>
                    {/each}
                  </div>
                {/if}

                {#if selectedRow.item?.entity?.reason}
                  <p class="m-0 text-meta text-textMuted">{selectedRow.item.entity.reason}</p>
                {/if}
              </div>

              <!-- Parties Section -->
              {#if selectedRow.item && selectedRow.item.worktrees.length > 0}
                <div class="flex flex-col gap-2">
                  <h3 class="m-0 gp-label">Parties</h3>
                  <div class="flex flex-col gap-1.5">
                    {#each selectedRow.item.worktrees as party, idx (party.path)}
                      <div class="px-3 py-2.5 rounded-lg bg-background border border-edge flex items-center justify-between gap-2">
                        <div class="flex items-center gap-2.5 min-w-0">
                          <span
                            class="w-2 h-2 rounded-full shrink-0 {idx === 0 ? 'bg-accent' : 'bg-warn'}"
                            aria-hidden="true"
                          ></span>
                          <span class="font-mono text-meta text-textPrimary truncate" title={party.path}>
                            {partyLabel(party)}
                          </span>
                        </div>
                        <button
                          type="button"
                          class="gp-btn shrink-0"
                          data-size="sm"
                          data-testid="radar-jump-agent"
                          onclick={() => onJumpToAgent?.(party)}
                        >
                          Jump to agent
                        </button>
                      </div>
                    {/each}
                  </div>
                </div>
              {/if}

              <!-- Active File Claims Section -->
              {#if selectedRow.claims.length > 0}
                <div class="flex flex-col gap-2">
                  <h3 class="m-0 gp-label">Active file claims</h3>
                  <div class="flex flex-col gap-1.5">
                    {#each selectedRow.claims as claim, idx (`${claim.worktree}-${claim.ts_ms}-${idx}`)}
                      <div class="px-3 py-2.5 rounded-lg bg-background border border-edge flex items-center justify-between gap-2">
                        <div class="flex items-center gap-2 min-w-0">
                          <Lock size={14} class="text-accent shrink-0" aria-hidden="true" />
                          <span class="text-meta text-textPrimary truncate">
                            {claim.source === "declared" ? "Declared" : "Observed"} claim by {claimOwner(claim)} · {formatRelativeAge(claim.ts_ms)}
                          </span>
                        </div>
                      </div>
                    {/each}
                  </div>
                </div>
              {/if}

              <!-- Local Blast Radius Section -->
              {#if selectedRow.blastOut.length > 0 || selectedRow.blastIn.length > 0}
                <div class="flex flex-col gap-2">
                  <h3 class="m-0 gp-label">Local blast radius</h3>
                  <div class="flex flex-col gap-1.5">
                    {#each selectedRow.blastOut as entry, idx (`out-${entry.target_file}-${entry.caller_symbol}-${idx}`)}
                      <div class="px-3 py-2.5 rounded-lg bg-background border border-edge flex items-center justify-between gap-2">
                        <div class="flex items-center gap-2 min-w-0">
                          <GitFork size={14} class="text-textMuted shrink-0" aria-hidden="true" />
                          <span class="font-mono text-meta text-textPrimary truncate">
                            {entry.target_file} → {entry.caller_symbol || entry.target_symbol}
                          </span>
                        </div>
                      </div>
                    {/each}
                    {#each selectedRow.blastIn as entry, idx (`in-${entry.source_file}-${entry.target_symbol}-${idx}`)}
                      <div class="px-3 py-2.5 rounded-lg bg-background border border-edge flex items-center justify-between gap-2">
                        <div class="flex items-center gap-2 min-w-0">
                          <GitFork size={14} class="text-textMuted shrink-0" aria-hidden="true" />
                          <span class="font-mono text-meta text-textPrimary truncate">
                            Depends on {entry.source_file} → {entry.target_symbol}
                          </span>
                        </div>
                      </div>
                    {/each}
                  </div>
                </div>
              {/if}
            </div>

            <!-- Footer Action Bar -->
            <div class="px-4 py-3 bg-background/40 flex items-center justify-end gap-2.5 shrink-0">
              {#if primaryWorktreePath}
                <button
                  type="button"
                  class="gp-btn"
                  data-testid="radar-focus-worktree"
                  onclick={() => onFocusWorktree?.(primaryWorktreePath)}
                >
                  Focus worktree
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-testid="radar-inspect-diff"
                onclick={() => onInspectDiff?.(selectedRow.path, primaryWorktreePath)}
              >
                Inspect diff
              </button>
            </div>
          {:else}
            <div class="flex-1 flex items-center justify-center p-8 text-meta text-textMuted">
              Select a file from the left pane to inspect AST verdicts, active claims, and local blast radius.
            </div>
          {/if}
        </div>
      </div>
    </section>
  </div>
{/if}
