import { invoke } from "../ipc/invoke";

export type RuleOwnership = "missing" | "not_ours" | "devmap_managed" | "mixed";

export interface RepoRuleFile {
  rel_path: string;
  label: string;
  category: string;
  exists: boolean;
  content: string;
  ownership: RuleOwnership;
  bytes: number;
}

export interface RepoRulesSnapshot {
  repo_path: string;
  trusted: boolean;
  trust_scope: string;
  files: RepoRuleFile[];
}

export type McpHost = "repo" | "claude" | "cursor" | "codex" | "antigravity";
export type McpScope = "repository" | "home";

export interface ManagedMcpServer {
  id: string;
  name: string;
  host: McpHost;
  scope: McpScope;
  config_path: string;
  command: string;
  args: string[];
  env: Record<string, string>;
  enabled: boolean;
  read_only: boolean;
}

export interface McpInventory {
  repo_path: string | null;
  repo_trusted: boolean;
  servers: ManagedMcpServer[];
  warnings: string[];
}

export type McpServerMutation =
  | {
      kind: "upsert";
      host: McpHost;
      name: string;
      command: string;
      args: string[];
      env: Record<string, string>;
      enabled: boolean;
      previous_name?: string | null;
    }
  | {
      kind: "set_enabled";
      host: McpHost;
      name: string;
      enabled: boolean;
    }
  | {
      kind: "remove";
      host: McpHost;
      name: string;
    };

export interface McpPlannedChange {
  scope: McpScope;
  host: McpHost;
  path: string;
  action: string;
  summary: string;
  before_snippet: string;
  after_snippet: string;
}

export interface McpWritePlan {
  repo_changes: McpPlannedChange[];
  home_changes: McpPlannedChange[];
  requires_trust: boolean;
  repo_trusted: boolean;
}

export interface BundledSkill {
  id: string;
  plugin_slug: string;
  antigravity_slug: string;
  title: string;
  description: string;
  content: string;
}

export interface CustomPromptArg {
  name: string;
  description: string;
  required: boolean;
}

export interface PromptOverride {
  title?: string | null;
  description?: string | null;
  instructions?: string | null;
  facets?: string[] | null;
}

export interface CustomPromptDef {
  name: string;
  title: string;
  description: string;
  instructions: string;
  arguments: CustomPromptArg[];
  facets: string[];
}

export interface BuiltinPromptInfo {
  name: string;
  title: string;
  description: string;
  default_instructions: string;
  arguments: CustomPromptArg[];
  facets: string[];
}

export interface SkillsAndPromptsSnapshot {
  config_path: string | null;
  skills: BundledSkill[];
  builtin_prompts: BuiltinPromptInfo[];
  overrides: Record<string, PromptOverride>;
  custom_prompts: CustomPromptDef[];
  available_facets: string[];
}

export async function listRepoRules(repoPath: string): Promise<RepoRulesSnapshot> {
  return invoke<RepoRulesSnapshot>("cmd_agents_configure_rules_list", { repoPath });
}

export async function saveRepoRule(
  repoPath: string,
  relPath: string,
  content: string,
): Promise<RepoRuleFile> {
  return invoke<RepoRuleFile>("cmd_agents_configure_rule_save", {
    repoPath,
    relPath,
    content,
  });
}

export async function getMcpInventory(repoPath: string | null): Promise<McpInventory> {
  return invoke<McpInventory>("cmd_agents_configure_mcp_inventory", {
    repoPath: repoPath || null,
  });
}

export async function previewMcpMutation(
  repoPath: string | null,
  mutation: McpServerMutation,
): Promise<McpWritePlan> {
  return invoke<McpWritePlan>("cmd_agents_configure_mcp_preview", {
    repoPath: repoPath || null,
    mutation,
  });
}

export async function applyMcpMutation(
  repoPath: string | null,
  mutation: McpServerMutation,
): Promise<McpInventory> {
  return invoke<McpInventory>("cmd_agents_configure_mcp_apply", {
    repoPath: repoPath || null,
    mutation,
  });
}

export async function listSkillsAndPrompts(): Promise<SkillsAndPromptsSnapshot> {
  return invoke<SkillsAndPromptsSnapshot>("cmd_agents_configure_skills_prompts_list", {});
}

export async function savePromptOverride(
  name: string,
  overrideDef: PromptOverride,
): Promise<SkillsAndPromptsSnapshot> {
  return invoke<SkillsAndPromptsSnapshot>("cmd_agents_configure_prompt_override_save", {
    name,
    overrideDef,
  });
}

export async function resetPromptOverride(name: string): Promise<SkillsAndPromptsSnapshot> {
  return invoke<SkillsAndPromptsSnapshot>("cmd_agents_configure_prompt_override_reset", {
    name,
  });
}

export async function saveCustomPrompt(
  prompt: CustomPromptDef,
): Promise<SkillsAndPromptsSnapshot> {
  return invoke<SkillsAndPromptsSnapshot>("cmd_agents_configure_custom_prompt_save", {
    prompt,
  });
}

export async function deleteCustomPrompt(name: string): Promise<SkillsAndPromptsSnapshot> {
  return invoke<SkillsAndPromptsSnapshot>("cmd_agents_configure_custom_prompt_delete", {
    name,
  });
}
