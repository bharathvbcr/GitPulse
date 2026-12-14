<script lang="ts">
  /**
   * Unified Gate tab panel rendered inside `PullRequestDetail`:
   * - Tier 1: Local DevMap blast radius + deterministic `devcouncil pr-gate`
   *   (offline, zero sign-in, zero paywalls, zero model calls).
   * - Tier 2: Optional on-demand BYOK read-only `inspect` AI pre-review using
   *   the user's configured Manvi or ACP model, merging provenance-tagged
   *   findings (`pr_gate` / `static_diff` vs `byok_inspect`) without ever
   *   overriding Tier 1 blockers.
   */
  import type {
    PrGateFindingItem,
    PrGateLocalReport,
    PrGateRemoteCheck,
    PreReviewFinding,
    PreReviewReport,
  } from "../../github/types";
  import type { ComposedBlastRadius } from "../../codeintel/blastCompose";
  import type { AddReviewCommentInput } from "../../diff/reviewComments";
  import LazyMount from "../LazyMount.svelte";
  import { loadBlastRadiusPanel } from "../lazyLoaders";
  import { shortHash } from "../../format";

  let {
    baseOid,
    headOid,
    remoteChecks = [],
    blast = null,
    blastLoading = false,
    changedFileCount = 0,
    report = null,
    running = false,
    runError = null,
    byokReport = null,
    byokRunning = false,
    byokError = null,
    byokConfigured = false,
    busy = false,
    locked = false,
    onRunGate,
    onRunByokPreReview,
    onOpenWorktree,
    onCheckoutInPlace,
    onAddComment,
  }: {
    baseOid: string;
    headOid: string;
    remoteChecks?: PrGateRemoteCheck[];
    blast?: ComposedBlastRadius | null;
    blastLoading?: boolean;
    changedFileCount?: number;
    report?: PrGateLocalReport | null;
    running?: boolean;
    runError?: string | null;
    byokReport?: PreReviewReport | null;
    byokRunning?: boolean;
    byokError?: string | null;
    byokConfigured?: boolean;
    busy?: boolean;
    locked?: boolean;
    onRunGate: () => void;
    onRunByokPreReview?: () => void;
    onOpenWorktree: () => void;
    onCheckoutInPlace: () => void;
    onAddComment: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
  } = $props();

  const SHA40_RE = /^[0-9a-f]{40}$/;
  const hasValidShas = $derived(SHA40_RE.test(baseOid) && SHA40_RE.test(headOid));

  const isDegraded = $derived(
    report !== null &&
      (report.exit_code === 2 ||
        report.outcome === "error" ||
        !report.binary_available ||
        report.degraded.length > 0 ||
        report.blast.degraded.length > 0),
  );

  const isPassed = $derived(
    report !== null &&
      !isDegraded &&
      report.outcome === "success" &&
      report.exit_code === 0,
  );

  const isBlocked = $derived(
    report !== null &&
      !isDegraded &&
      (report.outcome === "failure" || report.exit_code === 1),
  );

  const blockingFindings = $derived(
    report ? report.findings.filter((f) => f.blocking || f.hard_safety) : [],
  );

  function remoteChipTone(state: string): string {
    switch (state) {
      case "success":
        return "ok";
      case "failure":
        return "danger";
      case "error":
      case "unknown":
        return "warn";
      default:
        return "neutral";
    }
  }

  function severityTone(severity: PreReviewFinding["severity"]): string {
    switch (severity) {
      case "critical":
      case "error":
        return "danger";
      case "warning":
        return "warn";
      default:
        return "neutral";
    }
  }

  function sourceLabel(source: PreReviewFinding["source"]): string {
    switch (source) {
      case "pr_gate":
        return "deterministic · pr_gate";
      case "static_diff":
        return "deterministic · static_diff";
      case "byok_inspect":
        return "byok_inspect";
    }
  }

  function findingToComment(finding: PrGateFindingItem): Omit<AddReviewCommentInput, "scopeKey"> {
    const line = finding.line > 0 ? finding.line : 1;
    const prefix = finding.hard_safety
      ? "[PR Gate hard-safety]"
      : finding.blocking
        ? "[PR Gate blocking]"
        : "[PR Gate advisory]";
    const typeTag = finding.gap_type ? ` (${finding.gap_type})` : "";
    return {
      filePath: finding.path || "(pull request)",
      startLine: line,
      endLine: line,
      side: "new",
      snippet: finding.evidence_redacted || `${finding.path || "PR"}:${line}`,
      note: `${prefix}${typeTag}: ${finding.message}`,
    };
  }

  function preReviewFindingToComment(
    finding: PreReviewFinding,
  ): Omit<AddReviewCommentInput, "scopeKey"> {
    const line = finding.line > 0 ? finding.line : 1;
    const tag = finding.source === "byok_inspect" ? "[AI inspect]" : "[Pre-review]";
    const suggestion = finding.suggestion ? `\nSuggestion: ${finding.suggestion}` : "";
    return {
      filePath: finding.file || "(pull request)",
      startLine: line,
      endLine: line,
      side: "new",
      snippet: `${finding.file || "PR"}:${line}`,
      note: `${tag} (${finding.severity}/${finding.category}): ${finding.message}${suggestion}`,
    };
  }

  function addAllBlocking() {
    for (const finding of blockingFindings) {
      onAddComment(findingToComment(finding));
    }
  }
