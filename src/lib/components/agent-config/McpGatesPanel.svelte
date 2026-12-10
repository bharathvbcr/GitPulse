<script lang="ts">
  import { onMount } from "svelte";
  import { RefreshCw, ShieldCheck } from "@lucide/svelte";
  import {
    getMcpFamilies,
    saveMcpFamilies,
    type McpFamiliesState,
    type McpFamilySettings,
  } from "../../agentConfig/client";
  import { formatError } from "../../ui/formatError";
  import Checkbox from "../Checkbox.svelte";

  let { active = true }: { active?: boolean } = $props();

  let state = $state<McpFamiliesState | null>(null);
  let loading = $state(false);
  let savingKey = $state<string | null>(null);
  let error = $state<string | null>(null);
  let notice = $state<string | null>(null);
  let loaded = false;

  async function load() {
    loading = true;
    error = null;
    try {
      state = await getMcpFamilies();
      loaded = true;
    } catch (err) {
      error = formatError(err);
    } finally {
      loading = false;
    }
  }

  onMount(() => {
    if (active && !loaded) void load();
  });

  $effect(() => {
    if (active && !loaded && !loading) void load();
  });

  async function toggleFamily(key: keyof McpFamilySettings, enabled: boolean) {
    if (!state || savingKey) return;
    const nextSettings: McpFamilySettings = {
      ...state.settings,
      [key]: enabled,
    };
    savingKey = key;
    error = null;
    notice = null;
    try {
      state = await saveMcpFamilies(nextSettings);
      notice = `Saved "${key}" tool family (${enabled ? "enabled" : "disabled"}) to tools.json.`;
    } catch (err) {
      error = formatError(err);
    } finally {
      savingKey = null;
    }
  }
</script>

<div class="flex flex-col gap-4" data-testid="mcp-gates-panel">
  <div class="flex items-start justify-between gap-3">
    <div>
      <h2 class="text-sm font-semibold text-textPrimary flex items-center gap-1.5">
        <ShieldCheck size={15} class="text-accent" />
        <span>MCP Tool-Family Gates</span>
      </h2>
      <p class="text-micro text-textMuted mt-0.5">
        Control which Waylode MCP tool families are available to connected agents. Persisted directly to
        <code class="font-mono">tools.json</code>. <code class="font-mono">awake</code> stays off by default.
      </p>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={loading}
      onclick={() => void load()}
    >
      <RefreshCw size={11} class={loading ? "animate-spin" : ""} />
      <span>Reload</span>
    </button>
  </div>

  {#if error}
    <div class="gp-notice text-micro" data-tone="danger" role="alert">{error}</div>
  {/if}
  {#if notice}
    <div class="gp-notice text-micro" data-tone="ok" role="status">{notice}</div>
  {/if}

  {#if !state && loading}
    <p class="text-micro text-textMuted">Loading MCP tool-family gates…</p>
  {:else if state}
    <div class="grid grid-cols-1 md:grid-cols-2 gap-2.5">
      {#each state.families as family (family.key)}
        <div
          class="gp-card p-3 flex flex-col gap-2 bg-surface"
          data-testid={`mcp-family-card-${family.key}`}
        >
          <div class="flex items-start justify-between gap-2">
            <div class="min-w-0">
              <div class="flex items-center gap-1.5 flex-wrap">
                <span class="text-meta font-medium text-textPrimary">{family.label}</span>
                <span class="gp-chip" data-tone="neutral" data-testid={`mcp-family-count-${family.key}`}>
                  {family.tool_count} {family.tool_count === 1 ? "tool" : "tools"}
                </span>
                {#if !family.default_enabled}
                  <span class="gp-chip" data-tone="warn">Off by default</span>
                {/if}
              </div>
              <div class="font-mono text-micro text-textMuted mt-0.5">mcp.{family.key}</div>
            </div>
            <Checkbox
              label={family.enabled ? "On" : "Off"}
              ariaLabel={`Toggle ${family.label}`}
              testId={`mcp-family-toggle-${family.key}`}
              disabled={savingKey !== null}
              checked={family.enabled}
              onchange={(checked) => void toggleFamily(family.key, checked)}
            />
          </div>
          <p class="text-micro text-textMuted leading-snug">{family.description}</p>
        </div>
      {/each}
    </div>
  {/if}
</div>
