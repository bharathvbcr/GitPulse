<script lang="ts">
  /**
   * Unified Agent safety & recovery controls for `tools.json`:
   * - `turn_checkpoints.enabled` (macOS only)
   * - `shared_checkout_guard` (`off` | `ask` | `enforce`)
   * - `mcp.awake` (macOS only, opt-in with explicit 24-hour wake warning)
   */
  import { onMount } from "svelte";
  import { AlertTriangle } from "@lucide/svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import SettingSegment from "./SettingSegment.svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { askConfirm } from "../stores/modalStore";
  import { formatError } from "../ui/formatError";
  import {
    agentSafetyStore,
    loadAgentSafetySettings,
    saveAgentSafetySettings,
    type SharedCheckoutGuardMode,
  } from "../stores/agentSafetyStore";

  export type AgentSafetyPart =
    | "all"
    | "turn-checkpoints"
    | "shared-checkout-guard"
    | "mcp-keep-awake";

  let {
    active = true,
    part = "all",
  }: {
    active?: boolean;
    /** Renders either the full card ("all") or one row inside SettingsModal. */
    part?: AgentSafetyPart;
  } = $props();

  const GUARD_OPTIONS: readonly {
    value: SharedCheckoutGuardMode;
    label: string;
    title: string;
  }[] = [
    {
      value: "off",
      label: "Off",
      title: "Advisory notice only when another live session holds a claim",
    },
    {
      value: "ask",
      label: "Ask",
      title: "Prompt before editing a file another live session claimed",
    },
    {
      value: "enforce",
      label: "Enforce",
      title: "Deny concurrent edits to claimed files, even in bypass mode",
    },
  ];

  const isMac = $derived($hostPlatform.os === "macos");
  const settings = $derived($agentSafetyStore);

  let busy = $state(false);
  let error = $state("");
  let loaded = false;

  function load() {
    if (loaded) return;
    loaded = true;
    void loadAgentSafetySettings();
  }

  onMount(() => {
    if (active) load();
  });

  $effect(() => {
    if (active) load();
  });

  async function savePatch(patch: Partial<typeof settings>) {
    busy = true;
    error = "";
    try {
      await saveAgentSafetySettings(patch);
    } catch (err) {
      error = formatError(err);
    } finally {
      busy = false;
    }
  }

  async function setTurnCheckpoints(next: boolean) {
    if (!isMac || busy || next === settings.turn_checkpoints_enabled) return;
    await savePatch({ turn_checkpoints_enabled: next });
  }

  async function setSharedCheckoutGuard(next: SharedCheckoutGuardMode) {
    if (busy || next === settings.shared_checkout_guard) return;
    await savePatch({ shared_checkout_guard: next });
  }

  async function setMcpAwake(next: boolean) {
    if (!isMac || busy || next === settings.mcp_awake) return;
    if (next) {
      const confirmed = await askConfirm({
        title: "Enable MCP Keep Awake access?",
        message:
          "Allow MCP agents to start Keep Awake sessions on this Mac. An active MCP session can keep your Mac awake for up to 24 hours.",
        confirmLabel: "Enable MCP Keep Awake",
        cancelLabel: "Cancel",
      });
      if (!confirmed) return;
    }
    await savePatch({ mcp_awake: next });
  }

  const showTurnCheckpoints = $derived(part === "all" || part === "turn-checkpoints");
  const showSharedCheckoutGuard = $derived(part === "all" || part === "shared-checkout-guard");
  const showMcpKeepAwake = $derived(part === "all" || part === "mcp-keep-awake");
</script>

<div class={part === "all" ? "gp-card p-4 flex flex-col gap-3" : "flex flex-col gap-2"} data-agent-safety-settings>
  {#if part === "all"}
    <h3 class="gp-label">Agent safety &amp; recovery</h3>
  {/if}

  {#if showTurnCheckpoints}
    <div data-testid="agent-safety-turn-checkpoints">
      <SettingToggle
        label="Turn checkpoints"
        description="Record automatic worktree snapshots at agent turn boundaries. Available on macOS. Restore checkpoints anytime from History -> Diff -> Turns."
        ariaLabel="Turn checkpoints"
        checked={settings.turn_checkpoints_enabled}
        disabled={busy || !isMac}
        onchange={(next) => void setTurnCheckpoints(next)}
      />
      {#if !isMac}
        <p
          class="text-textMuted text-micro mt-1"
          role="status"
          data-testid="turn-checkpoints-platform-notice"
        >
          Turn checkpoints are available on macOS only. Capture stays disabled on this operating system.
        </p>
      {/if}
    </div>
  {/if}

  {#if showSharedCheckoutGuard}
    <div
      class="flex items-start justify-between gap-3 py-1.5"
      data-testid="agent-safety-shared-checkout-guard"
    >
      <div class="min-w-0">
        <div class="text-textPrimary text-meta font-medium">Shared worktree guard</div>
        <div class="text-textMuted text-micro mt-0.5">
          Choose how the collision hook responds when another live agent session holds a recent claim on the same file.
        </div>
      </div>
      <div class="mt-0.5 shrink-0">
        <SettingSegment
          ariaLabel="Shared worktree guard"
          options={GUARD_OPTIONS}
          value={settings.shared_checkout_guard}
          size="sm"
          disabled={busy}
          onselect={(next) => void setSharedCheckoutGuard(next)}
        />
      </div>
    </div>
  {/if}

  {#if showMcpKeepAwake}
    <div class="space-y-1.5" data-testid="agent-safety-mcp-keep-awake">
      <SettingToggle
        label="MCP Keep Awake access"
        description="Allow MCP agents to start Keep Awake sessions on macOS."
        ariaLabel="MCP Keep Awake access"
        checked={settings.mcp_awake}
        disabled={busy || !isMac}
        onchange={(next) => void setMcpAwake(next)}
      />
      <div class="gp-notice" data-tone="warn" role="note" data-testid="mcp-awake-warning">
        <AlertTriangle size={14} class="shrink-0 mt-0.5" />
        <div class="min-w-0 flex-1">
          Opt-in only. An active MCP session can keep this Mac awake for up to 24 hours.
        </div>
      </div>
      {#if !isMac}
        <p
          class="text-textMuted text-micro"
          role="status"
          data-testid="mcp-awake-platform-notice"
        >
          MCP Keep Awake access is available on macOS only.
        </p>
      {/if}
    </div>
  {/if}

  {#if error}
    <p class="text-danger text-micro" role="alert" data-testid="agent-safety-error">{error}</p>
  {/if}
</div>
