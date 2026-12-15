<script lang="ts">
  /**
   * Interactive Environment Readiness view backed by the shared Rust setup doctor
   * (`cmd_doctor_report`). Groups checks into Core Git & GitHub, Optional Analysis
   * Tools, Agent CLIs & MCP, and Safe Fixes, with inline remediation actions and
   * automatic refresh on window focus after external terminal authentication.
   */
  import { onMount } from "svelte";
  import {
    Activity,
    AlertTriangle,
    Bot,
    Check,
    ClipboardCopy,
    Copy,
    Download,
    GitBranch,
    RefreshCw,
    ShieldCheck,
    Wrench,
  } from "@lucide/svelte";
  import {
    computeReadinessSummary,
    doctorReadinessStore,
    formatRedactedDoctorReport,
    refreshDoctorReport,
    watchWindowFocusForReadiness,
    type ReadinessCategory,
  } from "../../tools/doctorReadiness";
  import {
    cancelInstall,
    onboardingStore,
    refreshSuiteStatus,
    refreshToolsStatus,
    runInstall,
    runInstallStack,
  } from "../../tools/onboardingStore";
  import { copyText } from "../../desktop/clipboard";
  import BrandMark from "../BrandMark.svelte";

  let {
    onConnectAgent,
    onOpenPreflight,
  }: {
    onConnectAgent?: () => void;
    onOpenPreflight?: () => void;
  } = $props();

  const status = onboardingStore.status;
  const installing = onboardingStore.installing;
  const progressLine = onboardingStore.progressLine;
  const stackInstall = onboardingStore.stackInstall;

  let activeCategory = $state<ReadinessCategory | "all">("all");
  let copiedKey = $state<string | null>(null);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  const report = $derived($doctorReadinessStore.report);
  const loading = $derived($doctorReadinessStore.loading);
  const fixing = $derived($doctorReadinessStore.fixing);
  const error = $derived($doctorReadinessStore.error);
  const summary = $derived(report ? computeReadinessSummary(report) : null);

  const optionalToolIds = new Set(["devmap", "manvi", "dcstore", "dcverify", "dcgrep"]);
  const optionalTools = $derived(
    report ? report.binaries.filter((b) => optionalToolIds.has(b.id)) : [],
  );
  const companionTools = $derived(
    report ? report.binaries.filter((b) => !optionalToolIds.has(b.id)) : [],
  );
  const coreCredentials = $derived(
    report ? report.credentials.filter((c) => c.category === "core") : [],
  );
  const missingOptionalCount = $derived(optionalTools.filter((t) => !t.installed).length);
  const unfixedStaleCount = $derived(
    report ? report.stale_processes.filter((p) => !p.killed).length : 0,
  );
  const unfixedMcpCount = $derived(
    report ? report.mcp_duplicates.filter((d) => d.status === "missing_env").length : 0,
  );

  onMount(() => {
    void refreshDoctorReport();
    const stopFocusWatch = watchWindowFocusForReadiness(() => {
      void refreshDoctorReport();
      void refreshToolsStatus();
      void refreshSuiteStatus();
    });
    return () => {
      stopFocusWatch();
      if (copyTimer) clearTimeout(copyTimer);
    };
  });

  async function handleCopy(key: string, text: string) {
    if (!text) return;
    const ok = await copyText(text);
    if (!ok) return;
    copiedKey = key;
    if (copyTimer) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      if (copiedKey === key) copiedKey = null;
    }, 1800);
  }

  async function handleCopyRedactedReport() {
    if (!report) return;
    const text = formatRedactedDoctorReport(report);
    await handleCopy("redacted-report", text);
  }

  async function handleRescan() {
    await Promise.all([
      refreshDoctorReport(),
      refreshToolsStatus(),
      refreshSuiteStatus(),
    ]);
  }

  async function handleApplySafeFixes() {
    await refreshDoctorReport({ fix: true });
    void refreshToolsStatus();
    void refreshSuiteStatus();
  }

  async function handleInstallStack() {
    const ok = await runInstallStack({ devcouncilPreset: "analysis" });
    if (ok) {
      await refreshDoctorReport();
    }
  }

  async function handleInstallSingle(tool: "devmap" | "manvi") {
    const outcome = await runInstall(tool, null, tool === "devmap" ? "analysis" : null);
    if (outcome?.ok) {
      await refreshDoctorReport();
    }
  }

  function statusTone(state: string): "ok" | "warn" | "danger" | "neutral" {
    if (state === "ready" || state === "ok" || state === "fixed") return "ok";
    if (state === "warning" || state === "missing_env") return "warn";
    if (state === "missing" || state === "malformed") return "danger";
    return "neutral";
  }

  function statusLabel(state: string): string {
    if (state === "ready") return "Ready";
    if (state === "warning") return "Needs attention";
    if (state === "missing") return "Missing";
    if (state === "fixed") return "Fixed";
    if (state === "missing_env") return "Fixable";
    return state;
  }

  const navItems = $derived<
    Array<{
      id: ReadinessCategory | "all";
      label: string;
      count: string;
      issues: number;
    }>
  >([
    {
      id: "all",
      label: "All Checks",
      count: summary ? `${summary.passed}/${summary.total}` : "—",
      issues: summary?.issues ?? 0,
    },
    {
      id: "core",
      label: "Core Git & GitHub",
      count: summary ? `${summary.categories.core.passed}/${summary.categories.core.total}` : "—",
      issues: summary?.categories.core.issues ?? 0,
    },
    {
      id: "tools",
      label: "Optional Analysis Tools",
      count: summary ? `${summary.categories.tools.passed}/${summary.categories.tools.total}` : "—",
      issues: summary?.categories.tools.issues ?? 0,
    },
    {
      id: "agents",
      label: "Agent CLIs & MCP",
      count: summary ? `${summary.categories.agents.passed}/${summary.categories.agents.total}` : "—",
      issues: summary?.categories.agents.issues ?? 0,
    },
    {
      id: "fixes",
      label: "Safe Fixes",
      count: summary ? (summary.safeFixCount > 0 ? `${summary.safeFixCount}` : "Clean") : "—",
      issues: summary?.safeFixCount ?? 0,
    },
  ]);

  const showSection = (category: ReadinessCategory) =>
    activeCategory === "all" || activeCategory === category;
