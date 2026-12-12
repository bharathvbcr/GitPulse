import { invoke } from "../ipc/invoke";
import type { InvokeFn } from "../stores/graphStore";
import { isFullyTrusted, type TrustPreview } from "./repositoryTrust";
import type { FolderPreview } from "./trustedFolders";
import { announceTrustGranted } from "./trustExtension";

export type WorkspaceSetupMode = "open" | "init" | "clone";

export type WorkspaceRepoStatus =
  | "git_repo"
  | "non_git_dir"
  | "not_found"
  | "file_conflict"
  | "non_empty_dir"
  | "existing_git_repo"
  | "invalid";

export type WorkspaceTrustState =
  | "trusted_repo"
  | "trusted_folder"
  | "inert"
  | "untrusted"
  | "always_ask";

export interface WorkspaceTrustStatus {
  state: WorkspaceTrustState;
  covered_by_folder: string | null;
  can_trust_parent_folder: boolean;
  parent_folder: FolderPreview | null;
  repo_trust: TrustPreview | null;
  requires_confirmation: boolean;
  summary: string;
}

export interface WorkspaceTargetInspection {
  mode: WorkspaceSetupMode;
  default_parent_dir: string | null;
  resolved_path: string | null;
  repo_status: WorkspaceRepoStatus;
  collision: string | null;
  error: string | null;
  trust: WorkspaceTrustStatus;
}

export interface PreflightBadge {
  tone: "ok" | "warn" | "danger" | "muted";
  label: string;
}

export interface FolderCheckView {
  tone: "ok" | "warn" | "danger" | "muted";
  message: string;
}

export function isAlreadyTrusted(trust: WorkspaceTrustStatus | null | undefined): boolean {
  if (!trust) return false;
  return trust.state === "trusted_repo" || trust.state === "trusted_folder";
}

export function shouldTransitionOpenToInit(
  mode: WorkspaceSetupMode,
  inspection: WorkspaceTargetInspection | null,
): boolean {
  return mode === "open" && inspection?.repo_status === "non_git_dir" && Boolean(inspection.resolved_path);
}

export function describePreflightBadge(
  inspection: WorkspaceTargetInspection | null,
  inspecting: boolean,
): PreflightBadge {
  if (inspecting) return { tone: "muted", label: "Checking…" };
  if (!inspection) return { tone: "muted", label: "Pending" };
  if (inspection.error) return { tone: "danger", label: "Invalid" };
  if (inspection.collision) return { tone: "danger", label: "Collision" };
  if (inspection.mode === "open" && inspection.repo_status === "non_git_dir") {
    return { tone: "warn", label: "Non-Git folder" };
  }
  if (!inspection.resolved_path) return { tone: "muted", label: "Incomplete" };
  return { tone: "ok", label: "Verified" };
}

export function describeFolderCheck(
  mode: WorkspaceSetupMode,
  inspection: WorkspaceTargetInspection | null,
): FolderCheckView {
  if (!inspection) {
    return {
      tone: "muted",
      message: mode === "clone" ? "Enter a repository URL and destination" : "Choose a local folder to inspect",
    };
  }
  if (inspection.error) {
    return { tone: "danger", message: inspection.error };
  }
  if (inspection.collision) {
    return { tone: "danger", message: inspection.collision };
  }
  switch (inspection.repo_status) {
    case "git_repo":
      return { tone: "ok", message: "Valid Git repository" };
    case "non_git_dir":
      return mode === "init"
        ? { tone: "ok", message: "Ready to initialize Git repository" }
        : { tone: "warn", message: "Not a Git repository — switch to Initialize new" };
    case "not_found":
      if (!inspection.resolved_path) {
        return {
          tone: "muted",
          message: mode === "clone" ? "Enter a repository URL to preview checkout path" : "Choose a folder",
        };
      }
      return mode === "clone"
        ? { tone: "ok", message: "Ready to create new directory" }
        : { tone: "ok", message: "Will create new directory and initialize Git" };
    case "existing_git_repo":
      return { tone: "danger", message: "Directory is already a Git repository" };
    case "non_empty_dir":
      return { tone: "danger", message: "Destination folder already exists" };
    case "file_conflict":
      return { tone: "danger", message: "A file already exists at this path" };
    default:
      return { tone: "danger", message: "Target path is invalid" };
  }
}

export function canSubmitWorkspaceSetup(params: {
  mode: WorkspaceSetupMode;
  path: string;
  url: string;
  depthInvalid: boolean;
  isBusy: boolean;
  inspecting: boolean;
  inspection: WorkspaceTargetInspection | null;
}): boolean {
  const { mode, path, url, depthInvalid, isBusy, inspecting, inspection } = params;
  if (isBusy || inspecting) return false;
  if (mode === "clone") {
    if (!url.trim() || !path.trim() || depthInvalid) return false;
    if (inspection && (inspection.error || inspection.collision)) return false;
    if (inspection && !inspection.resolved_path) return false;
    return true;
  }
  if (!path.trim()) return false;
  if (inspection && (inspection.error || inspection.collision)) return false;
  if (mode === "open" && inspection && inspection.repo_status !== "git_repo") return false;
  return true;
}

export interface TrustAdmissionResult {
  trusted: boolean;
  declined: boolean;
}

/**
 * Coordinates native OS trust confirmation after init/clone (or before opening
 * an untrusted local repository) when the user opted in and no trusted folder
 * already covers the target.
 *
 * Always routes through Waylode's backend native confirmation commands
 * (`cmd_grant_trusted_folder` or `cmd_grant_repository_trust`).
 */
export async function completeWorkspaceTrustAdmission(options: {
  repoPath: string;
  trustOnComplete: boolean;
  trustParentFolder: boolean;
  parentFolder: FolderPreview | null;
  invokeFn?: InvokeFn;
}): Promise<TrustAdmissionResult> {
  const { repoPath, trustOnComplete, trustParentFolder, parentFolder } = options;
  const invokeFn = options.invokeFn ?? invoke;

  if (!trustOnComplete) {
    return { trusted: false, declined: false };
  }

  const preview = await invokeFn<TrustPreview>("cmd_repository_trust", { repoPath });
  if (isFullyTrusted(preview)) {
    return { trusted: true, declined: false };
  }

  if (trustParentFolder && parentFolder && !parentFolder.refused && !parentFolder.trusted && !preview.always_ask) {
    const granted = await invokeFn<boolean>("cmd_grant_trusted_folder", {
      path: parentFolder.path,
      expectedIdentity: parentFolder.identity,
    });
    if (!granted) {
      return { trusted: false, declined: true };
    }
    const after = await invokeFn<TrustPreview>("cmd_repository_trust", { repoPath });
    if (isFullyTrusted(after)) {
      announceTrustGranted(after.path);
      return { trusted: true, declined: false };
    }
  }

  try {
    await invokeFn("cmd_grant_repository_trust", {
      repoPath: preview.path,
      expectedIdentity: preview.identity,
    });
    announceTrustGranted(preview.path);
    return { trusted: true, declined: false };
  } catch {
    return { trusted: false, declined: true };
  }
}
