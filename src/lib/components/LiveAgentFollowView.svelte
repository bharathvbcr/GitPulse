<script lang="ts">
  /**
   * Live Agent Following control plane view.
   *
   * Designed for high-scannability supervision of multiple concurrent coding
   * agents at a glance without clutter:
   * - Real-time active progress & subagent status
   * - Structured execution plans (completed / in-progress / pending checklist)
   * - Live modified-file lists with churn & artifact markers
   * - Deterministic code-change fingerprints (`fp-xxxxxxxx`)
   * - Cross-worktree & cross-agent collision detection radar & inline badges
   */
  import {
    Activity,
    AlertCircle,
    ArrowUpRight,
    Bot,
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Circle,
    CircleAlert,
    FileCode2,
    FileDiff,
    Fingerprint,
    FolderOpen,
    GitCompareArrows,
    ListChecks,
    Loader2,
    Search,
    ShieldAlert,
    SquareTerminal,
    X,
  } from "@lucide/svelte";
  import {
    collisionKindLabel,
    formatContendedLines,
    type CollisionInsight,
    type CollisionSeverity,
  } from "../agents/changeFingerprint";
  import {
    countLiveFollowFilters,
    filterLiveFollowCards,
    type LiveAgentCard,
    type LiveFollowFilter,
    type LiveFollowSnapshot,
  } from "../agents/liveFollow";
  import type { AgentRow } from "../agents/plane";
  import type { MaviAgentRow } from "../mavi/agentsRows";
  import { formatAge } from "../storage/format";
  import type { TabKind } from "../terminal/tabs";
  import { agentKindLabel } from "../work/agentWorktree";
  import EmptyState from "./EmptyState.svelte";
  import LauncherIcon from "./LauncherIcon.svelte";
  import RepoLogo from "./RepoLogo.svelte";

  interface Props {
    snapshot: LiveFollowSnapshot;
    now: number;
    macos?: boolean;
    compact?: boolean;
    initialFilter?: LiveFollowFilter;
    onShowTerminal?: (row: AgentRow) => void;
    onOpenTask?: (row: AgentRow) => void;
    onReviewChanges?: (row: AgentRow) => void;
    onOpenCheckout?: (row: AgentRow) => void;
    onOpenMavi?: (row: MaviAgentRow) => void;
  }

  let {
    snapshot,
    now,
    macos = false,
    compact = false,
    initialFilter = "all",
    onShowTerminal,
    onOpenTask,
    onReviewChanges,
    onOpenCheckout,
    onOpenMavi,
  }: Props = $props();

  const PLAN_PREVIEW_LIMIT = 4;
  const FILES_PREVIEW_LIMIT = 5;

  // Justified: initialFilter intentionally seeds local filter state once on mount.
  // svelte-ignore state_referenced_locally
  let activeFilter = $state<LiveFollowFilter>(initialFilter);
  let searchQuery = $state("");
  let radarCollapsed = $state(false);
  let expandedPlans = $state<ReadonlySet<string>>(new Set());
  let expandedFiles = $state<ReadonlySet<string>>(new Set());

  const filterCounts = $derived(countLiveFollowFilters(snapshot.cards));
  const visibleCards = $derived(filterLiveFollowCards(snapshot.cards, activeFilter, searchQuery));

  const FILTERS: { id: LiveFollowFilter; label: string }[] = [
    { id: "all", label: "All" },
    { id: "active", label: "Active" },
    { id: "colliding", label: "Colliding" },
    { id: "plan", label: "With plan" },
    { id: "attention", label: "Needs action" },
  ];

  function launcherKindFor(kind: string): TabKind {
    const k = kind.trim().toLowerCase();
    if (k === "claude" || k === "claude code" || k === "claude-code") return "claude";
    if (k === "agy" || k === "antigravity") return "agy";
    if (k === "codex" || k === "grok" || k === "manvi" || k === "shell" || k === "browser" || k === "file") {
      return k;
    }
    return "shell";
  }

  function severityTone(severity: CollisionSeverity): "danger" | "warn" | "info" {
    if (severity === "critical") return "danger";
    if (severity === "high" || severity === "medium") return "warn";
    return "info";
  }

  function phaseTone(card: LiveAgentCard): "danger" | "warn" | "accent" | "ok" | "neutral" {
    if (card.phase === "error") return "danger";
    if (card.phase === "needs-action") return "warn";
    if (card.phase === "working") return "accent";
    if (card.phase === "finished") return "ok";
    return "neutral";
  }

  function togglePlanExpanded(cardId: string) {
    const next = new Set(expandedPlans);
    if (next.has(cardId)) next.delete(cardId);
    else next.add(cardId);
    expandedPlans = next;
  }

  function toggleFilesExpanded(cardId: string) {
    const next = new Set(expandedFiles);
    if (next.has(cardId)) next.delete(cardId);
    else next.add(cardId);
    expandedFiles = next;
  }

  function collisionForFile(card: LiveAgentCard, path: string): CollisionInsight | undefined {
    return card.collisions.find((c) => c.path === path);
  }

  function fingerprintTooltip(card: LiveAgentCard): string {
    const fp = card.fingerprint;
    if (fp.fileCount === 0) return "No code files observed yet";
    const churn =
      fp.totalAdded > 0 || fp.totalRemoved > 0 ? ` · +${fp.totalAdded} -${fp.totalRemoved}` : "";
    const state = fp.delta === "changed" ? " · updated" : fp.delta === "steady" ? " · steady" : "";
    return `Code-change fingerprint ${fp.digest} (paths ${fp.pathDigest}) · ${fp.fileCount} ${fp.fileCount === 1 ? "file" : "files"}${churn}${state}`;
  }

  function statusBadgeLabel(status: string | null, artifact: boolean): string {
    if (artifact) return "Plan";
    if (!status) return "M";
    if (status === "applied") return "M";
    if (status === "proposed") return "Prop";
    if (status === "plan") return "Plan";
    if (status === "??") return "New";
    return status.slice(0, 4).toUpperCase();
  }
