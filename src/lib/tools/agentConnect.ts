/**
 * Connect an installed agent (Claude Code, Codex, Antigravity, Cursor) to Waylode's MCP server.
 *
 * The backend builds a plan with no side effects and applies it only after the
 * user confirmed the one shown. This module is the IPC seam, the wording of
 * that consent, and the self-contained prompt a user can paste into their own
 * agent instead of clicking Connect.
 */
import { invoke } from "../ipc/invoke";
import { buildDevcouncilInstallCommand } from "./devcouncilInstall";

export type ConnectActionKind = "link" | "register" | "plugin_install" | "resolve_conflict";
export type ConnectActionState = "todo" | "done" | "blocked";

export interface ConnectAction {
  id: string;
  kind: ConnectActionKind;
  agent: string | null;
  title: string;
  /** The path touched, or the command line that would run. */
  target: string;
  state: ConnectActionState;
  detail: string;
  /**
   * Lines the user can run themselves for what Connect leaves alone: switch a
   * registration or a link, remove an older copy. Connect never runs them.
   */
  commands: string[];
}

export interface PathStatus {
  local_bin_on_path: boolean;
  probed: boolean;
  shell: string;
  profile_path: string;
  export_line: string;
  cargo_bin_shadows: boolean;
  cargo_shadow_warning: string | null;
  summary: string;
}

export interface AgentCommand {
  agent: string;
  label: string;
  /** The agent's own CLI line that registers the server. */
  add: string;
  /** The agent's own CLI line that lists registrations. */
  verify: string;
}

export type HostGuardStatus = "hook_gated" | "canary_gated" | "ungated";

export interface HostGuardCoverage {
  agent: string;
  label: string;
  status: HostGuardStatus;
  badge: string;
  gating_label: string;
  gated: boolean;
  reason: string;
}

export interface ConnectPlan {
  available: boolean;
  reason: string;
  mcp_path: string;
  hook_path: string;
  path_status?: PathStatus;
  agents_found: string[];
  agent_commands: AgentCommand[];
  actions: ConnectAction[];
  host_guards: HostGuardCoverage[];
}

export interface ConnectResult {
  id: string;
  ok: boolean;
  message: string;
}

export interface ConnectOutcome {
  results: ConnectResult[];
  plan: ConnectPlan;
}

export function getAgentConnectPlan(claudeMcpOnly = false): Promise<ConnectPlan> {
  return claudeMcpOnly
    ? invoke<ConnectPlan>("cmd_agent_connect_plan", { claudeMcpOnly: true })
    : invoke<ConnectPlan>("cmd_agent_connect_plan");
}

export function applyAgentConnect(claudeMcpOnly = false): Promise<ConnectOutcome> {
  return claudeMcpOnly
    ? invoke<ConnectOutcome>("cmd_agent_connect_apply", { claudeMcpOnly: true })
    : invoke<ConnectOutcome>("cmd_agent_connect_apply");
}

export function resolveAgentConnectConflict(agent: string): Promise<ConnectOutcome> {
  return invoke<ConnectOutcome>("cmd_agent_connect_resolve_conflict", { agent });
}

/** Applying is only offered when something would change. */
export function canConnect(plan: ConnectPlan): boolean {
  return plan.available && plan.actions.some((a) => a.state === "todo");
}

/** Count of pending changes Connect would apply. */
export function pendingChangeCount(plan: ConnectPlan): number {
  return plan.actions.filter((a) => a.state === "todo").length;
}

/** The one-line state under the card title. */
export function connectSummary(plan: ConnectPlan): string {
  if (!plan.available) return plan.reason || "Waylode's agent binaries were not found.";
  const todo = pendingChangeCount(plan);
  if (todo > 0) return `${todo} change${todo === 1 ? "" : "s"} to make. Nothing is written until you confirm.`;
  const blocked = plan.actions.filter((a) => a.state === "blocked").length;
  if (blocked > 0) return "Nothing to change; some items were left alone (see below).";
  return "Connected. Nothing to change.";
}

