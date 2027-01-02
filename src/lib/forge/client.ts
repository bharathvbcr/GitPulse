// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { invoke } from "../ipc/invoke";
import type { GitHubContext } from "../github/types";
import { harnessStore, type Guarded } from "../stores/harnessStore";
import { taskWrite, WorkbenchError, type Task, type TaskDraft, type TaskStatus } from "../workbench/client";

/** Mirrors Rust `ForgeKind` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeKind = "git_hub" | "git_lab" | "bitbucket";

/** Mirrors Rust `ForgeCapabilities` in src-tauri/src/github/forge/mod.rs. */
export interface ForgeCapabilities {
  view_detail: boolean;
  view_diff: boolean;
  create: boolean;
  approve: boolean;
  merge: boolean;
  inline_threads: boolean;
  check_logs: boolean;
  update_branch: boolean;
}

export const GITHUB_CAPABILITIES: ForgeCapabilities = {
  view_detail: true,
  view_diff: true,
  create: true,
  approve: true,
  merge: true,
  inline_threads: true,
  check_logs: true,
  update_branch: true,
};

export const GITLAB_CAPABILITIES: ForgeCapabilities = {
  view_detail: true,
  view_diff: true,
  create: true,
  approve: true,
  merge: true,
  inline_threads: false,
  check_logs: false,
  update_branch: false,
};

export const BITBUCKET_CAPABILITIES: ForgeCapabilities = {
  view_detail: false,
  view_diff: false,
  create: false,
  approve: false,
  merge: false,
  inline_threads: false,
  check_logs: false,
  update_branch: false,
};

/** Default capabilities for a forge kind when an older payload omits `capabilities`. */
export function defaultForgeCapabilities(kind: ForgeKind): ForgeCapabilities {
  switch (kind) {
    case "git_lab":
      return GITLAB_CAPABILITIES;
    case "bitbucket":
      return BITBUCKET_CAPABILITIES;
    case "git_hub":
    default:
      return GITHUB_CAPABILITIES;
  }
}

export interface ForgeRepoRef {
  kind: ForgeKind;
  host: string;
  owner: string;
  name: string;
  full_path: string;
}

export interface ForgeNoteReceipt {
  id: string;
  url: string | null;
  body: string;
}

export type TrackerKind = "linear" | "jira";

export interface WorkbenchOutboxSeed {
  op: string;
  state: string;
  idempotency_key: string;
  payload_digest: string;
  confirmed: boolean;
  canonical_payload: Record<string, unknown>;
}

export interface WorkbenchImportedTask {
  id: string;
  title: string;
  description: string;
  status: string;
  priority: string;
  labels: string[];
  source_tracker: TrackerKind;
  external_key: string;
  external_id: string;
  external_url: string;
  updated_at: string;
  outbox_seed: WorkbenchOutboxSeed;
}

/** Mirrors Rust `IntegrationProvider`: a service whose token Waylode keeps. */
export type IntegrationProvider = "gitlab" | "bitbucket" | "linear" | "jira";

/** Mirrors Rust `IntegrationTokenSource`: where a request would take its token from. */
export type IntegrationTokenSource = "store" | "env" | "none";

/** Mirrors Rust `IntegrationTokenStatus`. Never holds the token. */
export interface IntegrationTokenStatus {
  source: IntegrationTokenSource;
  /** Why a token can't be read, saved or removed on this machine. */
  store_error: string | null;
}

/** `site` is the GitLab host or the Jira site URL; Bitbucket and Linear have one address each. */
export function integrationTokenStatus(
  provider: IntegrationProvider,
  site: string | null,
): Promise<IntegrationTokenStatus> {
  return invoke<IntegrationTokenStatus>("cmd_integration_token_status", { provider, site });
}

export function saveIntegrationToken(
  provider: IntegrationProvider,
  site: string | null,
  token: string,
): Promise<IntegrationTokenStatus> {
  return invoke<IntegrationTokenStatus>("cmd_integration_token_save", { provider, site, token });
}

export function deleteIntegrationToken(
  provider: IntegrationProvider,
  site: string | null,
): Promise<IntegrationTokenStatus> {
  return invoke<IntegrationTokenStatus>("cmd_integration_token_delete", { provider, site });
}

export function forgeKindLabel(kind: ForgeKind): string {
  switch (kind) {
    case "git_lab":
      return "GitLab";
    case "bitbucket":
      return "Bitbucket";
    case "git_hub":
    default:
      return "GitHub";
  }
}

export function forgePrNoun(kind: ForgeKind): string {
  return kind === "git_lab" ? "Merge Request" : "Pull Request";
}

/** A listing's count for display: `30+` when the forge holds more than was read. */
export function forgeCount(shown: number, truncated: boolean | undefined): string {
  return truncated ? `${shown}+` : `${shown}`;
}

export function discoverForgeRemote(repoPath: string): Promise<ForgeRepoRef | null> {
  return invoke<ForgeRepoRef | null>("cmd_forge_discover", { repoPath });
}

