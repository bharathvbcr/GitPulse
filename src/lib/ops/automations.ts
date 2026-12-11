/**
 * Local declarative automation rule sets (`hooks/ops/automations.rs`).
 * Mirrors `LoadedRuleSet`, `RuleScope`, `AutomationRule`, `AutomationTrigger`, `AutomationAction`.
 */
import { invoke } from "../ipc/invoke";

export type RuleScope = "repository" | "user";

export type AutomationTrigger =
  | { kind: "ci_red"; workflow?: string | null; branch?: string | null }
  | { kind: "pr_comment"; author_allowlist?: string[]; mention_prefix?: string | null }
  | { kind: "schedule_cron"; expression: string }
  | { kind: "collision_detected"; path_prefix?: string | null };

export interface AutomationAction {
  argv: string[];
  working_dir?: string | null;
}

export interface AutomationRule {
  id: string;
  name: string;
  enabled: boolean;
  trigger: AutomationTrigger;
  action: AutomationAction;
}

export interface LoadedRuleSet {
  scope: RuleScope;
  source_path: string;
  raw_sha256: string;
  rules: AutomationRule[];
}

export function listAutomations(repoPath: string): Promise<LoadedRuleSet[]> {
  return invoke<LoadedRuleSet[]>("cmd_automations_list", { repoPath });
}
