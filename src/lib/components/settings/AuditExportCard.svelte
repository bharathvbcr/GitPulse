<script lang="ts">
  import { Download, Lock, ShieldCheck } from "@lucide/svelte";
  import { saveExport } from "../../desktop/saveFile";
  import {
    generateAuditExport,
    type AuditExportFileFormat,
    type AuditExportReport,
  } from "../../ledger/auditExport";
  import { currentRepoPath } from "../../stores/repoStore";
  import { formatError } from "../../ui/formatError";

  let { repoPath = undefined }: { repoPath?: string | null } = $props();

  let activeTab = $state<"local" | "siem">("local");
  let format = $state<AuditExportFileFormat>("json");
  let startDate = $state("");
  let limit = $state(1000);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let lastReport = $state<AuditExportReport | null>(null);
  let savedFileName = $state<string | null>(null);

  let effectiveRepoPath = $derived(repoPath !== undefined ? repoPath : $currentRepoPath);

  function toSinceTs(dateInput: string): string | null {
    const trimmed = dateInput.trim();
    if (!trimmed) return null;
    if (/^\d{4}-\d{2}-\d{2}$/.test(trimmed)) {
      return `${trimmed}T00:00:00Z`;
    }
    return trimmed;
  }

  async function handleLocalExport() {
    const targetRepo = effectiveRepoPath;
    if (!targetRepo || busy) return;
    busy = true;
    error = null;
    savedFileName = null;
    try {
      const clampedLimit = Math.max(1, Math.min(5000, Math.floor(Number(limit) || 1000)));
      limit = clampedLimit;
      const report = await generateAuditExport({
        repo_path: targetRepo,
        since_ts: toSinceTs(startDate),
        limit: clampedLimit,
        format,
      });
      const kind = format === "csv" ? "audit_export_csv" : "audit_export";
      const fileName = format === "csv" ? "waylode-audit-export.csv" : "waylode-audit-export.json";
      const saved = await saveExport({
        kind,
        fileName,
        data: report.content,
      });
      lastReport = report;
      if (saved.status === "saved" || saved.status === "requested") {
        savedFileName = saved.fileName;
      }
    } catch (cause) {
      error = formatError(cause);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-3" data-testid="audit-export-card">
  <div class="flex items-center justify-between gap-2 flex-wrap">
    <div>
      <h4 class="gp-label flex items-center gap-1.5">
        <ShieldCheck size={12} class="text-accent" />
        <span>Audit Log Export &amp; Direct SIEM Sinks</span>
      </h4>
      <p class="text-micro text-textMuted">
        Export redacted ledger events locally with zero sign-in and zero network calls.
      </p>
    </div>
    <div class="flex items-center gap-1" role="tablist" aria-label="Audit export mode">
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === "local"}
        class="gp-btn"
        data-size="sm"
        data-variant={activeTab === "local" ? "primary" : undefined}
        data-testid="audit-tab-local"
        onclick={() => (activeTab = "local")}
      >
        Local Export
      </button>
      <button
        type="button"
        role="tab"
        aria-selected={activeTab === "siem"}
        class="gp-btn"
        data-size="sm"
        data-variant={activeTab === "siem" ? "primary" : undefined}
        data-testid="audit-tab-siem"
        onclick={() => (activeTab = "siem")}
      >
        Direct SIEM Sinks
      </button>
    </div>
  </div>

  {#if activeTab === "local"}
    <div class="flex flex-col gap-2.5" role="tabpanel" data-testid="audit-panel-local">
      <div class="grid grid-cols-1 sm:grid-cols-3 gap-2">
        <label class="flex flex-col gap-1 text-micro text-textSecondary">
          <span>Format</span>
          <select
            class="gp-select text-micro"
            bind:value={format}
            data-testid="audit-format-select"
            aria-label="Audit export format"
          >
            <option value="json">JSON (.json)</option>
            <option value="csv">CSV (.csv · formula-safe)</option>
          </select>
        </label>

        <label class="flex flex-col gap-1 text-micro text-textSecondary">
          <span>Start date (optional)</span>
          <input
            type="date"
            class="gp-field text-micro"
            bind:value={startDate}
            data-testid="audit-since-input"
            aria-label="Audit export start date"
          />
        </label>

        <label class="flex flex-col gap-1 text-micro text-textSecondary">
          <span>Event limit (1–5000)</span>
          <input
            type="number"
            min="1"
            max="5000"
            step="50"
            class="gp-field text-micro"
            bind:value={limit}
            data-testid="audit-limit-input"
            aria-label="Audit export event limit"
          />
        </label>
      </div>

      <div class="flex items-center justify-between gap-2 flex-wrap">
        <span class="gp-chip" data-kind="label" data-tone="ok">
          Offline · Zero sign-in · Redacted + SHA-256
        </span>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={busy || !effectiveRepoPath}
          onclick={() => void handleLocalExport()}
          data-testid="audit-export-btn"
        >
          <Download size={11} />
          <span>{busy ? "Exporting…" : `Export local ${format.toUpperCase()}…`}</span>
        </button>
      </div>

      {#if !effectiveRepoPath}
        <div class="text-micro text-textMuted">Open a repository to export its local ledger audit log.</div>
      {/if}

      {#if lastReport}
        <div class="gp-card p-2.5 bg-background/60 text-micro text-textPrimary flex flex-wrap items-center justify-between gap-2" data-testid="audit-export-result">
          <span>
            Exported {lastReport.event_count} event(s){lastReport.truncated ? " (truncated)" : ""}
            {#if savedFileName} to <code class="font-mono">{savedFileName}</code>{/if}
          </span>
          <span class="font-mono text-textMuted" title={lastReport.sha256}>
            SHA-256: {lastReport.sha256.slice(0, 16)}…
          </span>
        </div>
      {/if}

      {#if error}
        <div class="gp-notice text-micro" data-tone="danger" role="alert" data-testid="audit-export-error">
          {error}
        </div>
      {/if}
    </div>
  {:else}
    <div class="gp-card p-3 bg-background/60 flex flex-col gap-1.5 text-micro" role="tabpanel" data-testid="audit-panel-siem">
      <div class="flex items-center gap-1.5 font-medium text-textPrimary">
        <Lock size={12} class="text-textMuted" />
        <span>Host-direct BYOC SIEM Sinks require Waylode Enterprise</span>
      </div>
      <p class="text-textMuted">
        Automated background streaming to org-signed HTTPS Webhooks, Syslog over TLS, or private S3 buckets requires an Ed25519-signed
        <code class="font-mono">OrgPolicyBundle</code> on the Enterprise tier. Waylode Primary remains 100% offline with zero outbound connections.
      </p>
    </div>
  {/if}
</div>