export function loadForgeContext(repo: ForgeRepoRef): Promise<GitHubContext> {
  return invoke<GitHubContext>("cmd_forge_load_context", { repo });
}

/**
 * Posts a note on `repo`, judged by the policy of the open repository at
 * `repoPath`. Records the gate verdict once; callers must not record it again.
 */
export async function postForgeNote(
  repoPath: string,
  repo: ForgeRepoRef,
  prNumber: number,
  body: string,
): Promise<ForgeNoteReceipt> {
  const result = await invoke<Guarded<ForgeNoteReceipt>>("cmd_forge_post_note", {
    repoPath,
    repo,
    prNumber,
    body,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result.output;
}

export function importLinearIssues(
  teamKey: string | null | undefined,
  limit = 20,
): Promise<WorkbenchImportedTask[]> {
  return invoke<WorkbenchImportedTask[]>("cmd_tracker_import_linear", {
    teamKey: teamKey?.trim() ? teamKey.trim() : null,
    limit,
  });
}

export function importJiraIssues(params: {
  siteBaseUrl: string;
  jql: string;
  email?: string | null;
  limit?: number;
}): Promise<WorkbenchImportedTask[]> {
  return invoke<WorkbenchImportedTask[]>("cmd_tracker_import_jira", {
    siteBaseUrl: params.siteBaseUrl.trim(),
    jql: params.jql.trim(),
    email: params.email?.trim() ? params.email.trim() : null,
    limit: params.limit ?? 20,
  });
}

export function mapImportedStatusToWorkbench(raw: string): TaskStatus {
  const lower = raw.trim().toLowerCase();
  if (lower === "done") return "done";
  if (lower === "in_progress") return "in_progress";
  return "ready";
}

export function mapImportedPriorityToWorkbench(raw: string): 0 | 1 | 2 | 3 {
  const lower = raw.trim().toLowerCase();
  if (lower === "urgent") return 0;
  if (lower === "high") return 1;
  if (lower === "low") return 3;
  return 2;
}

export function buildWorkbenchTaskFromImport(
  imported: WorkbenchImportedTask,
  repositoryId: string,
  requestId: string,
): Record<string, unknown> {
  const urlLine = imported.external_url ? `\n\nSource: ${imported.external_url}` : "";
  const draft: TaskDraft = {
    title: imported.title,
    description: `${imported.description}${urlLine}`.trim(),
    kind: "task",
    status: mapImportedStatusToWorkbench(imported.status),
    priority: mapImportedPriorityToWorkbench(imported.priority),
    severity: null,
    owner: null,
    due_at: null,
    labels: [...imported.labels],
    repository_ids: [repositoryId],
    primary_repository_id: repositoryId,
    home_workspace_id: null,
    position: 0,
    archived: false,
    acceptance_criteria: [],
    checklist: [],
    links: [],
  };
  return {
    ...taskWrite(imported.id, 0, draft),
    request_id: requestId,
  };
}

export interface TrackerImportResult {
  imported: Task[];
  /** Ids already in Task storage, left exactly as they were. */
  skipped: string[];
  failed: Array<{ id: string; error: string }>;
}

/** Whether Task storage already holds `id`. A read that failed for any other reason throws: it is not proof the task is new. */
async function taskExists(id: string, getTaskFn: (id: string) => Promise<unknown>): Promise<boolean> {
  try {
    await getTaskFn(id);
    return true;
  } catch (err) {
    if (err instanceof WorkbenchError && err.code === "not_found") return false;
    throw err;
  }
}

/**
 * Creates one task per tracker issue. An issue keeps the same task id on every
 * import, so one imported before is skipped: the task may hold edits, a
 * checklist or links the tracker knows nothing about.
 */
export async function importTasksToWorkbench(
  items: readonly WorkbenchImportedTask[],
  repositoryId: string,
  putTaskFn: (input: Record<string, unknown>) => Promise<Task>,
  makeRequestId: () => string,
  getTaskFn: (id: string) => Promise<unknown>,
): Promise<TrackerImportResult> {
  const imported: Task[] = [];
  const skipped: string[] = [];
  const failed: Array<{ id: string; error: string }> = [];
  for (const item of items) {
    try {
      if (await taskExists(item.id, getTaskFn)) {
        skipped.push(item.id);
        continue;
      }
      const payload = buildWorkbenchTaskFromImport(item, repositoryId, makeRequestId());
      imported.push(await putTaskFn(payload));
    } catch (err) {
      failed.push({
        id: item.id,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }
  return { imported, skipped, failed };
}

/** What an import did, in one line. */
export function trackerImportSummary({ imported, skipped, failed }: TrackerImportResult): string {
  const kept = skipped.length > 0 ? ` ${skipped.length} imported before and left unchanged.` : "";
  return failed.length > 0
    ? `Imported ${imported.length} issue(s); ${failed.length} failed (${failed[0]?.error}).${kept}`
    : `Imported ${imported.length} issue(s) onto the Task Board.${kept}`;
}
