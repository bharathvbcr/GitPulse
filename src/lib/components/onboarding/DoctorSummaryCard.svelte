<script lang="ts">
  import { onMount } from "svelte";
  import { Clipboard, RefreshCw, Stethoscope } from "@lucide/svelte";
  import { copyText } from "../../desktop/clipboard";
  import {
    fetchWaylodeDoctorSummary,
    type WaylodeDoctorSummary,
  } from "../../tools/onboardingPreflight";

  let { compact = false }: { compact?: boolean } = $props();

  let loading = $state(false);
  let summary = $state<WaylodeDoctorSummary | null>(null);
  let copied = $state(false);
  let requestToken = 0;

  const visibleWarnings = $derived(summary ? summary.warnings.slice(0, compact ? 3 : 4) : []);
  const hiddenWarningCount = $derived(
    summary ? Math.max(0, summary.warnings.length - visibleWarnings.length) : 0,
  );
  const tone = $derived<"ok" | "warn" | undefined>(
    !summary ? undefined : summary.available && summary.ok ? "ok" : "warn",
  );
  const badgeLabel = $derived(
    loading && !summary
      ? "Checking…"
      : !summary
        ? "Unavailable"
        : !summary.available
          ? "CLI missing"
          : summary.ok
            ? "Healthy"
            : "Needs attention",
  );

  async function refresh() {
    const token = ++requestToken;
    loading = true;
    copied = false;
    try {
      const next = await fetchWaylodeDoctorSummary();
      if (token !== requestToken) return;
      summary = next;
    } catch {
      if (token !== requestToken) return;
      summary = {
        available: false,
        ok: false,
        binaries_installed: 0,
        binaries_total: 0,
        missing_binaries: [],
        stale_process_count: 0,
        mcp_issue_count: 0,
        warnings: [
          "Could not run `waylode doctor --json` right now. Run `waylode doctor --fix` in a terminal to check environment health.",
        ],
        remediation_command: "waylode doctor --fix",
      };
    } finally {
      if (token === requestToken) loading = false;
    }
  }

  async function copyFixCommand() {
    if (!summary?.remediation_command) return;
    copied = await copyText(summary.remediation_command);
  }

  onMount(() => {
    void refresh();
  });
</script>

<section
  class="rounded-xl border border-edge bg-background/50 px-3 py-2.5 space-y-2 text-meta"
  data-testid="waylode-doctor-summary"
  aria-label="Environment health summary"
>
  <div class="flex items-center justify-between gap-2">
    <div class="flex items-center gap-1.5 min-w-0">
      <Stethoscope size={13} class="text-accent shrink-0" />
      <span class="text-xs font-semibold text-textPrimary truncate">Environment health</span>
      <code class="font-mono text-micro text-textMuted hidden sm:inline">waylode doctor</code>
    </div>
    <div class="flex items-center gap-1.5 shrink-0">
      <span class="gp-chip text-micro" data-tone={tone}>{badgeLabel}</span>
      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        disabled={loading}
        aria-label="Rescan waylode doctor"
        onclick={() => void refresh()}
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        <span>Rescan</span>
      </button>
    </div>
  </div>

  {#if loading && !summary}
    <p class="text-xs text-textMuted">Running <code class="font-mono">waylode doctor --json</code>…</p>
  {:else if summary}
    {#if summary.available}
      <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-micro text-textMuted">
        <span>
          Binaries: <strong class="text-textPrimary">{summary.binaries_installed}/{summary.binaries_total}</strong>
        </span>
        {#if summary.stale_process_count > 0}
          <span class="text-warn">Stale MCP processes: {summary.stale_process_count}</span>
        {/if}
        {#if summary.mcp_issue_count > 0}
          <span class="text-warn">MCP config issues: {summary.mcp_issue_count}</span>
        {/if}
        {#if summary.ok && summary.warnings.length === 0}
          <span>All companion binaries, MCP configs, and OS sandbox checks passed.</span>
        {/if}
      </div>
    {/if}

    {#if visibleWarnings.length > 0}
      <ul class="space-y-1 text-micro text-warn leading-snug">
        {#each visibleWarnings as warning, index (`${index}:${warning}`)}
          <li class="break-words">• {warning}</li>
        {/each}
      </ul>
      {#if hiddenWarningCount > 0}
        <p class="text-micro text-textMuted">
          +{hiddenWarningCount} more warning{hiddenWarningCount === 1 ? "" : "s"} in <code class="font-mono">waylode doctor</code>.
        </p>
      {/if}
    {/if}

    {#if summary.remediation_command}
      <div class="flex items-center gap-2 rounded-lg border border-edge/65 bg-surfaceHover/50 px-2.5 py-1.5">
        <code class="font-mono text-micro text-textPrimary flex-1 break-all">{summary.remediation_command}</code>
        <button
          type="button"
          class="gp-btn shrink-0 inline-flex items-center gap-1"
          data-size="sm"
          onclick={() => void copyFixCommand()}
        >
          <Clipboard size={10} />
          <span>{copied ? "Copied" : "Copy"}</span>
        </button>
      </div>
    {/if}
  {/if}
</section>