/** The confirmation text: every action with its path or command. */
export function connectConfirmText(plan: ConnectPlan, windows = false): string {
  const lines = ["Waylode will make these changes:", ""];
  for (const action of plan.actions.filter((a) => a.state === "todo")) {
    lines.push(`- ${action.title}`, `  ${action.target}`);
  }
  lines.push(
    "",
    windows
      ? "Binaries are placed in %USERPROFILE%\\.local\\bin; agents are configured through their own CLI, plugin installer, or host config. Nothing else is touched."
      : "Links go in ~/.local/bin; agents are configured through their own CLI, plugin installer, or host config. Nothing else is touched.",
  );
  return lines.join("\n");
}

/** Confirmation text for resolving a duplicate plugin + direct MCP server conflict. */
export function resolveConflictConfirmText(action: ConnectAction): string {
  const cmd = action.commands[0] ?? action.target;
  return [
    "Waylode will remove the duplicate direct MCP server registration so only the active plugin provides waylode:",
    "",
    `- ${action.title}`,
    `  ${cmd}`,
    "",
    "Your plugin registration stays intact. Waylode will rescan immediately afterwards.",
  ].join("\n");
}

/**
 * Claude Code's plugin commands for Waylode's marketplace
 * (`.claude-plugin/marketplace.json` at the public repository's root, plugin
 * `waylode`). Syntax from `claude plugin marketplace add --help` and
 * `claude plugin install --help`: `<source>` and `<plugin>@<marketplace>`.
 */
export const CLAUDE_PLUGIN_MARKETPLACE_ADD = "claude plugin marketplace add bharathvbcr/GitPulse";
export const CLAUDE_PLUGIN_INSTALL = "claude plugin install waylode@waylode";

function sh(text: string): string {
  return `'${text.replace(/'/g, `'\\''`)}'`;
}

function ps(text: string): string {
  return `'${text.replace(/'/g, "''")}'`;
}

/**
 * A prompt the user pastes into their own agent. Self-contained: absolute
 * bundled paths, what to register, how to verify. DevMap's install command is
 * the one the setup wizard already builds; Manvi has no command of its own
 * here, so the prompt points at the wizard rather than inventing one.
 */
