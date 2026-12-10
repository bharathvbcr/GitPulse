<script lang="ts">
  import { onMount } from "svelte";
  import { AlertTriangle, RefreshCw } from "@lucide/svelte";
  import SettingToggle from "../SettingToggle.svelte";
  import {
    DEFAULT_MCP_FAMILY_SETTINGS,
    MCP_FAMILIES,
    getMcpFamilySettings,
    saveMcpFamilySettings,
    type McpFamilySettings,
  } from "../../settings/agentHub";
  import { formatError } from "../../ui/formatError";

  let { active = false }: { active?: boolean } = $props();

  let families = $state<McpFamilySettings>({ ...DEFAULT_MCP_FAMILY_SETTINGS });
  let loaded = $state(false);
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function load() {
    if (busy) return;
    busy = true;
    error = null;
    try {
      families = await getMcpFamilySettings();
      loaded = true;
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  onMount(() => {
    if (active && !loaded) void load();
  });

  $effect(() => {
    if (active && !loaded) void load();
  });

  async function toggleFamily(key: keyof McpFamilySettings, next: boolean) {
    const prev = { ...families };
    const updated: McpFamilySettings = { ...families, [key]: next };
    families = updated;
    busy = true;
    error = null;
    try {
      families = await saveMcpFamilySettings(updated);
    } catch (err) {
      families = prev;
      error = formatError(err);
    } finally {
      busy = false;
    }
  }
</script>

<div class="flex flex-col gap-2" data-testid="mcp-families-setting">
  <div class="flex items-center justify-between gap-2">
    <div>
      <h4 class="gp-label">MCP tool families</h4>
      <p class="text-micro text-textMuted">
        Gate which Waylode tool families <code class="font-mono">waylode-mcp</code> exposes to connected agents. Persisted in <code class="font-mono">tools.json</code>.
      </p>
    </div>
    <button
      type="button"
      class="gp-btn"
      data-size="sm"
      disabled={busy}
      onclick={() => void load()}
    >
      <RefreshCw size={11} class={busy ? "animate-spin" : ""} />
      <span>Reload</span>
    </button>
  </div>

  {#if error}
    <div class="flex items-start gap-1.5 text-warn text-micro" role="alert">
      <AlertTriangle size={12} class="shrink-0 mt-px" />
      <span data-testid="mcp-families-error">{error}</span>
    </div>
  {/if}

  <div class="flex flex-col gap-1">
    {#each MCP_FAMILIES as family (family.key)}
      <div class="py-1" data-testid={`mcp-family-${family.key}`}>
        <SettingToggle
          label={family.label}
          description={family.description}
          ariaLabel={`Enable ${family.label} MCP tool family`}
          checked={families[family.key]}
          disabled={busy}
          onchange={(next) => void toggleFamily(family.key, next)}
        />
      </div>
    {/each}
  </div>
</div>
