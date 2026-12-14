import { invoke } from "../ipc/invoke";

export interface CiAutoFixPlaybook {
  id: string;
  name: string;
  enabled: boolean;
  workflow_pattern: string;
  check_pattern: string;
  branch_prefix: string;
  launcher: string;
  instruction_template: string;
  max_retries: number;
  cooldown_secs: number;
  labels: string[];
}

export interface FramedCiLogSnippet {
  framed_text: string;
  stripped_bidi_and_control: number;
  redacted_secrets: number;
  truncated: boolean;
  kept_lines: number;
}

export interface CiFixLaneLaunchSpec {
  playbook_id: string;
  task_id: string;
  task_title: string;
  repo_path: string;
  branch: string;
  base_sha: string;
  launcher: string;
  prompt: string;
  attempt_number: number;
  remaining_retries: number;
  labels: string[];
  acceptance_criteria: string[];
  snippet: FramedCiLogSnippet;
}

/** Loads locally persisted declarative CI auto-fix playbooks. */
export function listCiPlaybooks(): Promise<CiAutoFixPlaybook[]> {
  return invoke<CiAutoFixPlaybook[]>("cmd_ci_playbooks_list");
}

/** Validates and persists declarative CI auto-fix playbooks locally. */
export function saveCiPlaybooks(
  playbooks: CiAutoFixPlaybook[],
): Promise<CiAutoFixPlaybook[]> {
  return invoke<CiAutoFixPlaybook[]>("cmd_ci_playbooks_save", { playbooks });
}

/** Lists pending CI auto-fix proposals awaiting explicit user confirmation. */
export function listCiPlaybookProposals(): Promise<CiFixLaneLaunchSpec[]> {
  return invoke<CiFixLaneLaunchSpec[]>("cmd_ci_playbook_proposals");
}

/** Dismisses or consumes a pending CI auto-fix proposal by task id. */
export function dismissCiPlaybookProposal(taskId: string): Promise<boolean> {
  return invoke<boolean>("cmd_ci_playbook_dismiss", { taskId });
}