</script>

<div class="flex-1 min-h-0 min-w-0 flex flex-col" data-testid="live-follow-view">
  <!-- Compact telemetry + filter toolbar for rapid multi-agent scanning -->
  <div
    class="shrink-0 min-w-0 flex flex-wrap items-center gap-x-3 gap-y-1.5 px-3.5 py-2"
    data-testid="live-follow-toolbar"
  >
    <div class="relative min-w-56 flex-1 max-w-80" data-width-cap="follow search field">
      <Search
        size={12}
        class="pointer-events-none absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted"
        aria-hidden="true"
      />
      <input
        type="text"
        role="searchbox"
        class="gp-field w-full pl-7 pr-7"
        data-testid="live-follow-search"
        placeholder="Filter agents, files, plans, fingerprints…"
        aria-label="Filter followed agents, files, plans, or fingerprints"
        bind:value={searchQuery}
      />
      {#if searchQuery}
        <button
          type="button"
          class="gp-icon-btn absolute right-1 top-1/2 -translate-y-1/2"
          data-size="sm"
          aria-label="Clear filter"
          title="Clear filter"
          onclick={() => (searchQuery = "")}
        >
          <X size={11} />
        </button>
      {/if}
    </div>

    <div class="flex min-w-0 max-w-full items-center gap-1.5" role="group" aria-label="Follow filter">
      <div class="gp-segmented gp-header-scroll min-w-0 max-w-full flex-nowrap" class:gp-liquid-tabs={macos}>
        {#each FILTERS as item (item.id)}
          {@const count = filterCounts[item.id]}
          <button
            type="button"
            class="gp-seg-btn inline-flex items-center gap-1.5 shrink-0 whitespace-nowrap text-meta!"
            data-active={activeFilter === item.id}
            aria-pressed={activeFilter === item.id}
            data-testid="live-follow-filter-{item.id}"
            onclick={() => (activeFilter = item.id)}
          >
            <span>{item.label}</span>
            {#if count > 0}
              <span
                class="gp-chip"
                data-kind="count"
                data-size="inline"
                data-tone={item.id === "colliding" ? "danger" : item.id === "attention" ? "warn" : "neutral"}
              >
                {count}
              </span>
            {/if}
          </button>
        {/each}
      </div>
    </div>

    <div class="ml-auto flex flex-wrap items-center gap-1.5 text-meta" data-testid="live-follow-summary">
      <span class="gp-chip" data-tone={snapshot.summary.activeAgents > 0 ? "accent" : "neutral"}>
        <Activity size={11} aria-hidden="true" />
        <span class="tabular-nums">{snapshot.summary.activeAgents} active</span>
      </span>
      {#if snapshot.summary.planTotal > 0}
        <span class="gp-chip" data-tone="neutral">
          <ListChecks size={11} aria-hidden="true" />
          <span class="tabular-nums">{snapshot.summary.planCompleted}/{snapshot.summary.planTotal} steps</span>
        </span>
      {/if}
      <span class="gp-chip" data-tone="neutral">
        <FileCode2 size={11} aria-hidden="true" />
        <span class="tabular-nums">{snapshot.summary.totalModifiedFiles} files</span>
      </span>
      {#if snapshot.summary.totalCollisions > 0}
        <span
          class="gp-chip font-medium"
          data-tone={snapshot.summary.criticalCollisions > 0 ? "danger" : "warn"}
          data-testid="live-follow-collision-count"
        >
          <GitCompareArrows size={11} aria-hidden="true" />
          <span class="tabular-nums">
            {snapshot.summary.totalCollisions} {snapshot.summary.totalCollisions === 1 ? "collision" : "collisions"}
          </span>
        </span>
      {/if}
    </div>
  </div>

  <div class="gp-page">
    <div class="gp-page-body flex flex-col gap-3">
      <!-- Scan-coverage honesty notice -->
      {#if !snapshot.coverage.scanComplete}
        <div class="gp-notice" data-tone="unknown" data-testid="live-follow-coverage-gap" role="status">
          <CircleAlert size={13} class="shrink-0" aria-hidden="true" />
          <span class="text-meta">
            Collision scan is partial
            {#if snapshot.coverage.unscannedWorktrees > 0}
              ({snapshot.coverage.unscannedWorktrees} unscanned)
            {/if}
            {#if snapshot.coverage.failedWorktrees > 0}
              ({snapshot.coverage.failedWorktrees} unreadable)
            {/if}
            — live fingerprint overlaps are still checked, but an empty collision list is not a full clearance.
          </span>
        </div>
      {/if}

      <!-- Cross-worktree / cross-agent Collision Radar -->
      {#if snapshot.collisions.length > 0}
        <section
          class="gp-card p-3 flex flex-col gap-2"
          data-testid="live-follow-collision-radar"
          aria-label="Cross-worktree and cross-agent collision insights"
        >
          <div class="flex flex-wrap items-center gap-2 min-w-0">
            <GitCompareArrows
              size={14}
              class={snapshot.summary.criticalCollisions > 0 ? "text-danger shrink-0" : "text-warn shrink-0"}
              aria-hidden="true"
            />
            <h2 class="m-0 text-xs font-semibold text-textPrimary">Collision insights</h2>
            <span
              class="gp-chip font-medium"
              data-tone={snapshot.summary.criticalCollisions > 0 ? "danger" : "warn"}
            >
              {snapshot.collisions.length} overlapping {snapshot.collisions.length === 1 ? "file" : "files"}
            </span>
            {#if snapshot.summary.criticalCollisions > 0}
              <span class="gp-chip font-medium" data-tone="danger">
                {snapshot.summary.criticalCollisions} critical
              </span>
            {/if}
            <button
              type="button"
              class="gp-icon-btn ml-auto"
              data-size="sm"
              aria-expanded={!radarCollapsed}
              aria-label="{radarCollapsed ? 'Expand' : 'Collapse'} collision insights"
              onclick={() => (radarCollapsed = !radarCollapsed)}
            >
              {#if radarCollapsed}<ChevronRight size={12} />{:else}<ChevronDown size={12} />{/if}
            </button>
          </div>

          {#if !radarCollapsed}
            <ul role="list" class="flex flex-col gap-1.5 max-h-56 overflow-y-auto">
              {#each snapshot.collisions as insight (insight.id)}
                {@const tone = severityTone(insight.severity)}
                <li
                  class="rounded-md bg-surface/70 px-2.5 py-2 flex flex-col gap-1"
                  data-testid="live-follow-collision-item"
                  data-severity={insight.severity}
                  data-kind={insight.kind}
                >
                  <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                    <span class="gp-chip font-medium" data-tone={tone}>
                      {#if tone === "danger"}
                        <AlertCircle size={11} aria-hidden="true" />
                      {:else}
                        <ShieldAlert size={11} aria-hidden="true" />
                      {/if}
                      <span>{collisionKindLabel(insight.kind)}</span>
                    </span>
                    <code class="text-meta font-medium text-textPrimary truncate">{insight.path}</code>
                    <span class="text-micro text-textMuted shrink-0">{insight.repoLabel}</span>
                    {#if insight.sharedSymbols.length > 0}
                      <span class="gp-chip" data-tone="danger" data-size="inline">
                        {insight.sharedSymbols.slice(0, 3).join(", ")}
                      </span>
                    {/if}
                    {#if insight.contendedLines.length > 0}
                      <span class="gp-chip tabular-nums" data-tone="danger" data-size="inline">
                        {formatContendedLines(insight.contendedLines)}
                      </span>
                    {/if}
                  </div>
                  <p class="m-0 text-meta text-textSecondary">{insight.reason}</p>
                  <div class="flex flex-wrap items-center gap-1.5 text-micro text-textMuted">
                    <span>Involved:</span>
                    {#each insight.parties as party, pIdx (`${party.worktreePath}:${party.agentId ?? pIdx}`)}
                      <span class="gp-chip" data-tone="neutral" data-size="inline">
                        <span>{party.label}</span>
                        {#if party.branch && party.branch !== party.label}
                          <span class="text-textMuted">({party.branch})</span>
                        {/if}
                        {#if party.fingerprint && party.fingerprint !== "fp-empty"}
                          <code class="text-textMuted">{party.fingerprint}</code>
                        {/if}
                      </span>
                    {/each}
                  </div>
                </li>
              {/each}
            </ul>
          {/if}
        </section>
      {/if}

      <!-- Concurrent Agent Cards Grid -->
      {#if visibleCards.length === 0}
        <div data-testid="live-follow-empty">
          {#if snapshot.cards.length === 0}
            <EmptyState
              compact
              icon={Bot}
              title="No agents to follow yet"
              hint="Start a coding agent in any open repository or worktree to follow its live progress, execution plan, modified files, and collision insights here."
            />
          {:else}
            <EmptyState
              compact
              icon={Search}
              title="No agents match this filter"
              hint="Clear the search query or switch back to All to see every concurrent agent."
              action={{
                label: "Show all agents",
                onClick: () => {
                  activeFilter = "all";
                  searchQuery = "";
                },
                icon: X,
              }}
            />
          {/if}
        </div>
      {:else}
        <div
          class="grid grid-cols-1 xl:grid-cols-2 gap-3"
          data-testid="live-follow-grid"
        >
          {#each visibleCards as card (card.id)}
            {@const pTone = phaseTone(card)}
            {@const planOpen = expandedPlans.has(card.id)}
            {@const filesOpen = expandedFiles.has(card.id)}
            {@const shownSteps = planOpen ? card.plan.steps : card.plan.steps.slice(0, PLAN_PREVIEW_LIMIT)}
            {@const hiddenSteps = card.plan.steps.length - shownSteps.length}
            {@const shownFiles = filesOpen ? card.modifiedFiles : card.modifiedFiles.slice(0, FILES_PREVIEW_LIMIT)}
            {@const hiddenFiles = card.modifiedFiles.length - shownFiles.length}
            <article
              class="gp-card {compact ? 'p-2.5 gap-2' : 'p-3.5 gap-2.5'} flex flex-col min-w-0"
              data-testid="live-follow-card"
              data-card-id={card.id}
              data-phase={card.phase}
              data-colliding={card.collisions.length > 0 ? "true" : "false"}
            >
              <!-- 1. Card Header: Identity, Live Status, Fingerprint -->
              <header class="flex items-start gap-2 min-w-0">
                <LauncherIcon kind={launcherKindFor(card.launcher || card.kind)} size={15} class="mt-0.5 shrink-0" />
                <div class="min-w-0 flex-1">
                  <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                    <h3 class="m-0 text-xs font-semibold text-textPrimary truncate">{card.session}</h3>
                    <span class="gp-chip font-medium" data-tone={pTone} data-testid="live-follow-phase">
                      {#if card.phase === "working"}
                        <Loader2 size={10} class="gp-follow-spinner animate-spin shrink-0" aria-hidden="true" />
                      {:else if card.phase === "error"}
                        <AlertCircle size={10} aria-hidden="true" />
                      {:else if card.phase === "needs-action"}
                        <ShieldAlert size={10} aria-hidden="true" />
                      {:else if card.phase === "finished"}
                        <CheckCircle2 size={10} aria-hidden="true" />
                      {/if}
                      <span>{card.phaseLabel}</span>
                    </span>
                    {#if card.lastActivityAt !== null && card.lastActivityAt > 0}
                      <span class="text-micro text-textMuted tabular-nums shrink-0">
                        {formatAge(card.lastActivityAt, now)}
                      </span>
                    {/if}
                  </div>
                  <div class="mt-0.5 flex flex-wrap items-center gap-1.5 text-meta text-textMuted min-w-0">
                    <span>{agentKindLabel(card.kind)}</span>
                    <span aria-hidden="true">·</span>
                    {#if card.repoPath}
                      <RepoLogo path={card.repoPath} name={card.repoLabel} size={13} />
                    {/if}
                    <span class="truncate">{card.repoLabel}</span>
                    {#if card.checkout && card.checkout !== card.repoLabel}
                      <span aria-hidden="true">·</span>
                      <span class="truncate text-textSecondary">{card.checkout}</span>
                    {/if}
                  </div>
                </div>
                <span
                  class="gp-chip shrink-0 tabular-nums"
                  data-tone={card.fingerprint.delta === "changed" ? "accent" : "neutral"}
                  data-testid="live-follow-fingerprint"
                  title={fingerprintTooltip(card)}
                >
                  <Fingerprint size={11} aria-hidden="true" />
                  <code>{card.fingerprint.digest}</code>
                </span>
              </header>

              {#if card.statusDetail}
                <p class="m-0 text-meta text-textSecondary line-clamp-2" title={card.statusDetail}>
                  {card.statusDetail}
                </p>
              {/if}

              <!-- 2. Inline Collision Strip (zero noise when clean) -->
              {#if card.collisions.length > 0 && card.highestCollisionSeverity}
                <div
                  class="rounded-md px-2.5 py-1.5 flex flex-wrap items-center gap-1.5 text-meta {card.highestCollisionSeverity === 'critical' ? 'bg-danger/10 text-danger' : 'bg-warn/10 text-warn'}"
                  data-testid="live-follow-card-collision"
                  role="status"
                >
                  <GitCompareArrows size={12} class="shrink-0" aria-hidden="true" />
                  <span class="font-medium">
                    {card.collisions.length} overlapping {card.collisions.length === 1 ? "file" : "files"}
                  </span>
                  <span class="text-textSecondary truncate">
                    {card.collisions
                      .slice(0, 2)
                      .map((c) => `${c.path} (${collisionKindLabel(c.kind)})`)
                      .join(", ")}
                    {card.collisions.length > 2 ? ` +${card.collisions.length - 2}` : ""}
                  </span>
                </div>
              {/if}

              <!-- 3. Structured Execution Plan & Active Progress -->
              {#if card.plan.total > 0}
                <section class="flex flex-col gap-1.5" data-testid="live-follow-plan" aria-label="Execution plan">
                  <div class="flex items-center gap-2 text-meta">
                    <ListChecks size={12} class="text-textMuted shrink-0" aria-hidden="true" />
                    <span class="font-medium text-textPrimary">Execution plan</span>
                    <span class="tabular-nums text-textMuted">
                      {card.plan.completed}/{card.plan.total} ({card.plan.percent}%)
                    </span>
                    {#if card.plan.activeStep}
                      <span
                        class="ml-auto truncate text-accent max-w-52"
                        data-width-cap="truncating active step label"
                        title={card.plan.activeStep.activeLabel || card.plan.activeStep.label}
                      >
                        {card.plan.activeStep.activeLabel || card.plan.activeStep.label}
                      </span>
                    {/if}
                  </div>
                  <div
                    class="h-1.5 w-full rounded-full bg-surfaceHover overflow-hidden"
                    role="progressbar"
                    aria-valuenow={card.plan.percent}
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-label="Execution plan completion"
                  >
                    <div
                      class="h-full rounded-full bg-accent"
                      style:width="{card.plan.percent}%"
                    ></div>
                  </div>
                  <ol class="m-0 p-0 list-none flex flex-col gap-1">
                    {#each shownSteps as step (step.id)}
                      <li
                        class="flex items-center gap-1.5 text-meta min-w-0"
                        data-testid="live-follow-plan-step"
                        data-step-status={step.status}
                      >
                        {#if step.status === "completed"}
                          <CheckCircle2 size={11} class="text-ok shrink-0" aria-hidden="true" />
                        {:else if step.status === "in_progress"}
                          <Loader2 size={11} class="gp-follow-spinner animate-spin text-accent shrink-0" aria-hidden="true" />
                        {:else if step.status === "blocked"}
                          <AlertCircle size={11} class="text-danger shrink-0" aria-hidden="true" />
                        {:else}
                          <Circle size={11} class="text-textMuted shrink-0" aria-hidden="true" />
                        {/if}
                        <span
                          class="truncate {step.status === 'completed' ? 'text-textMuted line-through' : step.status === 'in_progress' ? 'text-textPrimary font-medium' : 'text-textSecondary'}"
                          title={step.label}
                        >
                          {step.status === "in_progress" && step.activeLabel ? step.activeLabel : step.label}
                        </span>
                      </li>
                    {/each}
                  </ol>
                  {#if card.plan.steps.length > PLAN_PREVIEW_LIMIT}
                    <button
                      type="button"
                      class="gp-btn self-start"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() => togglePlanExpanded(card.id)}
                    >
                      {planOpen ? "Show fewer steps" : `Show all ${card.plan.steps.length} steps (+${hiddenSteps})`}
                    </button>
                  {/if}
                </section>
              {/if}

              <!-- 4. Live Modified-File List -->
              <section class="flex flex-col gap-1" data-testid="live-follow-files" aria-label="Modified files">
                <div class="flex items-center gap-2 text-meta">
                  <FileDiff size={12} class="text-textMuted shrink-0" aria-hidden="true" />
                  <span class="font-medium text-textPrimary">Modified files</span>
                  <span class="tabular-nums text-textMuted">
                    {card.fingerprint.fileCount}
                    {#if card.fingerprint.totalAdded > 0 || card.fingerprint.totalRemoved > 0}
                      · <span class="text-ok">+{card.fingerprint.totalAdded}</span>
                      <span class="text-danger">-{card.fingerprint.totalRemoved}</span>
                    {/if}
                  </span>
                </div>

                {#if shownFiles.length > 0}
                  <ul role="list" class="m-0 p-0 list-none flex flex-col gap-1">
                    {#each shownFiles as file (file.path)}
                      {@const fileCollision = collisionForFile(card, file.path)}
                      <li
                        class="flex items-center gap-1.5 text-meta min-w-0 rounded px-1.5 py-0.5 {fileCollision ? 'bg-danger/10' : 'bg-surface/50'}"
                        data-testid="live-follow-file-row"
                        data-colliding={fileCollision ? "true" : "false"}
                      >
                        <span
                          class="gp-chip shrink-0 text-micro!"
                          data-size="inline"
                          data-tone={file.artifact ? "info" : fileCollision ? severityTone(fileCollision.severity) : "neutral"}
                        >
                          {statusBadgeLabel(file.status, file.artifact)}
                        </span>
                        <code class="truncate text-textPrimary flex-1 min-w-0" title={file.path}>{file.path}</code>
                        {#if file.added !== null || file.removed !== null}
                          <span class="shrink-0 tabular-nums text-micro">
                            {#if file.added !== null}<span class="text-ok">+{file.added}</span>{/if}
                            {#if file.removed !== null}<span class="text-danger ml-0.5">-{file.removed}</span>{/if}
                          </span>
                        {/if}
                        {#if file.touchCount > 1}
                          <span class="shrink-0 tabular-nums text-micro text-textMuted">×{file.touchCount}</span>
                        {/if}
                        {#if fileCollision}
                          <span
                            class="gp-chip shrink-0"
                            data-size="inline"
                            data-tone={severityTone(fileCollision.severity)}
                            title={fileCollision.reason}
                          >
                            {collisionKindLabel(fileCollision.kind)}
                          </span>
                        {/if}
                      </li>
                    {/each}
                  </ul>
                  {#if card.modifiedFiles.length > FILES_PREVIEW_LIMIT}
                    <button
                      type="button"
                      class="gp-btn self-start"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() => toggleFilesExpanded(card.id)}
                    >
                      {filesOpen ? "Show fewer files" : `Show all ${card.modifiedFiles.length} files (+${hiddenFiles})`}
                    </button>
                  {/if}
                {:else if card.unlistedDirtyCount > 0}
                  <p class="m-0 text-meta text-textMuted" data-testid="live-follow-unlisted-dirty">
                    {card.unlistedDirtyCount} uncommitted {card.unlistedDirtyCount === 1 ? "file" : "files"} in worktree (individual paths appear on live edits or review).
                  </p>
                {:else if !card.dirtyKnown}
                  <p class="m-0 text-meta text-textMuted">Worktree changes not read yet.</p>
                {:else}
                  <p class="m-0 text-meta text-textMuted">No modified files observed.</p>
                {/if}
                {#if shownFiles.length > 0 && card.unlistedDirtyCount > 0}
                  <p class="m-0 text-micro text-textMuted" data-testid="live-follow-unlisted-dirty">
                    +{card.unlistedDirtyCount} additional uncommitted {card.unlistedDirtyCount === 1 ? "file" : "files"} in worktree.
                  </p>
                {/if}
              </section>

              <!-- 5. Local-first Workspace Actions -->
              <footer class="mt-auto pt-1 flex flex-wrap items-center gap-1.5">
                {#if card.planeRow}
                  {@const pRow = card.planeRow}
                  {#if (pRow.liveKey || pRow.taskRunId) && onShowTerminal}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => onShowTerminal(pRow)}
                    >
                      <SquareTerminal size={11} aria-hidden="true" />
                      <span>Show terminal</span>
                    </button>
                  {/if}
                  {#if pRow.taskRunId && onOpenTask}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => onOpenTask(pRow)}
                    >
                      <ListChecks size={11} aria-hidden="true" />
                      <span>Open task</span>
                    </button>
                  {/if}
                  {#if pRow.checkoutPath && (card.fingerprint.fileCount > 0 || (pRow.dirtyFiles ?? 0) > 0) && onReviewChanges}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => onReviewChanges(pRow)}
                    >
                      <FileDiff size={11} aria-hidden="true" />
                      <span>Review changes</span>
                    </button>
                  {/if}
                  {#if pRow.checkoutPath && onOpenCheckout}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => onOpenCheckout(pRow)}
                    >
                      <FolderOpen size={11} aria-hidden="true" />
                      <span>Open checkout</span>
                    </button>
                  {/if}
                {:else if card.maviRow && onOpenMavi}
                  {@const mRow = card.maviRow}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    onclick={() => onOpenMavi(mRow)}
                  >
                    <ArrowUpRight size={11} aria-hidden="true" />
                    <span>Open in Mavi</span>
                  </button>
                {/if}
              </footer>
            </article>
          {/each}
        </div>
      {/if}
    </div>
  </div>
</div>

<style>
  @media (prefers-reduced-motion: reduce) {
    :global(.gp-follow-spinner) {
      animation: none;
    }
  }
  :global(html[data-motion="reduced"]) :global(.gp-follow-spinner) {
    animation: none;
  }
</style>
