<script lang="ts">
  import { tick, untrack } from "svelte";
  import { AlertTriangle, FileDiff } from "@lucide/svelte";
  import type {
    CollisionItem,
    CollisionRisk,
    EntityCollisionKind,
    EntityCollisionVerdict,
    FileClaim,
  } from "../insights/types";
  import { getCollisionVerdicts, MAX_COLLISION_VERDICT_PATHS } from "../insights/client";
  import { validateWorkResponse } from "../work/contracts";
  import { WORK_COLLISIONS_ID, collisionFocusRequest, takeCollisionFocus } from "../ui/workCollisions";

  interface Props {
    repoPath: string;
    collisions: CollisionRisk;
    onOpenDiff: (item: CollisionItem) => void | Promise<void>;
    onFocusWorktree: (item: CollisionItem) => void | Promise<void>;
  }

  let { repoPath, collisions, onOpenDiff, onFocusWorktree }: Props = $props();

  let verdictsByPath = $state<Record<string, EntityCollisionVerdict>>({});
  let verdictsLoading = $state(false);
  let highlightedCollisionPath = $state<string | null>(null);
  let verdictEpoch = 0;
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  const VERDICT_BADGE: Record<
    EntityCollisionKind,
    { label: string; tone: "danger" | "warn" | "accent" | "ok" | "neutral" }
  > = {
    shared_symbol: { label: "Shared symbol", tone: "danger" },
    contended_line: { label: "Contended line", tone: "warn" },
    duplicate_edit: { label: "Duplicate edit", tone: "accent" },
    disjoint_symbols: { label: "Disjoint symbols", tone: "ok" },
    file_level: { label: "File level", tone: "neutral" },
  };

  async function loadCollisionVerdicts(repo: string, items: readonly CollisionItem[]): Promise<void> {
    const epoch = ++verdictEpoch;
    const paths = items.slice(0, MAX_COLLISION_VERDICT_PATHS).map((item) => item.path);
    if (paths.length === 0) {
      verdictsByPath = {};
      verdictsLoading = false;
      return;
    }
    verdictsLoading = true;
    try {
      const verdicts = await getCollisionVerdicts(repo, paths);
      validateWorkResponse("cmd_collision_verdicts", verdicts);
      if (disposed || repoPath !== repo || epoch !== verdictEpoch) return;
      const next: Record<string, EntityCollisionVerdict> = {};
      for (const verdict of verdicts) {
        next[verdict.path] = verdict;
      }
      verdictsByPath = next;
    } catch {
      // Stage 1 porcelain overlaps remain visible if Stage 2 classification is
      // cancelled or unavailable.
    } finally {
      if (!disposed && epoch === verdictEpoch) verdictsLoading = false;
    }
  }

  $effect(() => {
    const repo = repoPath;
    const items = collisions.ok ? collisions.items : [];
    const key = items.slice(0, MAX_COLLISION_VERDICT_PATHS).map((item) => item.path).join("\0");
    void key;
    untrack(() => {
      if (repo && items.length > 0) {
        void loadCollisionVerdicts(repo, items);
      } else {
        verdictEpoch += 1;
        verdictsByPath = {};
        verdictsLoading = false;
      }
    });
  });

  $effect(() => () => {
    disposed = true;
    verdictEpoch += 1;
    if (highlightTimer !== null) clearTimeout(highlightTimer);
  });

  $effect(() => {
    const pending = $collisionFocusRequest;
    const currentCollisions = collisions;
    if (!pending) return;
    const target = takeCollisionFocus();
    if (!target) return;
    const match =
      (target.filePath && currentCollisions.items.find((item) => item.path === target.filePath)) ||
      (target.worktreePath &&
        currentCollisions.items.find((item) =>
          item.worktrees.some((party) => party.path === target.worktreePath),
        )) ||
      currentCollisions.items[0];
    if (match) {
      highlightedCollisionPath = match.path;
      if (highlightTimer !== null) clearTimeout(highlightTimer);
      highlightTimer = setTimeout(() => {
        highlightTimer = null;
        highlightedCollisionPath = null;
      }, 2400);
    }
    void tick().then(() => {
      const card = document.getElementById(WORK_COLLISIONS_ID);
      if (card) card.scrollIntoView({ block: "nearest" });
    });
  });

  function verdictFor(item: CollisionItem): EntityCollisionVerdict | undefined {
    return verdictsByPath[item.path] ?? item.entity;
  }

  function verdictDetail(verdict: EntityCollisionVerdict): string {
    switch (verdict.kind) {
      case "shared_symbol":
        return verdict.shared_symbols.join(", ") || "Shared symbol";
      case "contended_line":
        return verdict.contended_lines?.length
          ? `Lines ${verdict.contended_lines.map(([s, e]) => (s === e ? `${s}` : `${s}-${e}`)).join(", ")}`
          : "Adjacent or overlapping lines";
      case "duplicate_edit":
        return "Identical hunk fingerprint";
      case "disjoint_symbols":
        return "Distinct symbols";
      case "file_level":
        return verdict.reason || "File-level overlap";
    }
  }

  function normalizeClaimPath(raw: string): string {
    return raw.replace(/^\.\//, "");
  }

  function claimsForPath(path: string): FileClaim[] {
    const all = collisions.file_claims;
    if (!all || all.length === 0) return [];
    const target = normalizeClaimPath(path);
    return all.filter((claim) => normalizeClaimPath(claim.path) === target);
  }

  function claimOwnerLabel(claim: FileClaim, item: CollisionItem): string {
    const party = item.worktrees.find((w) => w.path === claim.worktree);
    if (party?.agent_kind) return party.agent_kind;
    if (claim.session_id) return claim.session_id;
    if (claim.run_id) return claim.run_id;
    return claim.worktree.split(/[\\/]/).pop() || claim.worktree;
  }

  function formatCollisionParty(party: CollisionItem["worktrees"][number]): string {
    const leaf = party.path.split(/[\\/]/).pop() || party.path;
    if (party.agent_kind && party.branch) return `${party.agent_kind} (${party.branch})`;
    return party.agent_kind || party.branch || leaf;
  }

  const triageSummaryParts = $derived.by(() => {
    const counts: Record<EntityCollisionKind, number> = {
      shared_symbol: 0,
      contended_line: 0,
      duplicate_edit: 0,
      disjoint_symbols: 0,
      file_level: 0,
    };
    for (const item of collisions.items) {
      const verdict = verdictFor(item);
      if (verdict) counts[verdict.kind] += 1;
    }
    const order: EntityCollisionKind[] = [
      "shared_symbol",
      "contended_line",
      "duplicate_edit",
      "disjoint_symbols",
      "file_level",
    ];
    return order
      .filter((kind) => counts[kind] > 0)
      .map((kind) => ({
        kind,
        count: counts[kind],
        label: VERDICT_BADGE[kind].label,
        tone: VERDICT_BADGE[kind].tone,
      }));
  });
</script>

<section
  id={WORK_COLLISIONS_ID}
  data-testid="collision-triage-card"
  class="relative mb-3 w-full overflow-hidden rounded-xl border border-edge bg-surface text-meta"
>
  <div class="absolute inset-y-0 left-0 w-1 bg-warn" aria-hidden="true"></div>
  <div class="flex flex-wrap items-center justify-between gap-2 bg-surfaceHover/35 px-4 py-2.5 pl-5">
    <div class="flex items-center gap-2 font-medium text-textPrimary">
      <AlertTriangle size={15} class="shrink-0 text-warn" />
      <span>
        {#if collisions.overlapping_files > 0}
          {collisions.overlapping_files} file{collisions.overlapping_files === 1 ? "" : "s"} overlapping across {collisions.worktrees_involved} worktree{collisions.worktrees_involved === 1 ? "" : "s"}
        {:else}
          Overlap results are incomplete.
        {/if}
      </span>
    </div>
    <div class="flex flex-wrap items-center gap-1.5 text-micro text-textMuted">
      {#if triageSummaryParts.length > 0}
        {#each triageSummaryParts as part, idx (part.kind)}
          {#if idx > 0}<span aria-hidden="true">·</span>{/if}
          <span
            class={part.tone === "danger"
              ? "text-danger"
              : part.tone === "warn"
                ? "text-warn"
                : part.tone === "accent"
                  ? "text-accent"
                  : part.tone === "ok"
                    ? "text-ok"
                    : "text-textMuted"}
          >{part.count} {part.label}</span>
        {/each}
      {:else if verdictsLoading}
        <span>Classifying symbols…</span>
      {/if}
    </div>
  </div>

  {#if collisions.failed_worktrees > 0 || collisions.unscanned_worktrees > 0 || collisions.truncated}
    <p class="px-4 py-1.5 pl-5 text-micro text-textMuted">
      {collisions.scanned_worktrees} scanned · {collisions.failed_worktrees} failed · {collisions.unscanned_worktrees} unscanned{collisions.truncated ? " · results truncated" : ""}
    </p>
  {/if}

  {#if collisions.items.length > 0}
    <div class="space-y-1 p-1.5 pl-2.5" role="table" aria-label="Overlapping files">
      {#each collisions.items.slice(0, MAX_COLLISION_VERDICT_PATHS) as item, i (`${item.path}#${i}`)}
        {@const verdict = verdictFor(item)}
        {@const badge = verdict ? VERDICT_BADGE[verdict.kind] : null}
        {@const claims = claimsForPath(item.path)}
        {@const highlighted = highlightedCollisionPath === item.path}
        <div
          role="row"
          data-testid="collision-triage-row"
          data-collision-path={item.path}
          class="grid grid-cols-12 items-center gap-3 rounded-lg px-2.5 py-2 transition-colors hover:bg-surfaceHover/50 {highlighted ? 'bg-warn/15' : ''}"
        >
          <div role="cell" class="col-span-12 flex min-w-0 items-center gap-2 lg:col-span-4">
            <FileDiff size={14} class="shrink-0 text-textMuted" aria-hidden="true" />
            <span class="truncate font-mono text-micro text-textPrimary" title={item.path}>{item.path}</span>
          </div>

          <div role="cell" class="col-span-12 flex min-w-0 items-center gap-2 lg:col-span-3">
            {#if badge && verdict}
              <span
                class="gp-chip shrink-0 font-medium"
                data-tone={badge.tone}
                data-testid="collision-verdict-badge"
                title={verdict.reason}
              >{badge.label}</span>
              <span
                class="truncate font-mono text-micro text-textMuted tabular-nums"
                title={verdict.reason}
              >{verdictDetail(verdict)}</span>
            {:else}
              <span
                class="gp-chip shrink-0 font-medium"
                data-tone="neutral"
                data-testid="collision-verdict-badge"
              >{verdictsLoading ? "Checking…" : "File level"}</span>
            {/if}
          </div>

          <div role="cell" class="col-span-12 flex min-w-0 flex-wrap items-center gap-1.5 lg:col-span-3">
            <span
              class="truncate font-mono text-micro text-textMuted"
              title={item.worktrees.map(formatCollisionParty).join(", ")}
            >{item.worktrees.map(formatCollisionParty).join(", ")}</span>
            {#each claims.slice(0, 2) as claim, claimIdx (`${claim.worktree}:${claim.ts_ms}:${claimIdx}`)}
              <span
                class="gp-chip shrink-0"
                data-tone="accent"
                data-testid="collision-claim-tag"
                title={`${claim.source === "declared" ? "Declared" : "Observed"} claim in ${claim.worktree}`}
              >Claimed by {claimOwnerLabel(claim, item)}</span>
            {/each}
          </div>

          <div role="cell" class="col-span-12 flex items-center justify-end gap-1.5 lg:col-span-2">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              data-testid="collision-open-diff"
              onclick={() => void onOpenDiff(item)}
            >Open diff</button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="collision-focus-worktree"
              onclick={() => void onFocusWorktree(item)}
            >Focus worktree</button>
          </div>
        </div>
      {/each}
    </div>
    {#if collisions.items.length > MAX_COLLISION_VERDICT_PATHS}
      <p class="px-4 pb-2 pl-5 text-micro text-textMuted">
        Showing {MAX_COLLISION_VERDICT_PATHS} of {collisions.items.length} reported overlapping paths.
      </p>
    {/if}
  {/if}
</section>
