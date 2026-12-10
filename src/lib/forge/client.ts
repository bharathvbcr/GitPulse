import { invoke } from "../ipc/invoke";
import type { GitHubContext } from "../github/types";
import { taskWrite, type Task, type TaskDraft, type TaskStatus } from "../workbench/client";

/** Mirrors Rust `ForgeKind` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeKind = "git_hub" | "git_lab" | "bitbucket";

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

/** Mirrors Rust `ForgeCredentialProvider` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeCredentialProvider = "git_lab" | "bitbucket" | "linear" | "jira";

/** Mirrors Rust `ForgeCredentialSource` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeCredentialSource = "keychain" | "env" | "none";

/** Mirrors Rust `ForgeCredentialStatus`. Never includes secret material. */
export interface ForgeCredentialStatus {
  provider: ForgeCredentialProvider;
  host: string;
  target_label: string;
  saved: boolean;
  source: ForgeCredentialSource;
}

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

export function discoverForgeRemote(repoPath: string): Promise<ForgeRepoRef | null> {
  return invoke<ForgeRepoRef | null>("cmd_forge_discover", { repoPath });
}

export function loadForgeContext(repo: ForgeRepoRef): Promise<GitHubContext> {
  return invoke<GitHubContext>("cmd_forge_load_context", { repo });
}

export function postForgeNote(
  repo: ForgeRepoRef,
  prNumber: number,
  body: string,
): Promise<ForgeNoteReceipt> {
  return invoke<ForgeNoteReceipt>("cmd_forge_post_note", {
    repo,
    prNumber,
    body,
  });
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

function normalizeHostParam(host?: string | null): string | null {
  const trimmed = host?.trim();
  return trimmed ? trimmed : null;
}

/** Query non-secret OS keychain / environment credential status for a forge or tracker. */
export function getForgeCredentialStatus(
  provider: ForgeCredentialProvider,
  host?: string | null,
): Promise<ForgeCredentialStatus> {
  return invoke<ForgeCredentialStatus>("cmd_forge_credential_status", {
    provider,
    host: normalizeHostParam(host),
  });
}

/** Validate and save a forge or tracker token in the OS keychain without returning the secret. */
export function saveForgeCredential(
  provider: ForgeCredentialProvider,
  host: string | null | undefined,
  token: string,
): Promise<ForgeCredentialStatus> {
  return invoke<ForgeCredentialStatus>("cmd_forge_credential_save", {
    provider,
    host: normalizeHostParam(host),
    token,
  });
}

/** Remove a stored forge or tracker token from the OS keychain. */
export function deleteForgeCredential(
  provider: ForgeCredentialProvider,
  host?: string | null,
): Promise<ForgeCredentialStatus> {
  return invoke<ForgeCredentialStatus>("cmd_forge_credential_delete", {
    provider,
    host: normalizeHostParam(host),
  });
}

const AUTH_ERROR_PATTERN =
  /\bHTTP\s*40[13]\b|\b40[13]\b|authentication required|requires a token|missing[\w\s-]*token|unauthorized|forbidden/i;

/**
 * Returns true when an error message from a forge or tracker request indicates
 * an authentication failure (HTTP 401/403) or a missing token.
 */
export function isCredentialAuthError(message: string | null | undefined): boolean {
  if (!message) return false;
  return AUTH_ERROR_PATTERN.test(message);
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

export async function importTasksToWorkbench(
  items: readonly WorkbenchImportedTask[],
  repositoryId: string,
  putTaskFn: (input: Record<string, unknown>) => Promise<Task>,
  makeRequestId: () => string,
): Promise<{ imported: Task[]; failed: Array<{ id: string; error: string }> }> {
  const imported: Task[] = [];
  const failed: Array<{ id: string; error: string }> = [];
  for (const item of items) {
    try {
      const payload = buildWorkbenchTaskFromImport(item, repositoryId, makeRequestId());
      imported.push(await putTaskFn(payload));
    } catch (err) {
      failed.push({
        id: item.id,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }
  return { imported, failed };
}
