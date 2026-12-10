import { invoke } from "../ipc/invoke";
import {
  getTask,
  taskWrite,
  WorkbenchError,
  type Task,
  type TaskDraft,
  type TaskStatus,
} from "../workbench/client";
import type { PrAction, RemoteContext } from "../github/types";
import { readRemoteContext } from "../ipc/githubContext";
import type { Guarded } from "../stores/harnessStore";

/** Mirrors Rust `ForgeKind` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeKind = "git_hub" | "git_lab" | "bitbucket" | "gitea" | "forgejo";

/** Mirrors Rust `ForgeCapabilities` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeCapabilities {
  diffs: boolean;
  approvals: boolean;
  merges: boolean;
  pipelines: boolean;
  releases: boolean;
  comments: boolean;
  checkout: boolean;
}

export const EMPTY_FORGE_CAPABILITIES: ForgeCapabilities = {
  diffs: false,
  approvals: false,
  merges: false,
  pipelines: false,
  releases: false,
  comments: false,
  checkout: false,
};

export interface ForgeRepoRef {
  kind: ForgeKind;
  host: string;
  owner: string;
  name: string;
  full_path: string;
}

export interface NamedForgeRemote {
  remote_name: string;
  repo: ForgeRepoRef;
}

export interface ForgePipelineRun {
  id: number;
  name: string;
  status: string;
  conclusion: string;
  branch: string;
  sha: string;
  url: string;
  created_at: string;
  updated_at: string;
}

export interface ForgeNoteReceipt {
  id: string;
  url: string | null;
  body: string;
}

/** Mirrors Rust `ForgeAccountView` in `src-tauri/src/github/forge/accounts.rs`. Never contains plaintext tokens. */
export interface ForgeAccountView {
  id: string;
  kind: ForgeKind;
  label: string;
  host: string;
  api_base_url: string;
  has_token: boolean;
  /** `"keychain"` | `"env"` | `"gh_cli"` | `"none"` */
  token_source: string;
  built_in: boolean;
}

/** Mirrors Rust `ForgeAuthTestResult` in `src-tauri/src/github/forge/accounts.rs`. */
export interface ForgeAuthTestResult {
  ok: boolean;
  host: string;
  kind: ForgeKind;
  username: string | null;
  message: string;
}

