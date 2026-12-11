import { invoke } from "../ipc/invoke";
import type {
  CiPlaybookStatusSnapshot,
  CiPlaybookTriggerRequest,
  CiPlaybookTriggerResult,
  MergeTrainEnqueueRequest,
  MergeTrainSnapshot,
} from "./types";

export function getMergeTrainStatus(
  repoPath: string,
  refreshCollisions = false,
): Promise<MergeTrainSnapshot> {
  return invoke<MergeTrainSnapshot>("cmd_merge_train_status", {
    repoPath,
    refreshCollisions,
  });
}

export function enqueueMergeTrainLanes(
  repoPath: string,
  request: MergeTrainEnqueueRequest,
): Promise<MergeTrainSnapshot> {
  return invoke<MergeTrainSnapshot>("cmd_merge_train_enqueue", {
    repoPath,
    request,
  });
}

export function dequeueMergeTrainLane(
  repoPath: string,
  branch: string,
): Promise<MergeTrainSnapshot> {
  return invoke<MergeTrainSnapshot>("cmd_merge_train_dequeue", {
    repoPath,
    branch,
  });
}

export function updateMergeTrainConfig(
  repoPath: string,
  config: {
    targetBranch?: string | null;
    verifyInScratch?: boolean | null;
    removeWorktrees?: boolean | null;
  },
): Promise<MergeTrainSnapshot> {
  return invoke<MergeTrainSnapshot>("cmd_merge_train_update_config", {
    repoPath,
    targetBranch: config.targetBranch ?? null,
    verifyInScratch: config.verifyInScratch ?? null,
    removeWorktrees: config.removeWorktrees ?? null,
  });
}

export function getCiPlaybookStatus(repoPath: string): Promise<CiPlaybookStatusSnapshot> {
  return invoke<CiPlaybookStatusSnapshot>("cmd_ci_playbook_status", { repoPath });
}

export function triggerCiPlaybook(
  repoPath: string,
  request: CiPlaybookTriggerRequest,
): Promise<CiPlaybookTriggerResult> {
  return invoke<CiPlaybookTriggerResult>("cmd_ci_playbook_trigger", {
    repoPath,
    request,
  });
}
