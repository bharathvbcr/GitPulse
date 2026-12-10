import { invoke } from "../ipc/invoke";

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

export interface McpFamilySummary {
  key: keyof McpFamilySettings;
  label: string;
  description: string;
  enabled: boolean;
  default_enabled: boolean;
  tool_count: number;
}

export interface McpFamiliesState {
  settings: McpFamilySettings;
  families: McpFamilySummary[];
}

export interface CustomPromptArgument {
  name: string;
  description: string;
  required: boolean;
}

export interface CustomPromptTemplate {
  name: string;
  title: string;
  description: string;
  arguments: CustomPromptArgument[];
  template: string;
}

export interface BuiltinPromptInfo {
  name: string;
  title: string;
  description: string;
  arguments: CustomPromptArgument[];
  facets: string[];
}

export interface PromptLibraryState {
  builtin: BuiltinPromptInfo[];
  custom: CustomPromptTemplate[];
}

export interface PromptLibrarySaveResult {
  custom: CustomPromptTemplate[];
  list_changed_emitted: boolean;
}

export type HostSyncStatus = "in_sync" | "drifted" | "missing" | "unreadable";

export interface HostSyncTarget {
  id: string;
  host: string;
  label: string;
  path: string;
  scope: string;
  exists: boolean;
  status: HostSyncStatus;
  detail: string;
  unified_diff: string;
  current_content: string;
  proposed_content: string;
  backups: string[];
}

export interface DiscoveredMcpServer {
  name: string;
  command: string;
  args: string[];
  source: string;
}

export interface HostSyncReport {
  canonical_binary: string;
  canonical_server_name: string;
  targets: HostSyncTarget[];
  discovered_mcps: DiscoveredMcpServer[];
  warnings: string[];
  drifted_count: number;
  in_sync_count: number;
}

export interface HostSyncApplyReceipt {
  id: string;
  path: string;
  applied: boolean;
  backup_path: string | null;
  message: string;
}

export interface HostSyncApplyResult {
  receipts: HostSyncApplyReceipt[];
  report: HostSyncReport;
}

export interface RuleFileEntry {
  rel_path: string;
  label: string;
  host_hint: string;
  exists: boolean;
  protected: boolean;
  devmap_managed: boolean;
  size_bytes: number;
  backups: string[];
}

export interface RuleFileContent {
  rel_path: string;
  exists: boolean;
  protected: boolean;
  devmap_managed: boolean;
  content: string;
  backups: string[];
}

export interface RuleFileSaveResult {
  rel_path: string;
  backup_path: string | null;
  unified_diff: string;
  backups: string[];
}

export function getTurnCheckpoints(): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoints_get");
}

export function saveTurnCheckpoints(enabled: boolean): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoints_save", { enabled });
}

export function getMcpFamilies(): Promise<McpFamiliesState> {
  return invoke<McpFamiliesState>("cmd_mcp_families_get");
}

export function saveMcpFamilies(settings: McpFamilySettings): Promise<McpFamiliesState> {
  return invoke<McpFamiliesState>("cmd_mcp_families_save", { settings });
}

export function listPromptLibrary(): Promise<PromptLibraryState> {
  return invoke<PromptLibraryState>("cmd_custom_prompts_list");
}

export function saveCustomPrompts(
  prompts: CustomPromptTemplate[],
): Promise<PromptLibrarySaveResult> {
  return invoke<PromptLibrarySaveResult>("cmd_custom_prompts_save", { prompts });
}

export function previewHostSync(repoPath?: string | null): Promise<HostSyncReport> {
  return invoke<HostSyncReport>("cmd_host_sync_preview", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
  });
}

export function applyHostSync(
  targets: string[],
  repoPath?: string | null,
): Promise<HostSyncApplyResult> {
  return invoke<HostSyncApplyResult>("cmd_host_sync_apply", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
    targets,
  });
}

export function rollbackHostSync(targetPath: string, backupPath: string): Promise<string> {
  return invoke<string>("cmd_host_sync_rollback", { targetPath, backupPath });
}

export function listRuleFiles(repoPath: string): Promise<RuleFileEntry[]> {
  return invoke<RuleFileEntry[]>("cmd_rule_files_list", { repoPath });
}

export function readRuleFile(repoPath: string, relPath: string): Promise<RuleFileContent> {
  return invoke<RuleFileContent>("cmd_rule_file_read", { repoPath, relPath });
}

export function saveRuleFile(
  repoPath: string,
  relPath: string,
  content: string,
): Promise<RuleFileSaveResult> {
  return invoke<RuleFileSaveResult>("cmd_rule_file_save", { repoPath, relPath, content });
}

export function rollbackRuleFile(
  repoPath: string,
  relPath: string,
  backupPath: string,
): Promise<RuleFileContent> {
  return invoke<RuleFileContent>("cmd_rule_file_rollback", { repoPath, relPath, backupPath });
}

/** Pure line-based unified diff generator for live client-side previews (rule files & prompt drafts). */
export function buildUnifiedDiff(label: string, before: string, after: string): string {
  if (before === after) return "";
  const oldLines = before === "" ? [] : before.split(/\r?\n/);
  const newLines = after === "" ? [] : after.split(/\r?\n/);
  const n = oldLines.length;
  const m = newLines.length;
  const dp: number[][] = Array.from({ length: n + 1 }, () => new Array<number>(m + 1).fill(0));
  for (let i = n - 1; i >= 0; i--) {
    for (let j = m - 1; j >= 0; j--) {
      dp[i][j] =
        oldLines[i] === newLines[j]
          ? dp[i + 1][j + 1] + 1
          : Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }
  const out: string[] = [`--- a/${label}`, `+++ b/${label}`, `@@ -1,${n} +1,${m} @@`];
  let i = 0;
  let j = 0;
  while (i < n && j < m) {
    if (oldLines[i] === newLines[j]) {
      out.push(` ${oldLines[i]}`);
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      out.push(`-${oldLines[i]}`);
      i++;
    } else {
      out.push(`+${newLines[j]}`);
      j++;
    }
  }
  while (i < n) out.push(`-${oldLines[i++]}`);
  while (j < m) out.push(`+${newLines[j++]}`);
  return out.join("\n");
}

/** Renders a user prompt template with sample argument values for live preview. */
export function renderPromptPreview(
  template: string,
  values: Record<string, string>,
): string {
  let rendered = template;
  for (const [key, val] of Object.entries(values)) {
    rendered = rendered.split(`{{${key}}}`).join(val || `<${key}>`);
  }
  return rendered;
}

const PROMPT_SLUG_RE = /^[a-z0-9][a-z0-9_-]{0,63}$/;

export function validateCustomPrompt(
  prompt: CustomPromptTemplate,
  builtinNames: readonly string[],
): string | null {
  const name = prompt.name.trim();
  if (!PROMPT_SLUG_RE.test(name)) {
    return "Prompt name must be 1–64 lowercase letters, digits, '_' or '-' starting with a letter or digit.";
  }
  if (builtinNames.includes(name)) {
    return `Prompt name "${name}" collides with a built-in Waylode prompt.`;
  }
  if (!prompt.title.trim()) {
    return "Prompt title is required.";
  }
  if (!prompt.template.trim()) {
    return "Prompt template body cannot be empty.";
  }
  const seen = new Set<string>();
  for (const arg of prompt.arguments) {
    const argName = arg.name.trim();
    if (!PROMPT_SLUG_RE.test(argName)) {
      return `Argument name "${argName}" must be a valid lowercase slug.`;
    }
    if (seen.has(argName)) {
      return `Duplicate argument "${argName}".`;
    }
    seen.add(argName);
  }
  return null;
}
