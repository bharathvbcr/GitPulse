<script lang="ts">
  import {
    AlertTriangle,
    Check,
    FileDiff,
    History,
    Plug,
    RefreshCw,
    RotateCcw,
  } from "@lucide/svelte";
  import {
    applyHostSync,
    rollbackHostSync,
    type HostSyncReport,
    type HostSyncStatus,
    type HostSyncTarget,
  } from "../../agentConfig/client";
  import { askConfirm } from "../../stores/modalStore";
  import { formatError } from "../../ui/formatError";

  let {
    report = null,
    loading = false,
    repoPath = null,
    onRefresh,
    onReportUpdated,
  }: {
    report?: HostSyncReport | null;
    loading?: boolean;
    repoPath?: string | null;
    onRefresh: () => void;
    onReportUpdated: (next: HostSyncReport) => void;
  } = $props();

  let selectedTargetId = $state<string | null>(null);
  let busy = $state(false);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);

  const selectedTarget = $derived.by<HostSyncTarget | null>(() => {
    if (!report || report.targets.length === 0) return null;
    return (
      report.targets.find((t) => t.id === selectedTargetId) ??
      report.targets.find((t) => t.status === "drifted" || t.status === "missing") ??
      report.targets[0]
    );
  });

  const actionableTargets = $derived(
    (report?.targets ?? []).filter((t) => t.status === "drifted" || t.status === "missing"),
  );

  function statusTone(status: HostSyncStatus): "ok" | "warn" | "danger" | "neutral" {
    if (status === "in_sync") return "ok";
    if (status === "drifted" || status === "missing") return "warn";
    return "danger";
  }

  function statusLabel(status: HostSyncStatus): string {
    if (status === "in_sync") return "In sync";
    if (status === "drifted") return "Drifted";
    if (status === "missing") return "Missing";
    return "Unreadable";
  }

  function diffLineClass(line: string): string {
    if (line.startsWith("+") && !line.startsWith("+++")) return "text-ok bg-ok/10";
    if (line.startsWith("-") && !line.startsWith("---")) return "text-danger bg-danger/10";
    if (line.startsWith("@@")) return "text-accent";
    return "text-textMuted";
  }

  async function syncTargets(targets: HostSyncTarget[]) {
    if (targets.length === 0 || busy) return;
    const summaryLines = targets.map((t) => `• ${t.label} (${t.path})`);
    const confirmed = await askConfirm({
      title: targets.length === 1 ? `Sync ${targets[0].label}?` : `Sync ${targets.length} host configs?`,
      message: [
        "Waylode will create timestamped backups for any existing files and atomically apply the previewed unified diff to:",
        "",
        ...summaryLines,
      ].join("\n"),
      confirmLabel: "Apply sync",
    });
    if (!confirmed) return;

    busy = true;
    error = null;
    notice = null;
    try {
      const result = await applyHostSync(
        targets.map((t) => t.id),
        repoPath,
      );
      onReportUpdated(result.report);
      const appliedCount = result.receipts.filter((r) => r.applied).length;
      const backupCount = result.receipts.filter((r) => r.backup_path !== null).length;
      notice = `Synced ${appliedCount} host config${appliedCount === 1 ? "" : "s"}${
        backupCount > 0 ? ` (${backupCount} timestamped backup${backupCount === 1 ? "" : "s"} created)` : ""
      }.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function handleRollback(target: HostSyncTarget, backupPath: string) {
    if (busy) return;
    const confirmed = await askConfirm({
      title: `Roll back ${target.label}?`,
      message: `Restore ${target.path} from backup:\n${backupPath}`,
      confirmLabel: "Restore backup",
    });
    if (!confirmed) return;

    busy = true;
    error = null;
    notice = null;
    try {
      notice = await rollbackHostSync(target.path, backupPath);
      onRefresh();
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-4" data-testid="host-sync-panel">
  <div class="flex items-start justify-between gap-3 flex-wrap">
    <div>
      <h2 class="text-sm font-semibold text-textPrimary flex items-center gap-1.5">
        <Plug size={15} class="text-accent" />
        <span>Host Configuration Sync &amp; External MCPs</span>
      </h2>
      <p class="text-micro text-textMuted mt-0.5">
        Reconcile Waylode's canonical MCP definition across Claude Code, Cursor, Codex, OpenCode, and repository
        <code class="font-mono">.mcp.json</code>. Every write is diff-previewed, backed up, and atomic.
      </p>
      {#if report}
        <p class="text-micro font-mono text-textMuted mt-1">
          Canonical binary: {report.canonical_binary}
        </p>
      {/if}
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={loading || busy}
        onclick={onRefresh}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Rescan</span>
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={busy || actionableTargets.length === 0}
        onclick={() => void syncTargets(actionableTargets)}
        data-testid="host-sync-apply-all-btn"
      >
        <FileDiff size={11} />
        <span>Sync All Drifted ({actionableTargets.length})</span>
      </button>
    </div>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  {#if !report && loading}
    <p class="text-micro text-textMuted">Scanning external host configs…</p>
  {:else if report}
    <div class="grid grid-cols-1 lg:grid-cols-12 gap-3">
      <!-- Host targets list -->
      <div class="lg:col-span-5 flex flex-col gap-2">
        {#each report.targets as target (target.id)}
          {@const isSelected = selectedTarget?.id === target.id}
          <button
            type="button"
            class="gp-card p-3 text-left flex flex-col gap-1.5 transition-colors {isSelected
              ? 'border-accent/65 bg-surfaceHover/60'
              : 'bg-surface hover:bg-surfaceHover/40'}"
            onclick={() => (selectedTargetId = target.id)}
            data-testid={`host-sync-target-${target.id}`}
          >
            <div class="flex items-center justify-between gap-2">
              <span class="text-meta font-medium text-textPrimary">{target.label}</span>
              <span class="gp-chip" data-tone={statusTone(target.status)}>
                {#if target.status === "in_sync"}
                  <Check size={10} />
                {:else}
                  <AlertTriangle size={10} />
                {/if}
                {statusLabel(target.status)}
              </span>
            </div>
            <div class="text-micro font-mono text-textMuted truncate">{target.path}</div>
            <div class="text-micro text-textMuted leading-snug">{target.detail}</div>
          </button>
        {/each}
      </div>

      <!-- Unified diff preview & backup rollback -->
      <div class="lg:col-span-7 flex flex-col gap-3">
        {#if selectedTarget}
          <div class="gp-card p-3 flex flex-col gap-2.5 bg-surface" data-testid="host-sync-diff-pane">
            <div class="flex items-center justify-between gap-2 flex-wrap">
              <div class="min-w-0">
                <div class="text-meta font-medium text-textPrimary">{selectedTarget.label}</div>
                <div class="text-micro font-mono text-textMuted break-all">{selectedTarget.path}</div>
              </div>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={busy || (selectedTarget.status !== "drifted" && selectedTarget.status !== "missing")}
                onclick={() => void syncTargets([selectedTarget])}
                data-testid="host-sync-apply-one-btn"
              >
                <FileDiff size={11} />
                <span>Apply Sync</span>
              </button>
            </div>

            {#if selectedTarget.unified_diff}
              <pre
                class="rounded-lg border border-edge bg-background p-2.5 text-micro font-mono overflow-x-auto max-h-80 leading-relaxed"
                data-testid="host-sync-unified-diff"
              >{#each selectedTarget.unified_diff.split("\n") as line, idx (idx)}<div class={diffLineClass(line)}>{line || " "}</div>{/each}</pre>
            {:else if selectedTarget.status === "in_sync"}
              <div class="gp-notice text-micro" data-tone="ok">
                This host configuration matches Waylode's canonical MCP entry. No changes needed.
              </div>
            {:else}
              <div class="gp-notice text-micro" data-tone="danger">
                {selectedTarget.detail}
              </div>
            {/if}

            {#if selectedTarget.backups.length > 0}
              <div class="pt-2 flex flex-col gap-1.5">
                <div class="text-micro font-medium text-textPrimary flex items-center gap-1">
                  <History size={11} class="text-textMuted" />
                  <span>Timestamped backups ({selectedTarget.backups.length})</span>
                </div>
                <ul class="flex flex-col gap-1">
                  {#each selectedTarget.backups as backup (backup)}
                    <li class="flex items-center justify-between gap-2 text-micro bg-background/60 rounded-lg px-2 py-1">
                      <span class="font-mono text-textMuted truncate">{backup.split(/[\\/]/).pop()}</span>
                      <button
                        type="button"
                        class="gp-btn shrink-0"
                        data-size="sm"
                        disabled={busy}
                        onclick={() => void handleRollback(selectedTarget, backup)}
                      >
                        <RotateCcw size={10} />
                        <span>Roll back</span>
                      </button>
                    </li>
                  {/each}
                </ul>
              </div>
            {/if}
          </div>
        {/if}

        <!-- Discovered external MCP servers -->
        <div class="gp-card p-3 flex flex-col gap-2 bg-surface">
          <h3 class="gp-label">Discovered External MCP Servers ({report.discovered_mcps.length})</h3>
          {#if report.discovered_mcps.length === 0}
            <p class="text-micro text-textMuted">
              No external MCP server entries discovered in Claude Code, Cursor, Codex, or OpenCode configs.
            </p>
          {:else}
            <ul class="flex flex-col gap-1.5 max-h-48 overflow-y-auto">
              {#each report.discovered_mcps as server, i (`${server.source}:${server.name}:${i}`)}
                <li class="rounded-lg bg-background/60 px-2.5 py-1.5 flex items-center justify-between gap-2">
                  <div class="min-w-0">
                    <div class="text-meta font-medium text-textPrimary">
                      {server.name}
                      <span class="gp-chip ml-1" data-tone="neutral">{server.source}</span>
                    </div>
                    <div class="text-micro font-mono text-textMuted truncate">
                      {server.command} {server.args.join(" ")}
                    </div>
                  </div>
                </li>
              {/each}
            </ul>
          {/if}
        </div>
      </div>
    </div>
  {/if}
</div>
