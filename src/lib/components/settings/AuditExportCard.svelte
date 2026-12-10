<script lang="ts">
  import { Download, FileSpreadsheet } from "@lucide/svelte";
  import { saveExport } from "../../desktop/saveFile";
  import {
    generateAuditExport,
    type AuditExportFormat,
  } from "../../ledger/auditExport";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let format = $state<AuditExportFormat>("json");
  let sinceTs = $state("");
  let limit = $state(1000);
  let busy = $state(false);
  let result = $state<string | null>(null);
  let error = $state<string | null>(null);

  function clampedLimit(raw: number): number {
    if (!Number.isFinite(raw)) return 1000;
    return Math.min(5000, Math.max(1, Math.round(raw)));
  }

  async function handleExport() {
    const repoPath = $currentRepoPath;
    if (!repoPath || busy) return;
    busy = true;
    error = null;
    result = null;
    try {
      const normalizedLimit = clampedLimit(limit);
      limit = normalizedLimit;
      const trimmedSince = sinceTs.trim();
      const report = await generateAuditExport({
        repo_path: repoPath,
        since_ts: trimmedSince ? trimmedSince : null,
        limit: normalizedLimit,
        format,
      });
      const ext = format === "csv" ? "csv" : "json";
      const saved = await saveExport({
        kind: format === "csv" ? "audit_export_csv" : "audit_export",
        fileName: `waylode-audit-export.${ext}`,
        data: report.content,
      });
      if (saved.status === "saved" || saved.status === "requested") {
        const truncNote = report.truncated ? " (truncated)" : "";
        result = `Exported ${report.event_count} events${truncNote} as ${format.toUpperCase()} · SHA-256 ${report.sha256.slice(0, 12)}…`;
      }
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-2" data-testid="primary-audit-export-card">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div>
      <h4 class="gp-label flex items-center gap-1.5">
        <FileSpreadsheet size={12} class="text-accent" />
        <span>Local Audit Log Export</span>
      </h4>
      <p class="text-micro text-textMuted">
        Export redacted local ledger events as JSON or CSV with a verified SHA-256 digest. Works offline with zero sign-in.
      </p>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={busy || !$currentRepoPath}
      onclick={() => void handleExport()}
      data-testid="primary-audit-export-btn"
    >
      <Download size={11} />
      <span>{busy ? "Exporting…" : `Export ${format.toUpperCase()}…`}</span>
    </button>
  </div>

  <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Format</span>
      <select
        class="gp-input text-micro"
        aria-label="Audit export format"
        data-testid="primary-audit-export-format"
        bind:value={format}
      >
        <option value="json">JSON (.json)</option>
        <option value="csv">CSV (.csv)</option>
      </select>
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Since timestamp (UTC ISO)</span>
      <input
        type="text"
        class="gp-input text-micro font-mono"
        placeholder="2026-01-01T00:00:00Z"
        aria-label="Audit export start timestamp"
        data-testid="primary-audit-export-since"
        bind:value={sinceTs}
      />
    </label>
    <label class="flex flex-col gap-1 text-micro text-textMuted">
      <span>Event limit (1–5000)</span>
      <input
        type="number"
        min="1"
        max="5000"
        class="gp-input text-micro font-mono"
        aria-label="Audit export event limit"
        data-testid="primary-audit-export-limit"
        bind:value={limit}
      />
    </label>
  </div>

  {#if result}
    <div class="text-micro text-ok" data-testid="primary-audit-export-result">{result}</div>
  {/if}
  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert" data-testid="primary-audit-export-error">{error}</div>
  {/if}
</div>
