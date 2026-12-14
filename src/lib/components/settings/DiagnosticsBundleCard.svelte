<script lang="ts">
  import { Check, Copy, Download, ShieldCheck } from "@lucide/svelte";
  import {
    exportDiagnosticsBundle,
    type DiagnosticsBundleReceipt,
  } from "../../settings/platformOps";
  import { currentRepoPath } from "../../stores/repoStore";
  import { copyText } from "../../desktop/clipboard";
  import { formatError } from "../../ui/formatError";

  let { compact = false }: { compact?: boolean } = $props();

  let busy = $state(false);
  let error = $state<string | null>(null);
  let receipt = $state<DiagnosticsBundleReceipt | null>(null);
  let copied = $state(false);

  async function handleExport() {
    busy = true;
    error = null;
    try {
      receipt = await exportDiagnosticsBundle($currentRepoPath, null);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleCopy() {
    if (!receipt) return;
    if (await copyText(receipt.bundle_json)) {
      copied = true;
      setTimeout(() => (copied = false), 1500);
    }
  }

  function handleDownload() {
    if (!receipt) return;
    const blob = new Blob([receipt.bundle_json], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `waylode-diagnostics-${receipt.generated_at.replace(/[:.]/g, "-")}.json`;
    a.click();
    URL.revokeObjectURL(url);
  }
</script>

<div class="flex flex-col gap-2" data-testid="diagnostics-bundle-card">
  {#if !compact}
    <div class="flex items-center justify-between gap-2 flex-wrap">
      <div>
        <h4 class="gp-label flex items-center gap-1.5">
          <ShieldCheck size={12} class="text-accent" />
          <span>Redacted Diagnostics Support Bundle</span>
        </h4>
        <p class="text-micro text-textMuted">
          Collects OS/arch, CLI versions, host-load, worktrees, and sanitized logs scrubbed with <code class="font-mono">dc-redact</code>. Review before sharing: private repository and branch names can still remain.
        </p>
      </div>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={busy}
        onclick={() => void handleExport()}
        data-testid="export-diagnostics-bundle-btn"
      >
        <Download size={11} />
        <span>{busy ? "Exporting…" : "Export Redacted Diagnostics Bundle"}</span>
      </button>
    </div>
  {:else}
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={busy}
      onclick={() => void handleExport()}
      data-testid="export-diagnostics-bundle-btn"
    >
      <Download size={12} />
      <span>{busy ? "Exporting…" : "Export Redacted Bundle"}</span>
    </button>
  {/if}

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}

  {#if receipt}
    <div class="gp-card p-2.5 bg-background/60 flex flex-col gap-1.5 text-micro" data-testid="diagnostics-bundle-receipt">
      <div class="flex items-center justify-between gap-2 flex-wrap">
        <span class="text-textPrimary">
          Bundle ready · {(receipt.size_bytes / 1024).toFixed(1)} KiB · {receipt.redacted_count} secret(s) redacted
          {#if receipt.output_path}· saved to <code class="font-mono">{receipt.output_path}</code>{/if}
        </span>
        <div class="flex items-center gap-1.5">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleCopy()}>
            {#if copied}<Check size={10} />{:else}<Copy size={10} />{/if}
            <span>{copied ? "Copied" : "Copy JSON"}</span>
          </button>
          <button type="button" class="gp-btn" data-size="sm" onclick={handleDownload}>
            <Download size={10} />
            <span>Download</span>
          </button>
        </div>
      </div>
      <p class="text-micro text-textMuted" data-testid="diagnostics-bundle-privacy-note">
        Review before sharing: private repository and branch names can remain after <code class="font-mono">dc-redact</code>.
      </p>
    </div>
  {/if}
</div>