</script>

<div class="grid grid-cols-1 md:grid-cols-[204px_1fr] gap-4 items-start" data-testid="environment-readiness">
  <!-- Left Category Rail -->
  <aside class="rounded-xl border border-edge bg-background/50 p-3 space-y-3 md:sticky md:top-0">
    <div class="space-y-1">
      <div class="flex items-center justify-between gap-2">
        <span class="text-meta font-semibold text-textPrimary flex items-center gap-1.5">
          <Activity size={13} class="text-accent shrink-0" />
          Readiness
        </span>
        {#if summary}
          <span
            class="gp-chip text-micro"
            data-tone={summary.issues === 0 ? "ok" : "warn"}
            data-kind="label"
          >
            {summary.passed}/{summary.total}
          </span>
        {/if}
      </div>
      <p class="text-micro text-textMuted leading-snug">
        Local non-mutating check. Auto-refreshes when you return to Waylode.
      </p>
    </div>

    <nav aria-label="Readiness categories" class="space-y-1">
      {#each navItems as item (item.id)}
        <button
          type="button"
          class="w-full flex items-center justify-between gap-2 rounded-lg px-2.5 py-1.5 text-left text-micro transition-colors {activeCategory === item.id
            ? 'bg-accent/15 text-textPrimary font-medium'
            : 'text-textSecondary hover:bg-surfaceHover'}"
          aria-current={activeCategory === item.id ? "page" : undefined}
          onclick={() => (activeCategory = item.id)}
        >
          <span class="truncate">{item.label}</span>
          <span
            class="font-mono text-micro shrink-0 {item.issues > 0 ? 'text-warn' : 'text-textMuted'}"
          >
            {item.count}
          </span>
        </button>
      {/each}
    </nav>

    <div class="pt-2 space-y-1.5">
      <button
        type="button"
        class="gp-btn w-full justify-center text-micro inline-flex items-center gap-1.5"
        data-size="sm"
        disabled={loading || fixing}
        onclick={() => void handleRescan()}
        data-testid="readiness-rescan"
      >
        <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
        {loading ? "Scanning…" : "Rescan"}
      </button>
      <button
        type="button"
        class="gp-btn w-full justify-center text-micro inline-flex items-center gap-1.5"
        data-size="sm"
        disabled={!report}
        onclick={() => void handleCopyRedactedReport()}
        data-testid="readiness-copy-report"
      >
        {#if copiedKey === "redacted-report"}
          <Check size={11} class="text-ok" />
          Copied redacted report
        {:else}
          <ClipboardCopy size={11} />
          Copy redacted report
        {/if}
      </button>
    </div>
  </aside>

  <!-- Right Check Groups -->
  <div class="space-y-3 min-w-0">
    {#if error}
      <div class="gp-notice" data-tone="danger" role="alert" data-testid="readiness-error">
        <AlertTriangle size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
        <div class="min-w-0 flex-1 space-y-1.5">
          <p class="text-meta">Couldn't run environment readiness check: {error}</p>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void handleRescan()}>
            Try again
          </button>
        </div>
      </div>
    {:else if !report && loading}
      <div class="rounded-xl border border-edge bg-background/50 p-4 text-meta text-textMuted">
        Checking Git, GitHub CLI, optional analysis binaries, and agent CLIs…
      </div>
    {:else if report}
      <!-- 1. Core Git & GitHub -->
      {#if showSection("core")}
        <section
          aria-label="Core Git and GitHub"
          class="rounded-xl border border-edge bg-background/50 p-3.5 space-y-2.5"
          data-testid="readiness-section-core"
        >
          <div class="flex items-center justify-between gap-2">
            <div class="flex items-center gap-1.5 text-meta font-semibold text-textPrimary">
              <GitBranch size={13} class="text-accent shrink-0" />
              <span>Core Git &amp; GitHub</span>
            </div>
            {#if summary}
              <span
                class="gp-chip text-micro"
                data-tone={summary.categories.core.issues === 0 ? "ok" : "warn"}
                data-kind="label"
              >
                {summary.categories.core.passed}/{summary.categories.core.total} ready
              </span>
            {/if}
          </div>

          <div class="space-y-1.5">
            {#each report.core_tools as tool (tool.id)}
              <div class="rounded-lg border border-edgeSoft bg-surface/40 px-3 py-2 flex items-start justify-between gap-3">
                <div class="min-w-0">
                  <div class="flex items-center gap-2">
                    <span class="font-mono text-meta font-medium text-textPrimary">{tool.id}</span>
                    {#if tool.version}
                      <span class="text-micro text-textMuted truncate">{tool.version}</span>
                    {/if}
                  </div>
                  {#if tool.path}
                    <p class="font-mono text-micro text-textMuted truncate mt-0.5">{tool.path}</p>
                  {:else if tool.reason}
                    <p class="text-micro text-warn mt-0.5">{tool.reason}</p>
                  {/if}
                </div>
                <span
                  class="gp-chip text-micro shrink-0"
                  data-tone={tool.installed ? "ok" : "danger"}
                  data-kind="label"
                >
                  {tool.installed ? "Ready" : "Missing"}
                </span>
              </div>
            {/each}

            {#each coreCredentials as cred (cred.id)}
              <div class="rounded-lg border border-edgeSoft bg-surface/40 px-3 py-2 space-y-1.5">
                <div class="flex items-start justify-between gap-3">
                  <div class="min-w-0">
                    <div class="text-meta font-medium text-textPrimary">{cred.label}</div>
                    <p class="text-micro text-textMuted leading-snug mt-0.5">{cred.detail}</p>
                  </div>
                  <span
                    class="gp-chip text-micro shrink-0"
                    data-tone={statusTone(cred.status)}
                    data-kind="label"
                  >
                    {statusLabel(cred.status)}
                  </span>
                </div>
                {#if cred.status !== "ready" && cred.fix_command}
                  <div class="flex items-center gap-2 rounded-md bg-background/70 border border-edgeSoft px-2.5 py-1.5">
                    <code class="font-mono text-micro text-textPrimary flex-1 truncate">{cred.fix_command}</code>
                    <button
                      type="button"
                      class="gp-btn shrink-0 inline-flex items-center gap-1"
                      data-size="sm"
                      onclick={() => void handleCopy(`cred:${cred.id}`, cred.fix_command ?? "")}
                    >
                      {#if copiedKey === `cred:${cred.id}`}
                        <Check size={10} class="text-ok" />
                        Copied
                      {:else}
                        <Copy size={10} />
                        Copy
                      {/if}
                    </button>
                  </div>
                {/if}
              </div>
            {/each}
          </div>
        </section>
      {/if}

      <!-- 2. Optional Analysis Tools -->
      {#if showSection("tools")}
        <section
          aria-label="Optional Analysis Tools"
          class="rounded-xl border border-edge bg-background/50 p-3.5 space-y-2.5"
          data-testid="readiness-section-tools"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="space-y-0.5">
              <div class="flex flex-wrap items-center gap-2">
                <span class="flex items-center gap-1.5 text-meta font-semibold text-textPrimary">
                  <Download size={13} class="text-accent shrink-0" />
                  <span>Optional Analysis Tools</span>
                </span>
                <span class="gp-chip text-micro" data-tone="ok" data-kind="label">
                  <ShieldCheck size={10} class="inline mr-0.5" />
                  Prebuilt SHA-256 verified
                </span>
              </div>
              <p class="text-micro text-textMuted">
                No Rust or Go required for verified prebuilt binaries — falls back to local toolchain if needed.
              </p>
            </div>
            {#if missingOptionalCount > 0 && $installing === null}
              <button
                type="button"
                class="gp-btn gp-btn-primary text-micro inline-flex items-center gap-1.5 shrink-0"
                data-size="sm"
                onclick={() => void handleInstallStack()}
                data-testid="readiness-install-stack"
              >
                <Download size={11} />
                Install DevCouncil &amp; Manvi
              </button>
            {/if}
          </div>

          {#if $installing !== null}
            <div class="rounded-lg border border-accent/35 bg-accent/8 px-3 py-2 space-y-1">
              <div class="flex items-center justify-between gap-2">
                <span class="text-micro font-medium text-textPrimary">
                  {$stackInstall.currentLabel ?? `Installing ${$installing}…`}
                </span>
                <button type="button" class="gp-btn" data-size="sm" onclick={() => void cancelInstall()}>
                  Cancel
                </button>
              </div>
              {#if $progressLine}
                <p class="font-mono text-micro text-textMuted truncate">{$progressLine}</p>
              {/if}
            </div>
          {/if}

          {#if $stackInstall.failed}
            <div class="gp-notice" data-tone="warn" role="status">
              <div class="space-y-1 text-micro">
                <p>{$stackInstall.failed.reason}</p>
                {#if onOpenPreflight}
                  <button type="button" class="gp-btn" data-size="sm" onclick={onOpenPreflight}>
                    Review prerequisites
                  </button>
                {/if}
              </div>
            </div>
          {/if}

          <div class="space-y-1.5">
            {#each optionalTools as tool (tool.id)}
              {@const isManvi = tool.id === "manvi"}
              {@const canInstallInline = (tool.id === "devmap" || tool.id === "manvi") && !tool.installed}
              <div class="rounded-lg border border-edgeSoft bg-surface/40 px-3 py-2 flex items-center justify-between gap-3">
                <div class="min-w-0">
                  <div class="flex items-center gap-1.5">
                    {#if isManvi}
                      <BrandMark mark="manvi" size={12} class="shrink-0" />
                    {/if}
                    <span class="font-mono text-meta font-medium text-textPrimary">{tool.id}</span>
                    {#if tool.version}
                      <span class="text-micro text-textMuted truncate">{tool.version}</span>
                    {/if}
                  </div>
                  {#if tool.path}
                    <p class="font-mono text-micro text-textMuted truncate mt-0.5">{tool.path}</p>
                  {:else if tool.reason}
                    <p class="text-micro text-textMuted mt-0.5">{tool.reason}</p>
                  {/if}
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  <span
                    class="gp-chip text-micro"
                    data-tone={tool.installed ? "ok" : "warn"}
                    data-kind="label"
                  >
                    {tool.installed ? "Ready" : "Missing"}
                  </span>
                  {#if canInstallInline}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={$installing !== null}
                      onclick={() => void handleInstallSingle(tool.id === "manvi" ? "manvi" : "devmap")}
                    >
                      Install
                    </button>
                  {/if}
                </div>
              </div>
            {/each}
          </div>
        </section>
      {/if}

      <!-- 3. Agent CLIs & MCP -->
      {#if showSection("agents")}
        <section
          aria-label="Agent CLIs and MCP"
          class="rounded-xl border border-edge bg-background/50 p-3.5 space-y-2.5"
          data-testid="readiness-section-agents"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-1.5 text-meta font-semibold text-textPrimary">
              <Bot size={13} class="text-accent shrink-0" />
              <span>Agent CLIs &amp; MCP</span>
            </div>
            {#if onConnectAgent}
              <button
                type="button"
                class="gp-btn text-micro"
                data-size="sm"
                onclick={onConnectAgent}
              >
                Connect agent
              </button>
            {/if}
          </div>

          <div class="space-y-1.5">
            {#each report.agent_clis as agent (agent.host)}
              <div class="rounded-lg border border-edgeSoft bg-surface/40 px-3 py-2 flex items-start justify-between gap-3">
                <div class="min-w-0">
                  <div class="flex items-center gap-2">
                    <span class="text-meta font-medium text-textPrimary">{agent.label}</span>
                    <span class="font-mono text-micro text-textMuted">{agent.program}</span>
                  </div>
                  <p class="text-micro text-textMuted leading-snug mt-0.5">{agent.detail}</p>
                  {#if agent.path}
                    <p class="font-mono text-micro text-textMuted truncate mt-0.5">{agent.path}</p>
                  {/if}
                </div>
                <span
                  class="gp-chip text-micro shrink-0"
                  data-tone={statusTone(agent.status)}
                  data-kind="label"
                >
                  {statusLabel(agent.status)}
                </span>
              </div>
            {/each}
          </div>

          {#if companionTools.length > 0}
            <div class="pt-1 flex flex-wrap gap-1.5">
              {#each companionTools as bin (bin.id)}
                <span
                  class="gp-chip text-micro font-mono"
                  data-tone={bin.installed ? "ok" : "neutral"}
                  data-kind="label"
                  title={bin.path ?? bin.reason ?? ""}
                >
                  {bin.id}: {bin.installed ? "ready" : "missing"}
                </span>
              {/each}
            </div>
          {/if}
        </section>
      {/if}

      <!-- 4. Safe Fixes -->
      {#if showSection("fixes")}
        <section
          aria-label="Safe Fixes"
          class="rounded-xl border border-edge bg-background/50 p-3.5 space-y-2.5"
          data-testid="readiness-section-fixes"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="space-y-0.5">
              <div class="flex items-center gap-1.5 text-meta font-semibold text-textPrimary">
                <Wrench size={13} class="text-accent shrink-0" />
                <span>Safe Fixes</span>
              </div>
              <p class="text-micro text-textMuted">
                Restarts stale companion processes and removes duplicate MCP entries without touching user files.
              </p>
            </div>
            {#if (summary?.safeFixCount ?? 0) > 0}
              <button
                type="button"
                class="gp-btn gp-btn-primary text-micro inline-flex items-center gap-1.5 shrink-0"
                data-size="sm"
                disabled={fixing || loading}
                onclick={() => void handleApplySafeFixes()}
                data-testid="readiness-apply-fixes"
              >
                <Wrench size={11} />
                {fixing ? "Applying fixes…" : `Apply safe fixes (${summary?.safeFixCount})`}
              </button>
            {:else}
              <span class="gp-chip text-micro" data-tone="ok" data-kind="label">All clean</span>
            {/if}
          </div>

          {#if report.fixes_applied.length > 0}
            <div class="gp-notice" data-tone="ok" role="status">
              <div class="space-y-0.5 text-micro">
                <p class="font-medium">Applied safe fixes:</p>
                {#each report.fixes_applied as fixLine, i (`fix#${i}`)}
                  <p>• {fixLine}</p>
                {/each}
              </div>
            </div>
          {/if}

          <div class="grid gap-2 sm:grid-cols-2">
            <div class="rounded-lg border border-edgeSoft bg-surface/40 px-3 py-2">
              <div class="flex items-center justify-between gap-2">
                <span class="text-micro font-medium text-textPrimary">Stale processes</span>
                <span
                  class="gp-chip text-micro"
                  data-tone={unfixedStaleCount === 0 ? "ok" : "warn"}
                  data-kind="label"
                >
                  {unfixedStaleCount === 0 ? "None" : `${unfixedStaleCount} stale`}
                </span>
              </div>
              <p class="text-micro text-textMuted mt-0.5">
                {unfixedStaleCount === 0
                  ? "No companion processes older than their binary on disk."
                  : `${unfixedStaleCount} running binary predates its file on disk.`}
              </p>
            </div>

            <div class="rounded-lg border border-edgeSoft bg-surface/40 px-3 py-2">
              <div class="flex items-center justify-between gap-2">
                <span class="text-micro font-medium text-textPrimary">MCP configuration</span>
                <span
                  class="gp-chip text-micro"
                  data-tone={unfixedMcpCount === 0 ? "ok" : "warn"}
                  data-kind="label"
                >
                  {unfixedMcpCount === 0 ? "Clean" : `${unfixedMcpCount} fixable`}
                </span>
              </div>
              <p class="text-micro text-textMuted mt-0.5">
                {unfixedMcpCount === 0
                  ? "No duplicate or incomplete MCP server entries detected."
                  : `${unfixedMcpCount} MCP config entry needs automatic repair.`}
              </p>
            </div>
          </div>

          {#if report.warnings.length > 0}
            <div class="space-y-1 text-micro text-warn">
              {#each report.warnings as warning, i (`warn#${i}`)}
                <p>• {warning}</p>
              {/each}
            </div>
          {/if}
        </section>
      {/if}
    {/if}
  </div>
</div>
