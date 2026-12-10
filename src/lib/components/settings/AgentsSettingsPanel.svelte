<script lang="ts">
  import { AlertTriangle, Check, Copy, Plug } from "@lucide/svelte";
  import { interfaceStore } from "../../stores/interfaceStore";
  import { hostPlatform } from "../../stores/platformStore";
  import { repoStore } from "../../stores/repoStore";
  import { harnessStore } from "../../stores/harnessStore";
  import { getMcpInfo } from "../../insights/client";
  import type { McpInfo } from "../../insights/types";
  import { copyText } from "../../desktop/clipboard";
  import { formatError } from "../../ui/formatError";
  import {
    appleIntelligenceStatus,
    appleReady,
    type AppleIntelligenceStatus,
  } from "../../ai/appleIntelligence";
  import { DEFAULT_LIVE_RUNS, MAX_LIVE_RUNS } from "../../workbench/vocabulary";
  import { DEFAULT_TERMINAL_SESSIONS, MAX_TERMINAL_SESSIONS } from "../../terminal/sessionLimit";
  import type { SettingsSubTabId } from "../../ui/settingsSections";
  import SettingToggle from "../SettingToggle.svelte";
  import ExternalToolsPanel from "../ExternalToolsPanel.svelte";
  import TrustedFoldersSetting from "../TrustedFoldersSetting.svelte";
  import ManviConnection from "../ManviConnection.svelte";
  import LocalModelServers from "../LocalModelServers.svelte";
  import ManviStewardSettings from "../ManviStewardSettings.svelte";
  import DevcouncilSuitePanel from "../DevcouncilSuitePanel.svelte";
  import AgentIntegrationPanel from "../AgentIntegrationPanel.svelte";
  import AgentConnectPanel from "../AgentConnectPanel.svelte";
  import SessionAlertSettings from "../SessionAlertSettings.svelte";
  import AgentDefaultsSettings from "../AgentDefaultsSettings.svelte";
  import IsolationSettingsSection from "../IsolationSettingsSection.svelte";
  import LappiSettings from "../LappiSettings.svelte";
  import AgentLimitSetting from "../AgentLimitSetting.svelte";
  import KeepTerminalsSetting from "../KeepTerminalsSetting.svelte";
  import AgentShellReadsSetting from "../AgentShellReadsSetting.svelte";
  import AgentSettingSourcesSetting from "../AgentSettingSourcesSetting.svelte";
  import AgentModelSettings from "../AgentModelSettings.svelte";
  import CustomLaunchersEditor from "./CustomLaunchersEditor.svelte";
  import SettingsDisclosure from "./SettingsDisclosure.svelte";

  let {
    isOpen = false,
    active = false,
    activeSubTab = "defaults",
    shown,
    expandedDisclosures = new Set<string>(),
    onClose,
    onRunToolsSetup,
  }: {
    isOpen?: boolean;
    active?: boolean;
    activeSubTab?: SettingsSubTabId;
    shown: (id: string) => boolean;
    expandedDisclosures?: ReadonlySet<string>;
    onClose?: () => void;
    onRunToolsSetup?: () => void;
  } = $props();

  const any = (ids: readonly string[]): boolean => ids.some(shown);

  // Identifiers that are data, not copy: the first agent tool to try, and the
  // two CLIs the install ladder manages.
  const FIRST_AGENT_TOOL = "waylode_insights";
  const LIMIT_FIELDS = { liveRuns: "max_live_runs", terminalSessions: "max_terminal_sessions" } as const;
  const CLI_NAMES = { codeMap: "devmap", policy: "manvi" } as const;

  let apple = $state<AppleIntelligenceStatus | null>(null);
  let mcpInfo = $state<McpInfo | null>(null);
  let mcpError = $state<string | null>(null);
  let mcpCopied = $state("");
  let mcpCopyTimer: ReturnType<typeof setTimeout> | undefined;

  async function loadApple() {
    const status = await appleIntelligenceStatus();
    if (isOpen) apple = status;
  }

  async function loadMcpInfo() {
    try {
      mcpInfo = await getMcpInfo();
      mcpError = null;
    } catch (error) {
      mcpInfo = null;
      mcpError = formatError(error);
    }
  }

  $effect(() => {
    if (!isOpen) return;
    void loadMcpInfo();
    if ($hostPlatform.os === "macos") void loadApple();
  });

  $effect(() => () => {
    if (mcpCopyTimer) clearTimeout(mcpCopyTimer);
  });

  async function copyMcp(key: string, text: string) {
    if (!text) return;
    if (await copyText(text)) {
      mcpCopied = key;
      if (mcpCopyTimer) clearTimeout(mcpCopyTimer);
      mcpCopyTimer = setTimeout(() => (mcpCopied = ""), 1500);
    }
  }

  function buildHostMcpConfig(host: "cursor" | "antigravity" | "opencode", binaryPath: string): string {
    if (!binaryPath) return "";
    if (host === "opencode") {
      return `${JSON.stringify({ mcp: { waylode: { type: "local", command: [binaryPath] } } }, null, 2)}\n`;
    }
    return `${JSON.stringify({ mcpServers: { waylode: { type: "stdio", command: binaryPath } } }, null, 2)}\n`;
  }