export interface ForgePrActionResult {
  number: number | null;
  url: string | null;
  output: string;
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

/** Cursor-paginated page returned by `cmd_tracker_import_linear` and `cmd_tracker_import_jira`. */
export interface TrackerImportPage {
  items: WorkbenchImportedTask[];
  total_count?: number | null;
  has_more: boolean;
  next_cursor?: string | null;
}

export function forgeKindLabel(kind: ForgeKind): string {
  switch (kind) {
    case "git_lab":
      return "GitLab";
    case "bitbucket":
      return "Bitbucket";
    case "gitea":
      return "Gitea";
    case "forgejo":
      return "Forgejo";
    case "git_hub":
    default:
      return "GitHub";
  }
}

export function forgePrNoun(kind: ForgeKind): string {
  return kind === "git_lab" ? "Merge Request" : "Pull Request";
}

export function forgePrPrefix(kind: ForgeKind): string {
  return kind === "git_lab" ? "!" : "#";
}

export function forgePrShortNoun(kind: ForgeKind): "PR" | "MR" {
  return kind === "git_lab" ? "MR" : "PR";
}

/** Heading for the forge's CI run listing ("Pipelines" on GitLab). */
export function forgeRunsHeading(kind: ForgeKind): string {
  return kind === "git_lab" ? "Pipelines" : "Workflow runs";
}

/** Label for the external CI link in the Remote panel header. */
export function forgeExternalCiLabel(kind: ForgeKind): string {
  return kind === "git_lab" ? "Pipelines" : "Actions";
}

/** The forge's own CI page for a repository web URL. */
export function forgeExternalCiUrl(htmlUrl: string, kind: ForgeKind): string {
  const base = htmlUrl.replace(/\/+$/, "");
  if (kind === "git_lab") return `${base}/-/pipelines`;
  if (kind === "bitbucket") return `${base}/pipelines`;
  return `${base}/actions`;
}

/**
 * Resolves the repository's forge remote through the shared unified remote context
 * (`cmd_remote_context`), which replaced the standalone `cmd_forge_discover` command.
 */
export function discoverForgeRemote(repoPath: string): Promise<ForgeRepoRef | null> {
  return readRemoteContext<RemoteContext>(repoPath).then((ctx) => ctx.forge ?? null);
}

export function listForgeAccounts(): Promise<ForgeAccountView[]> {
  return invoke<ForgeAccountView[]>("cmd_forge_accounts_list");
}

export function runForgePrAction(
  repoPath: string,
  repo: ForgeRepoRef | null,
  action: PrAction,
  headBranch: string | null = null,
): Promise<Guarded<ForgePrActionResult>> {
  return invoke<Guarded<ForgePrActionResult>>("cmd_forge_pr_action", {
    repoPath,
    repo,
    action,
    headBranch,
  });
}

export function readForgePrBody(
  repoPath: string,
  repo: ForgeRepoRef | null,
  number: number,
): Promise<string> {
  return invoke<string>("cmd_forge_pr_body", {
    repoPath,
    repo,
    number,
  });
}

export function saveForgeAccount(params: {
  kind: ForgeKind;
  label: string;
  hostUrl: string;
  token?: string | null;
}): Promise<ForgeAccountView> {
  return invoke<ForgeAccountView>("cmd_forge_account_save", {
    kind: params.kind,
    label: params.label.trim(),
    hostUrl: params.hostUrl.trim(),
    token: params.token?.trim() ? params.token.trim() : null,
  });
}

export function testForgeAccount(kind: ForgeKind, hostUrl: string): Promise<ForgeAuthTestResult> {
  return invoke<ForgeAuthTestResult>("cmd_forge_account_test", {
    kind,
    hostUrl: hostUrl.trim(),
  });
}

export function revokeForgeAccountToken(kind: ForgeKind, host: string): Promise<ForgeAccountView> {
  return invoke<ForgeAccountView>("cmd_forge_account_revoke", {
    kind,
    host: host.trim(),
  });
}

export function removeForgeAccount(host: string): Promise<void> {
  return invoke<void>("cmd_forge_account_remove", {
    host: host.trim(),
  });
}

export function importLinearIssues(
  teamKey: string | null | undefined,
  limit = 20,
  cursor?: string | null,
): Promise<TrackerImportPage> {
  return invoke<TrackerImportPage>("cmd_tracker_import_linear", {
    teamKey: teamKey?.trim() ? teamKey.trim() : null,
    limit,
    cursor: cursor?.trim() ? cursor.trim() : null,
  });
}

export function importJiraIssues(params: {
  siteBaseUrl: string;
  jql: string;
  email?: string | null;
  limit?: number;
  cursor?: string | null;
}): Promise<TrackerImportPage> {
  return invoke<TrackerImportPage>("cmd_tracker_import_jira", {
    siteBaseUrl: params.siteBaseUrl.trim(),
    jql: params.jql.trim(),
    email: params.email?.trim() ? params.email.trim() : null,
    limit: params.limit ?? 20,
    cursor: params.cursor?.trim() ? params.cursor.trim() : null,
  });
}

export function saveTrackerToken(params: {
  tracker: TrackerKind;
  token: string;
  siteBaseUrl?: string | null;
}): Promise<void> {
  return invoke<void>("cmd_tracker_save_token", {
    tracker: params.tracker,
    token: params.token.trim(),
    siteBaseUrl: params.siteBaseUrl?.trim() ? params.siteBaseUrl.trim() : null,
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

export function isNotFoundWorkbenchError(err: unknown): boolean {
  if (err instanceof WorkbenchError && err.code === "not_found") return true;
  return (
    typeof err === "object" &&
    err !== null &&
    "code" in err &&
    (err as { code?: unknown }).code === "not_found"
  );
}

export async function lookupExistingTaskRevisions(
  ids: readonly string[],
  getTaskFn: (id: string) => Promise<Pick<Task, "revision">> = getTask,
): Promise<Record<string, number>> {
  const revisions: Record<string, number> = {};
  const results = await Promise.all(
    ids.map(async (id): Promise<[string, number] | null> => {
      try {
        const existing = await getTaskFn(id);
        return [id, existing.revision];
      } catch (err) {
        if (isNotFoundWorkbenchError(err)) return null;
        return null;
      }
    }),
  );
  for (const entry of results) {
    if (entry) revisions[entry[0]] = entry[1];
  }
  return revisions;
}

export function buildWorkbenchTaskFromImport(
  imported: WorkbenchImportedTask,
  repositoryId: string,
  requestId: string,
  expectedRevision = 0,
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
    source_tracker: imported.source_tracker,
    external_key: imported.external_key,
    external_id: imported.external_id,
    external_url: imported.external_url,
  };
  return {
    ...taskWrite(imported.id, expectedRevision, draft),
    request_id: requestId,
  };
}

export async function importTasksToWorkbench(
  items: readonly WorkbenchImportedTask[],
  repositoryId: string,
  putTaskFn: (input: Record<string, unknown>) => Promise<Task>,
  makeRequestId: () => string,
  getTaskFn: (id: string) => Promise<Pick<Task, "revision">> = getTask,
): Promise<{ imported: Task[]; failed: Array<{ id: string; error: string }> }> {
  const imported: Task[] = [];
  const failed: Array<{ id: string; error: string }> = [];
  for (const item of items) {
    try {
      let expectedRevision = 0;
      try {
        const existing = await getTaskFn(item.id);
        expectedRevision = existing.revision;
      } catch (err) {
        if (!isNotFoundWorkbenchError(err)) {
          throw err;
        }
      }
      const payload = buildWorkbenchTaskFromImport(
        item,
        repositoryId,
        makeRequestId(),
        expectedRevision,
      );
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