</script>

<div class="space-y-3" data-testid="pr-gate-tab">
  <!-- Remote devcouncil/pr-gate status checks from GitHub statusCheckRollup -->
  {#if remoteChecks.length > 0}
    <div class="rounded-lg border border-edge bg-surface/50 px-2.5 py-2 space-y-1.5" data-testid="pr-gate-remote-checks">
      <div class="text-micro font-medium text-textMuted">Remote GitHub PR Gate checks</div>
      {#each remoteChecks as check, idx (`${check.context}:${idx}`)}
        <div class="flex flex-wrap items-center gap-2 text-meta">
          <span class="gp-chip" data-tone={remoteChipTone(check.state)} data-testid="pr-gate-remote-chip">
            {check.context}: {check.state}
          </span>
          {#if check.description}
            <span class="min-w-0 flex-1 truncate text-textMuted">{check.description}</span>
          {/if}
          {#if check.target_url}
            <a
              href={check.target_url}
              target="_blank"
              rel="noopener noreferrer"
              class="text-accent hover:underline shrink-0"
            >
              View on GitHub
            </a>
          {/if}
        </div>
      {/each}
    </div>
  {/if}

  <!-- Local DevMap blast radius (zero sign-in, always local) -->
  <div class="space-y-1" data-testid="pr-gate-blast-section">
    <div class="flex items-center justify-between text-micro text-textMuted">
      <span>Local DevMap blast radius ({changedFileCount} changed {changedFileCount === 1 ? "file" : "files"})</span>
    </div>
    <LazyMount
      name="PR blast radius"
      load={loadBlastRadiusPanel}
      props={{ blast, loading: blastLoading, title: "PR blast radius" }}
    />
  </div>

  <!-- Tier 1: Local deterministic devcouncil pr-gate runner -->
  <div class="rounded-lg border border-edge bg-surface/40 p-2.5 space-y-2.5" data-testid="pr-gate-local-section">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="space-y-0.5">
        <div class="text-meta font-medium text-textPrimary">Local DevCouncil PR Gate</div>
        <div class="text-micro text-textMuted font-mono">
          {#if hasValidShas}
            {shortHash(baseOid)}…{shortHash(headOid)} · deterministic, offline, zero sign-in
          {:else}
            Base/head 40-hex commit SHAs unavailable from GitHub metadata
          {/if}
        </div>
      </div>
      <div class="flex flex-wrap items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={running || !hasValidShas}
          data-testid="pr-gate-run-btn"
          onclick={onRunGate}
        >
          {running ? "Running PR Gate…" : "Run PR Gate"}
        </button>
        {#if onRunByokPreReview}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={byokRunning || !byokConfigured}
            title={byokConfigured
              ? "Run an optional read-only AI pre-review using your configured local or BYOK model"
              : "Configure a local or BYOK model in Settings to enable read-only AI pre-review"}
            data-testid="pr-gate-byok-run-btn"
            onclick={onRunByokPreReview}
          >
            {byokRunning ? "Inspecting (read-only)…" : "Run AI pre-review (read-only)"}
          </button>
        {/if}
      </div>
    </div>

    {#if onRunByokPreReview && !byokConfigured && !byokReport}
      <div class="text-micro text-textMuted" data-testid="pr-gate-byok-unconfigured">
        No local or BYOK model configured — deterministic PR Gate runs offline with zero model calls.
      </div>
    {/if}

    {#if runError}
      <div class="gp-notice" data-tone="warn" role="alert" data-testid="pr-gate-run-error">
        <span>{runError}</span>
      </div>
    {/if}

    {#if report}
      <!-- Explicit degraded / exit-code-2 / missing-binary amber banner (never green/pass) -->
      {#if isDegraded}
        <div
          class="gp-notice flex flex-col gap-2"
          data-tone="warn"
          role="alert"
          data-testid="pr-gate-degraded-banner"
        >
          <div class="flex flex-wrap items-center gap-2">
            <span class="gp-chip" data-tone="warn" data-testid="pr-gate-outcome-chip">
              degraded · exit {report.exit_code}
            </span>
            <span class="text-meta font-medium">
              {#if !report.binary_available}
                Local `devcouncil` binary is unavailable or blocked.
              {:else}
                PR Gate verification is incomplete (exit code {report.exit_code}) and cannot be treated as passed.
              {/if}
            </span>
          </div>
          {#if report.degraded.length > 0}
            <ul class="list-disc pl-4 space-y-0.5 text-micro" data-testid="pr-gate-degraded-list">
              {#each report.degraded as item, i (`${item.code}:${item.path}:${i}`)}
                <li>
                  <span class="font-mono">{item.code}</span>{#if item.path} ({item.path}){/if}: {item.message}
                </li>
              {/each}
            </ul>
          {/if}
          {#if report.blast.degraded.length > 0}
            <ul class="list-disc pl-4 space-y-0.5 text-micro">
              {#each report.blast.degraded as item, i (`blast:${item.code}:${item.path}:${i}`)}
                <li>
                  <span class="font-mono">blast/{item.code}</span>{#if item.path} ({item.path}){/if}: {item.message}
                </li>
              {/each}
            </ul>
          {/if}
          <div class="flex flex-wrap items-center gap-1.5 pt-1">
            <span class="text-micro text-textMuted">Missing local commits? Fetch this PR locally and re-run:</span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked}
              data-testid="pr-gate-open-worktree-btn"
              onclick={onOpenWorktree}
            >
              Open in new worktree
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy || locked}
              data-testid="pr-gate-checkout-btn"
              onclick={onCheckoutInPlace}
            >
              Checkout in place
            </button>
          </div>
        </div>
      {:else}
        <div class="flex flex-wrap items-center gap-2" data-testid="pr-gate-outcome-row">
          {#if isPassed}
            <span class="gp-chip" data-tone="ok" data-testid="pr-gate-outcome-chip">
              passed · exit 0
            </span>
          {:else if isBlocked}
            <span class="gp-chip" data-tone="danger" data-testid="pr-gate-outcome-chip">
              blocked · exit {report.exit_code}
            </span>
          {:else}
            <span class="gp-chip" data-tone="neutral" data-testid="pr-gate-outcome-chip">
              {report.outcome || "unknown"} · exit {report.exit_code}
            </span>
          {/if}
          {#if report.status_description}
            <span class="text-meta text-textMuted">{report.status_description}</span>
          {/if}
        </div>
      {/if}

      <!-- Gates run -->
      {#if report.gates_run.length > 0}
        <div class="flex flex-wrap items-center gap-1.5 text-micro" data-testid="pr-gate-gates-run">
          <span class="text-textMuted">Gates run:</span>
          {#each report.gates_run as gate (gate)}
            <span class="gp-chip font-mono" data-tone="neutral">{gate}</span>
          {/each}
        </div>
      {/if}

      <!-- PR Gate Blast qualification -->
      {#if report.blast.available || report.blast.error}
        <div class="rounded-md border border-edgeSoft bg-background/50 px-2.5 py-1.5 text-micro space-y-1" data-testid="pr-gate-blast-qualification">
          <div class="flex flex-wrap items-center gap-2">
            <span class="font-medium text-textPrimary">Gate blast qualification</span>
            <span
              class="gp-chip"
              data-tone={report.blast.error || isDegraded ? "warn" : report.blast.complete ? "ok" : "neutral"}
            >
              {report.blast.error ? "error" : report.blast.complete ? "complete" : "partial"}
            </span>
            <span class="text-textMuted font-mono">
              {report.blast.changed_files_count} files · {report.blast.seeds_count} seeds · {report.blast.impacted_count} impacted · {report.blast.affected_tests.length} affected tests
            </span>
          </div>
          {#if report.blast.affected_tests.length > 0}
            <div class="text-textMuted font-mono truncate">
              Tests: {report.blast.affected_tests.slice(0, 5).join(", ")}{report.blast.affected_tests.length > 5 ? ` (+${report.blast.affected_tests.length - 5} more)` : ""}
            </div>
          {/if}
        </div>
      {/if}

      <!-- Sensitive paths & dependency paths -->
      {#if report.sensitive_paths.length > 0 || report.dependency_paths.length > 0}
        <div class="grid gap-2 sm:grid-cols-2 text-micro">
          {#if report.sensitive_paths.length > 0}
            <div class="rounded-md border border-edgeSoft bg-background/40 p-2 space-y-1" data-testid="pr-gate-sensitive-paths">
              <div class="font-medium text-warn">Sensitive paths ({report.sensitive_paths.length})</div>
              <ul class="space-y-0.5 font-mono text-textMuted">
                {#each report.sensitive_paths as path (path)}
                  <li class="truncate">{path}</li>
                {/each}
              </ul>
            </div>
          {/if}
          {#if report.dependency_paths.length > 0}
            <div class="rounded-md border border-edgeSoft bg-background/40 p-2 space-y-1" data-testid="pr-gate-dependency-paths">
              <div class="font-medium text-textPrimary">Dependency paths ({report.dependency_paths.length})</div>
              <ul class="space-y-0.5 font-mono text-textMuted">
                {#each report.dependency_paths as path (path)}
                  <li class="truncate">{path}</li>
                {/each}
              </ul>
            </div>
          {/if}
        </div>
      {/if}

      <!-- Tier 1 Findings list with send-to-review-comments bridge -->
      {#if report.findings.length > 0}
        <div class="space-y-1.5" data-testid="pr-gate-findings">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <span class="text-micro font-medium text-textPrimary">
              Deterministic findings ({report.findings.length} total · {blockingFindings.length} blocking)
            </span>
            {#if blockingFindings.length > 0}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="pr-gate-add-all-blocking"
                onclick={addAllBlocking}
              >
                Add {blockingFindings.length} blocking to review
              </button>
            {/if}
          </div>
          <div class="space-y-1.5">
            {#each report.findings as finding, idx (`${finding.id}:${finding.path}:${finding.line}:${idx}`)}
              <div
                class="rounded-md border border-edgeSoft bg-background/50 px-2.5 py-2 space-y-1"
                data-testid="pr-gate-finding-row"
              >
                <div class="flex flex-wrap items-center gap-1.5 text-micro">
                  <span
                    class="gp-chip"
                    data-tone={finding.hard_safety || finding.blocking ? "danger" : "warn"}
                  >
                    {finding.hard_safety ? "hard-safety" : finding.blocking ? "blocking" : finding.severity || "advisory"}
                  </span>
                  <span class="gp-chip font-mono" data-tone="neutral">deterministic</span>
                  {#if finding.gap_type}
                    <span class="font-mono text-textMuted">{finding.gap_type}</span>
                  {/if}
                  {#if finding.path}
                    <span class="font-mono text-textPrimary">
                      {finding.path}{#if finding.line > 0}:{finding.line}{/if}
                    </span>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn ml-auto"
                    data-size="sm"
                    data-testid="pr-gate-add-finding-comment"
                    onclick={() => onAddComment(findingToComment(finding))}
                  >
                    Add to review
                  </button>
                </div>
                <div class="text-meta text-textPrimary/90">{finding.message}</div>
              </div>
            {/each}
          </div>
        </div>
      {:else if isPassed}
        <div class="text-micro text-textMuted" data-testid="pr-gate-no-findings">
          No findings reported across {report.summary.changed_files} changed {report.summary.changed_files === 1 ? "file" : "files"}.
        </div>
      {/if}
    {/if}

    <!-- Tier 2: Optional BYOK read-only inspect results -->
    {#if byokError}
      <div class="gp-notice" data-tone="warn" role="alert" data-testid="pr-gate-byok-error">
        <span>{byokError}</span>
      </div>
    {/if}

    {#if byokReport}
      <div class="rounded-md border border-edgeSoft bg-background/40 p-2.5 space-y-2" data-testid="pr-gate-byok-section">
        <div class="flex flex-wrap items-center gap-2 text-micro">
          <span class="font-medium text-textPrimary">Layered Pre-Review ({byokReport.mode} · read-only)</span>
          <span
            class="gp-chip"
            data-tone={byokReport.recommendation === "deny"
              ? "danger"
              : byokReport.recommendation === "request_changes"
                ? "warn"
                : "ok"}
            data-testid="pr-gate-byok-recommendation"
          >
            {byokReport.recommendation}
          </span>
          {#if byokReport.byok_backend}
            <span class="gp-chip font-mono" data-tone="neutral">{byokReport.byok_backend}</span>
          {/if}
        </div>

        {#if byokReport.byok_degraded && byokReport.byok_degraded_reason}
          <div class="gp-notice" data-tone="warn" role="alert" data-testid="pr-gate-byok-degraded">
            <span>AI pre-review degraded: {byokReport.byok_degraded_reason}</span>
          </div>
        {/if}

        {#if byokReport.findings.length > 0}
          <div class="space-y-1.5" data-testid="pr-gate-byok-findings">
            {#each byokReport.findings as finding, idx (`${finding.source}:${finding.file}:${finding.line}:${idx}`)}
              <div
                class="rounded-md border border-edgeSoft bg-background/60 px-2.5 py-2 space-y-1"
                data-testid="pr-gate-byok-finding-row"
              >
                <div class="flex flex-wrap items-center gap-1.5 text-micro">
                  <span class="gp-chip" data-tone={severityTone(finding.severity)}>
                    {finding.severity}
                  </span>
                  <span
                    class="gp-chip font-mono"
                    data-tone={finding.source === "byok_inspect" ? "accent" : "neutral"}
                    data-testid="pr-gate-finding-source"
                  >
                    {sourceLabel(finding.source)}
                  </span>
                  <span class="font-mono text-textMuted">{finding.category}</span>
                  <span class="font-mono text-textPrimary">{finding.file}:{finding.line}</span>
                  <button
                    type="button"
                    class="gp-btn ml-auto"
                    data-size="sm"
                    data-testid="pr-gate-add-byok-comment"
                    onclick={() => onAddComment(preReviewFindingToComment(finding))}
                  >
                    Add to review
                  </button>
                </div>
                <div class="text-meta text-textPrimary/90">{finding.message}</div>
                {#if finding.suggestion}
                  <div class="text-micro text-textMuted">Suggestion: {finding.suggestion}</div>
                {/if}
              </div>
            {/each}
          </div>
        {:else if !byokReport.byok_degraded}
          <div class="text-micro text-textMuted" data-testid="pr-gate-byok-no-findings">
            Read-only AI pre-review reported no additional findings.
          </div>
        {/if}
      </div>
    {/if}
  </div>
</div>