export function buildSetupPrompt(plan: ConnectPlan, windows = false): string {
  if (!plan.available || !plan.mcp_path) {
    return [
      "Help me connect Waylode to my coding agents.",
      "",
      "Waylode couldn't find its bundled waylode-mcp binary on this machine, so there is nothing to register yet.",
      "Do not install anything from a source checkout. Tell me to reinstall Waylode from its release download and try again.",
    ].join("\n");
  }
  const lines: string[] = [
    windows
      ? "Help me connect Waylode's MCP server to my coding agents. Waylode is installed as a Windows desktop app; its helper binaries are inside the install folder and are not on PATH."
      : "Help me connect Waylode's MCP server to my coding agents. Waylode is installed as a desktop app; its helper binaries are inside the app bundle and are not on PATH.",
    "",
    "Bundled binaries (absolute paths):",
    `- ${windows ? "waylode-mcp.exe" : "waylode-mcp"}: ${plan.mcp_path}`,
  ];
  if (plan.hook_path) {
    lines.push(`- ${windows ? "waylode-hook.exe" : "waylode-hook"}: ${plan.hook_path}`);
  }
  if (windows) {
    lines.push(
      "",
      "Steps (PowerShell). Run each one, never overwrite an existing file, and stop and tell me if something already exists with different contents:",
      "1. Make the binaries reachable by name in %USERPROFILE%\\.local\\bin. Only if the destination does not already exist:",
      '   New-Item -ItemType Directory -Force -Path "$env:USERPROFILE\\.local\\bin" | Out-Null',
      `   Copy-Item -LiteralPath ${ps(plan.mcp_path)} -Destination "$env:USERPROFILE\\.local\\bin\\waylode-mcp.exe"`,
    );
    if (plan.hook_path) {
      lines.push(
        `   Copy-Item -LiteralPath ${ps(plan.hook_path)} -Destination "$env:USERPROFILE\\.local\\bin\\waylode-hook.exe"`,
      );
    }
    lines.push(
      "2. Register the server with each agent host I have installed (Claude Code, Codex, Antigravity, Cursor, OpenCode, Grok), using the host's own command when available (do not overwrite existing configs). Check first, and register only what is missing:",
      "   - Claude Code (plugin-first): run `claude plugin list --json`. If an enabled plugin lists a waylode (or legacy gitpulse) server under mcpServers (Waylode's plugin), skip Claude Code: the plugin already provides the server, and a second registration would duplicate every tool. Otherwise prefer installing the Waylode plugin first (`claude plugin marketplace add bharathvbcr/GitPulse` then `claude plugin install waylode@waylode`); fall back to bare `claude mcp add` only if I ask for MCP-only mode or marketplace install fails.",
      "   - Antigravity: run `agy plugin list --json` (or check `%USERPROFILE%\\.gemini\\config\\plugins\\waylode\\plugin.json` and `mcp_config.json` in `%USERPROFILE%\\.gemini\\config`). When Waylode syncs its Antigravity plugin bundle (managed via Settings > Agents > Connect your agent), it already provides `waylode` + A2A hooks.",
      "   - Cursor: check `%USERPROFILE%\\.cursor\\plugins\\local\\waylode\\.cursor-plugin\\plugin.json` or `%USERPROFILE%\\.cursor\\mcp.json` for a `waylode` entry.",
      "   - OpenCode: configure using the OpenCode code map integration command listed below.",
      "   - Grok: terminal launcher only (no MCP registration required yet).",
      "   - Run `<agent> mcp get waylode` (or `agy mcp list`; also check `gitpulse` for an older registration). If waylode is already registered with a different command (for example an older `cargo install` copy in %USERPROFILE%\\.cargo\\bin), stop and ask me before replacing it. To replace it: `claude mcp remove waylode -s <the scope it shows>` or `codex mcp remove waylode`, then the line below.",
    );
  } else {
    lines.push(
      "",
      "Steps. Run each one, never overwrite an existing file or link, and stop and tell me if something already exists with different contents:",
      "1. Make the binaries reachable by name. Only if the destination does not already exist:",
      "   mkdir -p ~/.local/bin",
      `   ln -s ${sh(plan.mcp_path)} ~/.local/bin/waylode-mcp`,
    );
    if (plan.hook_path) lines.push(`   ln -s ${sh(plan.hook_path)} ~/.local/bin/waylode-hook`);
    lines.push(
      "2. Register the server with each agent host I have installed (Claude Code, Codex, Antigravity, Cursor, OpenCode, Grok), using the host's own command when available (do not overwrite existing configs). Check first, and register only what is missing:",
      "   - Claude Code (plugin-first): run `claude plugin list --json`. If an enabled plugin lists a waylode (or legacy gitpulse) server under mcpServers (Waylode's plugin), skip Claude Code: the plugin already provides the server, and a second registration would duplicate every tool. Otherwise prefer installing the Waylode plugin first (`claude plugin marketplace add bharathvbcr/GitPulse` then `claude plugin install waylode@waylode`); fall back to bare `claude mcp add` only if I ask for MCP-only mode or marketplace install fails.",
      "   - Antigravity: run `agy plugin list --json` (or check `~/.gemini/config/plugins/waylode/plugin.json` and `~/.gemini/config/mcp_config.json`). When Waylode syncs its Antigravity plugin bundle (managed via Settings > Agents > Connect your agent), it already provides `waylode` + A2A hooks.",
      "   - Cursor: check `~/.cursor/plugins/local/waylode/.cursor-plugin/plugin.json` or `~/.cursor/mcp.json` for a `waylode` entry.",
      "   - OpenCode: configure using the OpenCode code map integration command listed below.",
      "   - Grok: terminal launcher only (no MCP registration required yet).",
      "   - Run `<agent> mcp get waylode` (or `agy mcp list`; also check `gitpulse` for an older registration). If waylode is already registered with a different command (for example an older `cargo install` copy in ~/.cargo/bin), stop and ask me before replacing it. To replace it: `claude mcp remove waylode -s <the scope it shows>` or `codex mcp remove waylode`, then the line below.",
    );
  }
  for (const command of plan.agent_commands) {
    lines.push(`   ${command.label}: ${command.add}`);
  }
  lines.push("3. Verify it is registered:");
  for (const command of plan.agent_commands) {
    lines.push(`   ${command.label}: ${command.verify}`);
  }
  lines.push("   The server is named waylode. Tell me which agents you registered it with, and which you skipped and why.");
  if (windows) {
    lines.push(
      "4. Check that $env:USERPROFILE\\.local\\bin is on my PowerShell PATH ($env:PATH -split ';'). The registration above uses the full path, so the MCP server works either way, but Waylode's Claude Code and Antigravity plugins and hooks call waylode-mcp.exe and waylode-hook.exe by name. If it is missing, tell me how to add it to my User PATH; do not edit my profile or environment variables yourself.",
      "5. Check for older copies: if $env:USERPROFILE\\.cargo\\bin\\waylode-mcp.exe or $env:USERPROFILE\\.cargo\\bin\\waylode-hook.exe (or legacy gitpulse-mcp.exe / gitpulse-hook.exe) exists, it is from an earlier source install and may come before $env:USERPROFILE\\.local\\bin on PATH. Tell me; `cargo uninstall waylode` (or `cargo uninstall gitpulse` for legacy builds) removes them, but ask me first (I may build Waylode from source on purpose).",
    );
  } else {
    const pathLine = plan.path_status
      ? plan.path_status.local_bin_on_path
        ? `4. Live shell check: ~/.local/bin is on my ${plan.path_status.shell} PATH. Check that ~/.local/bin is on my shell's PATH (echo $PATH) if anything fails; do not edit my profile yourself.`
        : `4. Live shell check: ~/.local/bin is not on my ${plan.path_status.shell} PATH (profile: ${plan.path_status.profile_path}, suggested line: \`${plan.path_status.export_line}\`). Check that ~/.local/bin is on my shell's PATH (echo $PATH). The registration above uses the full path, so the MCP server works either way, but Waylode's Claude Code and Antigravity plugins and hooks call waylode-mcp and waylode-hook by name. Tell me which shell profile line would add it; do not edit my profile yourself.`
      : "4. Check that ~/.local/bin is on my shell's PATH (echo $PATH). The registration above uses the full path, so the MCP server works either way, but Waylode's Claude Code and Antigravity plugins and hooks call waylode-mcp and waylode-hook by name. If it is missing, tell me which shell profile line would add it; do not edit my profile yourself.";
    lines.push(
      pathLine,
      plan.path_status?.cargo_bin_shadows && plan.path_status.cargo_shadow_warning
        ? `5. Shadow warning detected: ${plan.path_status.cargo_shadow_warning} Check for older copies in ~/.cargo/bin/waylode-mcp or ~/.cargo/bin/waylode-hook (or legacy gitpulse-mcp / gitpulse-hook); \`cargo uninstall waylode\` (or \`cargo uninstall gitpulse\` for legacy builds) removes them, but ask me first (I may build Waylode from source on purpose).`
        : "5. Check for older copies: if ~/.cargo/bin/waylode-mcp or ~/.cargo/bin/waylode-hook (or legacy gitpulse-mcp / gitpulse-hook) exists, it is from an earlier source install and may come before ~/.local/bin on PATH. Tell me; `cargo uninstall waylode` (or `cargo uninstall gitpulse` for legacy builds) removes them, but ask me first (I may build Waylode from source on purpose).",
    );
  }

  lines.push(
    "",
    "Optional, only if I say yes: Waylode's Claude Code plugin adds its hooks (collision guard, command gate) and skills, and provides the waylode server itself. Install it with Claude Code's own plugin commands:",
    `   ${CLAUDE_PLUGIN_MARKETPLACE_ADD}`,
    `   ${CLAUDE_PLUGIN_INSTALL}`,
    "   If you registered waylode with Claude Code in step 2, remove that registration afterwards (`claude mcp remove waylode -s user`) so there is one server, not two.",
  );
  const devmap = buildDevcouncilInstallCommand({ preset: "devmap", sourceCheckout: null, windows });
  if (devmap.runnable && devmap.command) {
    lines.push(
      "Optional, only if I say yes: install DevCouncil's code map, which Waylode's Map, Health, Suspects and impact views use. It needs a Rust toolchain (cargo):",
      `   ${devmap.command}`,
    );
  }
  lines.push(
    "Optional, only if I say yes: Manvi (policy checks before commits, pushes and other Git actions) is set up from Waylode itself: Settings > Agents > Manvi policy > Set up Manvi. Building it needs a Go toolchain.",
  );
  return lines.join("\n");
}
