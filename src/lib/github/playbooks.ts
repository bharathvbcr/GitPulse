/**
 * Frontend IPC client for CI failure playbook dry-run previews, explicit
 * fix-lane launch approvals, and settled evaluation events.
 */
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../ipc/invoke";
import type {
  CiFailureEvent,
  CiPlaybookEvaluationEvent,
  PlaybookEvaluation,
  PlaybookLaunchResult,
} from "./types";

export const CI_PLAYBOOK_EVALUATION_EVENT = "ci-playbook-evaluation";

/**
 * Evaluates a CI failure event in dry-run preview mode without incrementing
 * retry history or launching a fix lane.
 */
export async function previewCiPlaybook(event: CiFailureEvent): Promise<PlaybookEvaluation> {
  return invoke<PlaybookEvaluation>("cmd_ci_playbook_preview", { event });
}

/**
 * Explicitly approves and launches a pending dry-run fix lane by its `task_id`.
 */
export async function approveCiPlaybookLaunch(taskId: string): Promise<PlaybookLaunchResult> {
  return invoke<PlaybookLaunchResult>("cmd_ci_playbook_approve_launch", { taskId });
}

/**
 * Subscribes to `"ci-playbook-evaluation"` events emitted when `ci_watch`
 * evaluates a settled CI failure.
 */
export async function listenCiPlaybookEvaluations(
  handler: (event: CiPlaybookEvaluationEvent) => void,
): Promise<UnlistenFn> {
  return listen<CiPlaybookEvaluationEvent>("ci-playbook-evaluation", (event) => {
    handler(event.payload);
  });
}
