import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { ImportedMcpEntry } from "./platformOps";

export interface TurnCheckpointSettings {
  enabled: boolean;
}

export interface McpFamilySettings {
  devmap: boolean;
  tasks: boolean;
  terminal: boolean;
  worktrees: boolean;
  insights: boolean;
  browser: boolean;
  awake: boolean;
}

export const DEFAULT_MCP_FAMILY_SETTINGS: McpFamilySettings = {
  devmap: true,
  tasks: true,
  terminal: true,
  worktrees: true,
  insights: true,
  browser: true,
  awake: false,
};

export interface McpFamilyDescriptor {
  readonly key: keyof McpFamilySettings;
  readonly label: string;
  readonly description: string;
  readonly defaultOn: boolean;
}

export const MCP_FAMILIES: readonly McpFamilyDescriptor[] = [
  {
    key: "devmap",
    label: "DevMap",
    description: "Code map search, impact analysis, callers, and symbol navigation.",
    defaultOn: true,
  },
  {
    key: "tasks",
    label: "Tasks",
    description: "Task board inspection, task binding, and worktree progress tools.",
    defaultOn: true,
  },
  {
    key: "terminal",
    label: "Terminal",
    description: "Terminal session listing, transcripts, and child session orchestration.",
    defaultOn: true,
  },
  {
    key: "worktrees",
    label: "Worktrees",
    description: "Worktree discovery, turn checkpoints, and stack inspection.",
    defaultOn: true,
  },
  {
    key: "insights",
    label: "Insights",
    description: "Live repository insights, collision risk, active changes, and ledger events.",
    defaultOn: true,
  },
  {
    key: "browser",
    label: "Browser",
    description: "Embedded browser inspection and snapshot tools.",
    defaultOn: true,
  },
  {
    key: "awake",
    label: "Keep Awake",
    description:
      "Off by default. Allows MCP clients to hold the host awake via the Keep Awake tool (up to 24 hours).",
    defaultOn: false,
  },
];

export interface AgentRuleFile {
  rel_path: string;
  exists: boolean;
  content: string;
  size_bytes: number;
}

export interface McpServerEntry {
  name: string;
  command: string;
  args: string[];
  env: Record<string, string>;
}

export interface McpServersConfig {
  path: string;
  exists: boolean;
  servers: McpServerEntry[];
}

export interface PromptArgument {
  name: string;
  description: string;
  required: boolean;
}

export interface BuiltinMcpPrompt {
  name: string;
  title: string;
  description: string;
  arguments: PromptArgument[];
  facets: string[];
}

export interface UserMcpPrompt {
  name: string;
  title: string;
  description: string;
  template: string;
  arguments: PromptArgument[];
}

export interface McpPromptsView {
  builtins: BuiltinMcpPrompt[];
  custom: UserMcpPrompt[];
}

export interface DiffLine {
  kind: "context" | "add" | "remove";
  text: string;
}

/** Bumped whenever `.mcp.json` is written (e.g. from WorkspaceImportModal) so the MCP tab refreshes. */
export const mcpServersRevision = writable(0);

export function notifyMcpServersChanged() {
  mcpServersRevision.update((n) => n + 1);
}

export function getTurnCheckpointSettings(): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings");
}

export function saveTurnCheckpointSettings(
  settings: TurnCheckpointSettings,
): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings_save", { settings });
}

export function getMcpFamilySettings(): Promise<McpFamilySettings> {
  return invoke<McpFamilySettings>("cmd_mcp_family_settings");
}

export function saveMcpFamilySettings(
  settings: McpFamilySettings,
): Promise<McpFamilySettings> {
  return invoke<McpFamilySettings>("cmd_mcp_family_settings_save", { settings });
}

export function listAgentRules(repoPath: string): Promise<AgentRuleFile[]> {
  return invoke<AgentRuleFile[]>("cmd_agent_rules_list", { repoPath });
}

export function saveAgentRule(
  repoPath: string,
  relPath: string,
  content: string,
): Promise<AgentRuleFile> {
  return invoke<AgentRuleFile>("cmd_agent_rules_save", { repoPath, relPath, content });
}

export function listMcpServers(repoPath: string): Promise<McpServersConfig> {
  return invoke<McpServersConfig>("cmd_mcp_servers_list", { repoPath });
}

export function saveMcpServers(
  repoPath: string,
  servers: McpServerEntry[],
): Promise<McpServersConfig> {
  return invoke<McpServersConfig>("cmd_mcp_servers_save", { repoPath, servers });
}

export function listMcpPrompts(): Promise<McpPromptsView> {
  return invoke<McpPromptsView>("cmd_mcp_prompts_list");
}

export function saveMcpPrompts(prompts: UserMcpPrompt[]): Promise<McpPromptsView> {
  return invoke<McpPromptsView>("cmd_mcp_prompts_save", { prompts });
}

const RULE_MDC_RE = /^\.cursor\/rules\/[A-Za-z0-9._-]+\.mdc$/;