</script>

<div class="flex flex-col gap-4">
  <div data-settings-subpanel="defaults" hidden={activeSubTab !== "defaults"} class="flex flex-col gap-4">
    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["agent-defaults"])}>
      <div data-setting="agent-defaults" hidden={!shown("agent-defaults")}>
        <AgentDefaultsSettings active={active && activeSubTab === "defaults"} />
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["agent-isolation"])}>
      <div data-setting="agent-isolation" hidden={!shown("agent-isolation")}>
        <IsolationSettingsSection
          active={active && activeSubTab === "defaults"}
          repoPath={$repoStore.currentPath}
        />
      </div>
    </section>

    <section
      class="gp-card p-4 flex flex-col gap-4"
      hidden={!any(["agent-live-runs", "terminal-sessions", "keep-terminals", "agent-shell-reads"])}
    >
      <h3 class="gp-label">Sessions and limits</h3>
      <div data-setting="agent-live-runs" hidden={!shown("agent-live-runs")}>
        <AgentLimitSetting
          field={LIMIT_FIELDS.liveRuns}
          label="Agents running at once"
          testid="agent-live-runs"
          max={MAX_LIVE_RUNS}
          fallback={DEFAULT_LIVE_RUNS}
          active={active && activeSubTab === "defaults"}
        >
          Task runs that may be live together, across every repository — up to {MAX_LIVE_RUNS}, {DEFAULT_LIVE_RUNS} unless you change it.
          Each checkout still runs one at a time; a busy one gives the next run its own worktree.
          Terminal runs also need a free terminal session.
        </AgentLimitSetting>
      </div>
      <div data-setting="terminal-sessions" hidden={!shown("terminal-sessions")}>
        <AgentLimitSetting
          field={LIMIT_FIELDS.terminalSessions}
          label="Terminal sessions open at once"
          testid="terminal-sessions"
          max={MAX_TERMINAL_SESSIONS}
          fallback={DEFAULT_TERMINAL_SESSIONS}
          active={active && activeSubTab === "defaults"}
        >
          Shells, agent tabs and task terminals that may be open together, across every repository — up to {MAX_TERMINAL_SESSIONS}, {DEFAULT_TERMINAL_SESSIONS} unless you change it.
          Applies to the next session. Lowering it closes nothing; new sessions wait until enough close.
        </AgentLimitSetting>
      </div>
      <div data-setting="keep-terminals" hidden={!shown("keep-terminals")}>
        <KeepTerminalsSetting active={active && activeSubTab === "defaults"} />
      </div>
      <div data-setting="agent-shell-reads" hidden={!shown("agent-shell-reads")}>
        <AgentShellReadsSetting active={active && activeSubTab === "defaults"} />
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["session-alerts", "bell-asks"])}>
      <div data-setting="session-alerts" hidden={!shown("session-alerts")}>
        <SessionAlertSettings active={active && activeSubTab === "defaults"} />
      </div>
      <div data-setting="bell-asks" hidden={!shown("bell-asks")}>
        <SettingToggle
          label="Count a terminal bell as waiting for you"
          description="Off by default: turn this on so a terminal bell from an agent without hooks (Codex, Cursor, or a shell program) counts as waiting on the board, the task pane, the Agents view and the menu-bar count. While off, the Agents view also stops listing a bell as a reason, so a row no longer shows that one rang. Requests an agent reports through its hooks, and errors, always count."
          ariaLabel="Count a terminal bell as waiting for you"
          checked={$interfaceStore.bellAsksForReader}
          onchange={(next) => interfaceStore.setBellAsksForReader(next)}
        />
      </div>
    </section>
  </div>

  <div data-settings-subpanel="models" hidden={activeSubTab !== "models"} class="flex flex-col gap-4">
    <section class="gp-card p-4 flex flex-col gap-4" hidden={!any(["agent-setting-sources", "agent-models"])}>
      <h3 class="gp-label">Settings files and models</h3>
      <div data-setting="agent-setting-sources" hidden={!shown("agent-setting-sources")}>
        <AgentSettingSourcesSetting active={active && activeSubTab === "models"} />
      </div>
      <div data-setting="agent-models" hidden={!shown("agent-models")}>
        <AgentModelSettings active={active && activeSubTab === "models"} />
      </div>
    </section>

    <div data-setting="manvi-policy" hidden={!shown("manvi-policy")}>
      <ManviConnection onNavigate={() => onClose?.()} />
    </div>
    <div data-setting="local-model-servers" hidden={!shown("local-model-servers")}>
      <LocalModelServers />
    </div>
    <div data-setting="manvi-steward" hidden={!shown("manvi-steward")}>
      <ManviStewardSettings active={active && activeSubTab === "models"} repoPath={$repoStore.currentPath} />
    </div>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["apple-intelligence"])}>
      <h3 class="gp-label">Apple Intelligence</h3>
      <div data-setting="apple-intelligence" hidden={!shown("apple-intelligence")}>
        <p class="text-textMuted text-micro mb-2">
          Drafts task titles and descriptions with the on-device model. Nothing leaves
          this computer, and no local model server is needed. Choose it per task in
          the enhancement panel.
        </p>
        <div
          class="flex items-start gap-1.5 text-micro"
          class:text-warn={apple !== null && !appleReady(apple)}
          class:text-textMuted={apple === null || appleReady(apple)}
        >
          {#if apple !== null && !appleReady(apple)}
            <AlertTriangle size={12} class="shrink-0 mt-px" />
          {/if}
          <span data-testid="apple-intelligence-status">
            {apple?.detail ?? "Checking whether Apple Intelligence is available…"}
          </span>
        </div>
        <button
          type="button"
          onclick={() => void loadApple()}
          class="gp-btn mt-2"
          data-size="sm"
        >
          Refresh
        </button>
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["lappi"])}>
      <div data-setting="lappi" hidden={!shown("lappi")}>
        <LappiSettings active={active && activeSubTab === "models"} />
      </div>
    </section>
  </div>

  <div data-settings-subpanel="integrations" hidden={activeSubTab !== "integrations"} class="flex flex-col gap-4">
    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["trusted-folders"])}>
      <div data-setting="trusted-folders" hidden={!shown("trusted-folders")}>
        <TrustedFoldersSetting active={active && activeSubTab === "integrations"} />
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["external-tools"])}>
      <div data-setting="external-tools" hidden={!shown("external-tools")} class="flex flex-col gap-2">
        <h4 class="gp-label">External CLIs</h4>
        <p class="text-textMuted text-micro">
          Install or update <span class="font-mono">{CLI_NAMES.codeMap}</span> (the code map) and
          <span class="font-mono">{CLI_NAMES.policy}</span> (policy checks) via the install ladder:
          PATH → prebuilt release → cargo/go install → local checkout. Env vars still win
          over saved config.
        </p>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          onclick={onRunToolsSetup}
        >
          Run setup
        </button>
        <ExternalToolsPanel onInstalled={(tool) => { if (tool === "manvi") void harnessStore.reconnect(); }} />
        <div class="pt-3">
          <DevcouncilSuitePanel
            repoPath={$repoStore.currentPath}
            active={active && activeSubTab === "integrations"}
          />
        </div>
      </div>
    </section>

    <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["external-tools"])}>
      <!-- Part of the external-tools entry (it has no catalog row of
           its own), so it follows that entry's visibility. -->
      <div hidden={!shown("external-tools")}>
        <AgentIntegrationPanel
          repoPath={active && activeSubTab === "integrations"
            ? $repoStore.currentPath
            : null}
        />
      </div>
    </section>

    <SettingsDisclosure
      id="agents-advanced"
      title="Advanced · Custom launchers & MCP plugin"
      count={2}
      forceOpen={expandedDisclosures.has("agents-advanced")}
      hidden={!any(["custom-launchers", "mcp-plugin"])}
      testid="disclosure-agents-advanced"
    >
      <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["custom-launchers"])}>
        <div data-setting="custom-launchers" hidden={!shown("custom-launchers")}>
          <CustomLaunchersEditor active={active && activeSubTab === "integrations"} />
        </div>
      </section>

      <section class="gp-card p-4 flex flex-col gap-3" hidden={!any(["mcp-plugin"])}>
        <h3 class="gp-label">MCP plugin</h3>
        <div data-setting="mcp-plugin" hidden={!shown("mcp-plugin")}>
          <p class="text-textMuted text-micro mb-2">
            Claude Code, Codex, Cursor, Antigravity, and OpenCode connect through the unified
            Waylode plugin package, which ships a manifest for each. The default copy below
            includes <code class="font-mono">.codex-plugin/plugin.json</code> +
            <code class="font-mono">.mcp.json</code> plus host configs; all of them speak
            MCP 2026-07-28. The Insights discovery surface is read-only by default (mutating
            tools require explicit invocation).
          </p>
          {#if mcpError}
            <div class="flex items-start gap-1.5 text-warn text-micro mb-2">
              <AlertTriangle size={12} class="shrink-0 mt-px" />
              <span>{mcpError}</span>
            </div>
          {:else if !mcpInfo}
            <p class="text-textMuted text-micro mb-2" data-testid="mcp-info-pending">Reading plugin info…</p>
          {:else}
            <div class="space-y-1.5 rounded-xl border border-edge bg-surfaceHover/40 p-2.5">
              <div class="flex items-start gap-2">
                <Plug size={13} class="text-accent shrink-0 mt-0.5" />
                <div class="min-w-0">
                  <div class="text-textPrimary text-meta font-medium">
                    {mcpInfo.server_name} · MCP {mcpInfo.protocol_version}
                  </div>
                  <div class="text-textMuted text-micro font-mono break-all">
                    {#if mcpInfo.binary_found}
                      {mcpInfo.binary_path}
                    {:else}
                      {mcpInfo.binary_error}
                    {/if}
                  </div>
                  <div class="text-textMuted text-micro font-mono break-all" data-testid="hook-binary-status">
                    waylode-hook:
                    {#if mcpInfo.hook_found}
                      {mcpInfo.hook_path}
                    {:else}
                      not reachable. {mcpInfo.hook_error}
                    {/if}
                  </div>
                  {#if !mcpInfo.binary_on_path || !mcpInfo.hook_on_path}
                    <div class="text-warn text-micro mt-1" data-testid="path-status">
                      {#if !mcpInfo.binary_on_path && !mcpInfo.hook_on_path}
                        <code class="font-mono">waylode-mcp</code> and <code class="font-mono">waylode-hook</code> are not on PATH, so the plugin's own manifests cannot start them.
                      {:else if !mcpInfo.binary_on_path}
                        <code class="font-mono">waylode-mcp</code> is not on PATH, so the plugin's own manifest cannot start it.
                      {:else}
                        <code class="font-mono">waylode-hook</code> is not on PATH, so the plugin's own hooks cannot start it and the collision guard and command gate are off.
                      {/if}
                      Copy the manifests below instead: they name the binaries by absolute path.
                    </div>
                  {/if}
                  <div class="text-textMuted text-micro mt-1">
                    {#if mcpInfo.plugin_found}
                      Plugin: {mcpInfo.plugin_path}
                      {#if mcpInfo.plugin_error.trim()}
                        <span class="text-warn break-all" data-testid="plugin-error">{mcpInfo.plugin_error.trim()}</span>
                      {/if}
                    {:else}
                      {mcpInfo.plugin_error}
                    {/if}
                  </div>
                </div>
              </div>
              <div class="flex flex-wrap gap-1.5 pt-1">
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-size="sm"
                  disabled={!mcpInfo.plugin_manifest_json}
                  onclick={() => void copyMcp("plugin", mcpInfo?.plugin_manifest_json ?? "")}
                >
                  {#if mcpCopied === "plugin"}<Check size={10} />{:else}<Copy size={10} />{/if}
                  .codex-plugin/plugin.json
                </button>
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-size="sm"
                  disabled={!mcpInfo.mcp_config_json}
                  onclick={() => void copyMcp("mcp", mcpInfo?.mcp_config_json ?? "")}
                >
                  {#if mcpCopied === "mcp"}<Check size={10} />{:else}<Copy size={10} />{/if}
                  .mcp.json
                </button>
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-size="sm"
                  disabled={!mcpInfo.hooks_config_json}
                  onclick={() => void copyMcp("hooks", mcpInfo?.hooks_config_json ?? "")}
                >
                  {#if mcpCopied === "hooks"}<Check size={10} />{:else}<Copy size={10} />{/if}
                  hooks.json
                </button>
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-size="sm"
                  disabled={!mcpInfo.binary_found}
                  onclick={() => void copyMcp("cursor", buildHostMcpConfig("cursor", mcpInfo?.binary_path ?? ""))}
                >
                  {#if mcpCopied === "cursor"}<Check size={10} />{:else}<Copy size={10} />{/if}
                  Cursor mcp.json
                </button>
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-size="sm"
                  disabled={!mcpInfo.binary_found}
                  onclick={() => void copyMcp("antigravity", buildHostMcpConfig("antigravity", mcpInfo?.binary_path ?? ""))}
                >
                  {#if mcpCopied === "antigravity"}<Check size={10} />{:else}<Copy size={10} />{/if}
                  Antigravity MCP config
                </button>
                <button
                  type="button"
                  class="gp-btn inline-flex items-center gap-1"
                  data-size="sm"
                  disabled={!mcpInfo.binary_found}
                  onclick={() => void copyMcp("opencode", buildHostMcpConfig("opencode", mcpInfo?.binary_path ?? ""))}
                >
                  {#if mcpCopied === "opencode"}<Check size={10} />{:else}<Copy size={10} />{/if}
                  OpenCode opencode.json
                </button>
              </div>
              {#if mcpInfo.hooks_config_json}
                <p class="text-micro text-textMuted" data-testid="hooks-version-floor">
                  On Windows the copied safety hooks block a call when waylode-hook cannot start only on Claude Code 2.1.295 or later; older versions let it through.
                </p>
              {/if}
              {#if mcpInfo.tools.length > 0}
                <details class="pt-1">
                  <summary class="cursor-pointer text-micro text-textMuted">
                    {mcpInfo.tools.length} tools (start with {FIRST_AGENT_TOOL})
                  </summary>
                  <ul class="mt-1 space-y-0.5 max-h-32 overflow-y-auto">
                    {#each mcpInfo.tools as tool, i (`${tool.name}#${i}`)}
                      <li class="font-mono text-micro text-textPrimary">
                        {tool.name}
                        <span class="text-textMuted font-sans"> — {tool.title}</span>
                      </li>
                    {/each}
                  </ul>
                </details>
              {/if}
            </div>
          {/if}
          <div class="pt-3">
            <AgentConnectPanel active={active && activeSubTab === "integrations"} />
          </div>
        </div>
      </section>
    </SettingsDisclosure>
  </div>
</div>
