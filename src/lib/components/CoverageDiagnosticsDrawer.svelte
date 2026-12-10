<script lang="ts">
  import { X, TriangleAlert, FileWarning, Clock } from "@lucide/svelte";
  import { formatArtifactAge, formatCoveragePercent } from "../coverage/format";
  import type { CoverageReport } from "../coverage/types";

  let {
    report,
    scanReasons = [],
    scanError = null,
    selectedPath = null,
    onSelectFile,
    onClose,
  }: {
    report: CoverageReport;
    scanReasons?: readonly string[];
    scanError?: string | null;
    selectedPath?: string | null;
    onSelectFile: (path: string) => void;
    onClose: () => void;
  } = $props();

  const staleFiles = $derived(report.stale_files ?? []);
  const limitNotices = $derived(
    (report.limit_notices ?? []).filter((notice) => notice && notice.total > notice.kept),
  );
  const hasLimits = $derived(
    report.truncated || report.go_modules_partial === true || limitNotices.length > 0,
  );
</script>

<section
  id="coverage-diagnostics-drawer"
  data-coverage-diagnostics-drawer
  aria-label="Scan diagnostics"
  class="shrink-0 bg-surface/50 px-4 py-3 font-sans space-y-3 max-h-72 overflow-auto"
>
  <div class="flex items-center justify-between gap-2">
    <div class="flex flex-wrap items-center gap-2 min-w-0">
      <h3 class="gp-label">Scan diagnostics</h3>
      <span class="gp-chip" data-tone="neutral" data-kind="count">
        {report.artifacts.length} {report.artifacts.length === 1 ? "artifact" : "artifacts"}
      </span>
      {#if staleFiles.length > 0}
        <span class="gp-chip" data-tone="warn" data-kind="count">
          {staleFiles.length} stale {staleFiles.length === 1 ? "file" : "files"}
        </span>
      {/if}
      {#if limitNotices.length > 0}
        <span class="gp-chip" data-tone="warn" data-kind="count">
          {limitNotices.length} scan {limitNotices.length === 1 ? "limit" : "limits"}
        </span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-icon-btn shrink-0"
      data-size="sm"
      aria-label="Close scan diagnostics"
      title="Close scan diagnostics"
      onclick={onClose}
    >
      <X size={12} />
    </button>
  </div>

  {#if scanError || scanReasons.length > 0}
    <div class="space-y-1">
      <div class="gp-label text-warn">Why this scan is partial</div>
      <ul class="space-y-0.5 text-meta text-textMuted">
        {#if scanError}
          <li class="flex items-start gap-1.5 text-danger">
            <TriangleAlert size={11} class="mt-0.5 shrink-0" />
            <span>{scanError}</span>
          </li>
        {/if}
        {#each scanReasons as reason}
          <li class="flex items-start gap-1.5">
            <TriangleAlert size={11} class="mt-0.5 shrink-0 text-warn" />
            <span>{reason}</span>
          </li>
        {/each}
      </ul>
    </div>
  {/if}

  <div class="space-y-1.5">
    <div class="gp-label">Artifacts</div>
    {#if report.artifacts.length === 0}
      <p class="text-meta text-textMuted">No coverage artifacts were found on disk.</p>
    {:else}
      <div class="space-y-1.5">
        {#each report.artifacts as artifact, i (`${i}:${artifact.path}`)}
          {@const age = formatArtifactAge(artifact.modified_at_ms)}
          {@const staleCount = artifact.stale_files ?? 0}
          {@const unresolvedCount = artifact.unresolved_files ?? 0}
          {@const pastEofCount = artifact.lines_past_eof ?? 0}
          <div
            data-diagnostics-artifact={artifact.path}
            class="rounded-lg border border-edge bg-background/60 px-2.5 py-1.5 space-y-1"
          >
            <div class="flex flex-wrap items-center gap-x-2 gap-y-1 min-w-0">
              <span class="font-mono text-meta text-textPrimary truncate" title={artifact.path}>
                {artifact.path}
              </span>
              <span class="text-micro text-faint shrink-0">
                {artifact.format} · {artifact.family}
              </span>
              <span
                class="gp-chip shrink-0"
                data-tone={artifact.skipped ? "warn" : "ok"}
                data-kind="label"
              >
                {artifact.skipped ? "Skipped" : "Parsed"}
              </span>
              <span
                class="ml-auto flex items-center gap-1 text-micro text-textMuted shrink-0"
                title={artifact.modified_at_ms ? new Date(artifact.modified_at_ms).toLocaleString() : "Timestamp unavailable"}
              >
                <Clock size={10} class="shrink-0 text-faint" />
                {#if artifact.modified_at_ms && age}
                  <span>{age} · {new Date(artifact.modified_at_ms).toLocaleString()}</span>
                {:else}
                  <span>Timestamp unavailable</span>
                {/if}
              </span>
            </div>

            {#if artifact.skipped && artifact.skip_reason}
              <p class="text-micro text-warn">Skip reason: {artifact.skip_reason}</p>
            {/if}

            {#if staleCount > 0 || unresolvedCount > 0 || pastEofCount > 0}
              <div class="flex flex-wrap items-center gap-1.5 text-micro">
                {#if staleCount > 0}
                  <span class="gp-chip" data-tone="warn" data-kind="count">
                    {staleCount} stale {staleCount === 1 ? "file" : "files"}
                  </span>
                {/if}
                {#if unresolvedCount > 0}
                  <span class="gp-chip" data-tone="warn" data-kind="count">
                    {unresolvedCount} unresolved {unresolvedCount === 1 ? "file" : "files"}
                  </span>
                {/if}
                {#if pastEofCount > 0}
                  <span class="gp-chip" data-tone="warn" data-kind="count">
                    {pastEofCount} {pastEofCount === 1 ? "line" : "lines"} past EOF
                  </span>
                {/if}
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </div>

  {#if hasLimits}
    <div class="space-y-1">
      <div class="gp-label">Scan limits</div>
      <ul class="space-y-0.5 text-meta text-textMuted">
        {#each limitNotices as notice}
          <li>
            Retained {notice.kept.toLocaleString()} of {notice.total.toLocaleString()} {notice.resource}
          </li>
        {/each}
        {#if report.go_modules_partial}
          <li>Go module discovery hit its search bound before listing every module.</li>
        {/if}
        {#if report.truncated && limitNotices.length === 0 && !report.go_modules_partial}
          <li>Scan hit a safety bound before reading every coverage artifact.</li>
        {/if}
      </ul>
    </div>
  {/if}

  {#if staleFiles.length > 0}
    <div class="space-y-1.5">
      <div class="flex flex-wrap items-baseline justify-between gap-2">
        <div class="gp-label">Stale files</div>
        <span class="text-micro text-textMuted">
          Excluded from repository and language totals because the source changed after the report was written.
        </span>
      </div>
      <div class="flex flex-wrap gap-1.5">
        {#each staleFiles as file (file.path)}
          {@const active = selectedPath?.toLowerCase() === file.path.toLowerCase()}
          <button
            type="button"
            data-diagnostics-stale-file={file.path}
            class="gp-btn font-mono max-w-full"
            data-variant={active ? "primary" : "ghost"}
            data-size="sm"
            title={`Open ${file.path} (prior ${formatCoveragePercent(file.percentage)}, ${file.lines_hit}/${file.lines_found} lines)`}
            onclick={() => onSelectFile(file.path)}
          >
            <FileWarning size={11} class="shrink-0 text-warn" />
            <span class="truncate">{file.path}</span>
            <span class="text-micro text-textMuted shrink-0">
              prior {formatCoveragePercent(file.percentage)}
            </span>
          </button>
        {/each}
      </div>
    </div>
  {/if}
</section>
