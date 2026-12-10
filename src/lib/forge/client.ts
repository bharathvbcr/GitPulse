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

/** Mirrors Rust `IntegrationProvider` (`#[serde(rename_all = "snake_case")]`). */
export type IntegrationProvider = "gitlab" | "bitbucket" | "linear" | "jira" | "trello";

/** Mirrors Rust `CredentialSource` (`#[serde(rename_all = "snake_case")]`). */
export type CredentialSource = "keychain" | "env" | "none";

/** Non-secret credential status returned from the OS credential vault. Never includes raw tokens. */
export interface IntegrationCredentialStatus {
  provider: IntegrationProvider;
  account: string;
  saved: boolean;
  source: CredentialSource;
}

/** Non-secret connectivity test result returned from `cmd_integration_test_connection`. */
export interface IntegrationTestResult {
  ok: boolean;
  message: string;
  status_code?: number | null;
}

export interface JiraSourceConfig {
  base_url: string;
  project_key: string;
  email?: string | null;
  account_id: string;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
}

export interface LinearSourceConfig {
  team_key?: string | null;
  account_id: string;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
}

export interface TrelloSourceConfig {
  api_base_url?: string | null;
  board_id: string;
  list_filter?: string | null;
  account_id: string;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
}

export interface ExternalSourcesConfigFile {
  jira?: JiraSourceConfig | null;
  linear?: LinearSourceConfig | null;
  trello?: TrelloSourceConfig | null;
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

/** Queries non-secret credential status (`keychain`, `env`, or `none`) for a provider. */
export function getIntegrationCredentialStatus(
  provider: IntegrationProvider,
  account?: string | null,
): Promise<IntegrationCredentialStatus> {
  return invoke<IntegrationCredentialStatus>("cmd_integration_credential_status", {
    provider,
    account: account?.trim() ? account.trim() : null,
  });
}

/** Saves a token in the OS credential vault and returns updated non-secret status. */
export function saveIntegrationCredential(
  provider: IntegrationProvider,
  token: string,
  account?: string | null,
): Promise<IntegrationCredentialStatus> {
  return invoke<IntegrationCredentialStatus>("cmd_integration_credential_save", {
    provider,
    account: account?.trim() ? account.trim() : null,
    token: token.trim(),
  });
}

/** Removes a saved token from the OS credential vault and returns updated non-secret status. */
export function deleteIntegrationCredential(
  provider: IntegrationProvider,
  account?: string | null,
): Promise<IntegrationCredentialStatus> {
  return invoke<IntegrationCredentialStatus>("cmd_integration_credential_delete", {
    provider,
    account: account?.trim() ? account.trim() : null,
  });
}

/** Tests connectivity using the stored OS credential or environment variable fallback. */
export function testIntegrationConnection(params: {
  provider: IntegrationProvider;
  account?: string | null;
  siteBaseUrl?: string | null;
  email?: string | null;
}): Promise<IntegrationTestResult> {
  return invoke<IntegrationTestResult>("cmd_integration_test_connection", {
    provider: params.provider,
    account: params.account?.trim() ? params.account.trim() : null,
    siteBaseUrl: params.siteBaseUrl?.trim() ? params.siteBaseUrl.trim() : null,
    email: params.email?.trim() ? params.email.trim() : null,
  });
}

/** Loads non-secret external task-source settings from `external-sources.json`. */
export function getExternalSourcesConfig(): Promise<ExternalSourcesConfigFile> {
  return invoke<ExternalSourcesConfigFile>("cmd_external_sources_config_get");
}

/** Validates and persists non-secret external task-source settings to `external-sources.json`. */
export function saveExternalSourcesConfig(
  config: ExternalSourcesConfigFile,
): Promise<ExternalSourcesConfigFile> {
  return invoke<ExternalSourcesConfigFile>("cmd_external_sources_config_save", { config });
}

/** Returns true when a forge or tracker error indicates a missing or rejected credential. */
export function isMissingCredentialError(message: string | null | undefined): boolean {
  if (!message) return false;
  const lower = message.toLowerCase();
  return (
    lower.includes("settings → integrations") ||
    lower.includes("settings -> integrations") ||
    lower.includes("authentication required") ||
    lower.includes("requires a token") ||
    lower.includes("no gitlab token") ||
    lower.includes("no bitbucket token") ||
    lower.includes("no linear api key") ||
    lower.includes("no jira token") ||
    lower.includes("no trello token") ||
    lower.includes("http 401") ||
    lower.includes("http 403")
  );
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