export function validateRuleRelPath(relPath: string): string | null {
  const normalized = relPath.trim().replace(/\\/g, "/");
  if (normalized === "CLAUDE.md" || normalized === "AGENTS.md") return null;
  if (RULE_MDC_RE.test(normalized) && !normalized.includes("..") && normalized !== ".cursor/rules/.mdc") {
    return null;
  }
  return "Rule path must be CLAUDE.md, AGENTS.md, or .cursor/rules/<name>.mdc.";
}

/**
 * Computes a clean line-by-line diff between two text buffers using LCS.
 * Falls back to full remove/add if buffers are very large (> 400 lines each)
 * to keep UI diff preview instant.
 */
export function computeLineDiff(original: string, draft: string): DiffLine[] {
  if (original === draft) return [];
  const a = original === "" ? [] : original.split("\n");
  const b = draft === "" ? [] : draft.split("\n");
  if (a.length * b.length > 160_000) {
    return [
      ...a.map((text): DiffLine => ({ kind: "remove", text })),
      ...b.map((text): DiffLine => ({ kind: "add", text })),
    ];
  }
  const rows = a.length + 1;
  const cols = b.length + 1;
  const dp = new Int32Array(rows * cols);
  for (let i = a.length - 1; i >= 0; i--) {
    for (let j = b.length - 1; j >= 0; j--) {
      if (a[i] === b[j]) {
        dp[i * cols + j] = dp[(i + 1) * cols + (j + 1)] + 1;
      } else {
        const down = dp[(i + 1) * cols + j];
        const right = dp[i * cols + (j + 1)];
        dp[i * cols + j] = down >= right ? down : right;
      }
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length && j < b.length) {
    if (a[i] === b[j]) {
      out.push({ kind: "context", text: a[i] });
      i++;
      j++;
    } else if (dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)]) {
      out.push({ kind: "remove", text: a[i] });
      i++;
    } else {
      out.push({ kind: "add", text: b[j] });
      j++;
    }
  }
  while (i < a.length) {
    out.push({ kind: "remove", text: a[i++] });
  }
  while (j < b.length) {
    out.push({ kind: "add", text: b[j++] });
  }
  return out;
}

export function mergeImportedMcpServer(
  existing: readonly McpServerEntry[],
  imported: ImportedMcpEntry,
): McpServerEntry[] {
  const name = imported.name.trim();
  const next: McpServerEntry = {
    name,
    command: imported.command.trim(),
    args: [...imported.args],
    env: {},
  };
  const idx = existing.findIndex((s) => s.name === name);
  if (idx === -1) return [...existing, next].sort((a, b) => a.name.localeCompare(b.name));
  const copy = [...existing];
  copy[idx] = { ...next, env: { ...existing[idx].env } };
  return copy;
}

const PROMPT_SLUG_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$/;

export function validateUserPrompt(
  prompt: UserMcpPrompt,
  existingNames: readonly string[],
  builtinNames: readonly string[],
  editingName?: string | null,
): string | null {
  const name = prompt.name.trim();
  if (!PROMPT_SLUG_RE.test(name)) {
    return "Prompt name must be 1–64 ASCII letters, digits, '_', '-' or '.' starting with a letter or digit.";
  }
  const lower = name.toLowerCase();
  const builtinLower = new Set(builtinNames.map((n) => n.toLowerCase()));
  if (
    builtinLower.has(lower) ||
    (lower.startsWith("gitpulse_") && builtinLower.has(`waylode_${lower.slice("gitpulse_".length)}`))
  ) {
    return `Prompt name "${name}" conflicts with a built-in Waylode prompt.`;
  }
  const editingLower = editingName?.trim().toLowerCase() ?? null;
  if (
    existingNames.some((n) => n.toLowerCase() === lower && n.toLowerCase() !== editingLower)
  ) {
    return `A custom prompt named "${name}" already exists.`;
  }
  if (!prompt.template.trim()) {
    return "Prompt template cannot be empty.";
  }
  const seenArgs = new Set<string>();
  for (const arg of prompt.arguments) {
    const argName = arg.name.trim();
    if (!PROMPT_SLUG_RE.test(argName)) {
      return `Argument name "${argName}" must be 1–64 ASCII letters, digits, '_', '-' or '.'.`;
    }
    if (seenArgs.has(argName)) {
      return `Duplicate argument "${argName}".`;
    }
    seenArgs.add(argName);
  }
  return null;
}

export function parseEnvLines(text: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const rawLine of text.split("\n")) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const eq = line.indexOf("=");
    if (eq <= 0) continue;
    const key = line.slice(0, eq).trim();
    const val = line.slice(eq + 1).trim();
    if (key) out[key] = val;
  }
  return out;
}

export function formatEnvLines(env: Record<string, string>): string {
  return Object.entries(env)
    .sort(([a], [b]) => a.localeCompare(b))
    .map(([k, v]) => `${k}=${v}`)
    .join("\n");
}
