import { invoke } from "../ipc/invoke";

export type CustomLauncherMode = "terminal" | "acp";

export interface CustomLauncherProfile {
  id: string;
  label: string;
  binary: string;
  args: string[];
  env: Record<string, string>;
  mode: CustomLauncherMode;
  ready_pattern: string | null;
}

export interface DetectedClientSummary {
  id: string;
  label: string;
  kind: "git_client" | "ai_editor" | string;
  detected: boolean;
  repo_count: number;
  profile_count: number;
  mcp_count: number;
  source_paths: string[];
}

export interface ImportedRepoEntry {
  path: string;
  name: string;
  source: string;
  group: string | null;
  exists: boolean;
  kind?: string | null;
}

export interface ImportedGitProfile {
  id: string;
  name: string;
  author_name: string | null;
  author_email: string | null;
  signing_key: string | null;
  ssh_key_path: string | null;
  ssh_key_exists: boolean;
  use_ssh_agent: boolean | null;
  source: string;
}

export interface ImportedMcpEntry {
  name: string;
  command: string;
  args: string[];
  source: string;
}

export interface WorkspaceImportPreview {
  scanned_sources: string[];
  detected_clients?: DetectedClientSummary[];
  repositories: ImportedRepoEntry[];
  git_profiles?: ImportedGitProfile[];
  mcp_servers: ImportedMcpEntry[];
  warnings: string[];
}

export type MigrationItemStatus = "new" | "unchanged" | "conflict";

export interface MigrationRepoPlanItem {
  path: string;
  name: string;
  source: string;
  group: string | null;
  kind: string | null;
  exists: boolean;
  parent_dir: string | null;
  status: MigrationItemStatus;
  already_imported: boolean;
}

export interface MigrationParentFolder {
  path: string;
  repo_count: number;
  trusted: boolean;
  refused: string | null;
  identity: string | null;
}

export interface MigrationProfilePlanItem {
  profile: ImportedGitProfile;
  status: MigrationItemStatus;
  already_imported: boolean;
}

export interface MigrationMcpPlanItem {
  mcp: ImportedMcpEntry;
  conflict_safe_name: string;
  status: MigrationItemStatus;
  already_imported: boolean;
  conflict_reason: string | null;
}

export interface MigrationPlan {
  scanned_sources: string[];
  detected_clients: DetectedClientSummary[];
  repositories: MigrationRepoPlanItem[];
  parent_folders: MigrationParentFolder[];
  git_profiles: MigrationProfilePlanItem[];
  mcp_servers: MigrationMcpPlanItem[];
  tier_a_targets: string[];
  tier_b_targets: string[];
  warnings: string[];
}

export interface MigrationApplyRequest {
  repositories: ImportedRepoEntry[];
  git_profiles: ImportedGitProfile[];
  mcp_servers: ImportedMcpEntry[];
}

export interface MigrationApplyReceipt {
  applied_repos: string[];
  skipped_repos: string[];
  applied_profiles: string[];
  skipped_profiles: string[];
  applied_mcps: string[];
  skipped_mcps: string[];
  conflicts: string[];
  tier_a_paths: string[];
  tier_b_paths: string[];
  warnings: string[];
}

export interface DiagnosticsBundleReceipt {
  generated_at: string;
  output_path: string | null;
  redacted_count: number;
  size_bytes: number;
  bundle_json: string;
}

const SLUG_RE = /^[a-z0-9][a-z0-9_-]{0,63}$/;
const UNSAFE_BINARY_RE = /[;&|\x60$><\n\r\0]/;

export function validateCustomLauncherProfile(profile: CustomLauncherProfile): string | null {
  if (!SLUG_RE.test(profile.id.trim())) {
    return "Launcher ID must be 1–64 lowercase letters, digits, '-' or '_' starting with a letter/digit.";
  }
  if (!profile.label.trim()) {
    return "Launcher label is required.";
  }
  const binary = profile.binary.trim();
  if (!binary || UNSAFE_BINARY_RE.test(binary)) {
    return "Binary path is required and cannot contain shell metacharacters.";
  }
  if (profile.mode !== "terminal" && profile.mode !== "acp") {
    return "Launcher mode must be 'terminal' or 'acp'.";
  }
  return null;
}

export function listCustomLaunchers(): Promise<CustomLauncherProfile[]> {
  return invoke<CustomLauncherProfile[]>("cmd_custom_launchers_list");
}

export function saveCustomLaunchers(
  profiles: CustomLauncherProfile[],
): Promise<CustomLauncherProfile[]> {
  return invoke<CustomLauncherProfile[]>("cmd_custom_launchers_save", { profiles });
}

export function previewWorkspaceImport(
  sourceKind?: string | null,
  customPath?: string | null,
): Promise<WorkspaceImportPreview> {
  return invoke<WorkspaceImportPreview>("cmd_workspace_import_preview", {
    sourceKind: sourceKind?.trim() ? sourceKind.trim() : null,
    customPath: customPath?.trim() ? customPath.trim() : null,
  });
}

export function planWorkspaceMigration(
  sourceKind?: string | null,
  customPath?: string | null,
): Promise<MigrationPlan> {
  return invoke<MigrationPlan>("cmd_workspace_migration_plan", {
    sourceKind: sourceKind?.trim() ? sourceKind.trim() : null,
    customPath: customPath?.trim() ? customPath.trim() : null,
  });
}

export function applyWorkspaceMigration(
  request: MigrationApplyRequest,
): Promise<MigrationApplyReceipt> {
  return invoke<MigrationApplyReceipt>("cmd_workspace_migration_apply", { request });
}

export function exportDiagnosticsBundle(
  repoPath?: string | null,
  outputPath?: string | null,
): Promise<DiagnosticsBundleReceipt> {
  return invoke<DiagnosticsBundleReceipt>("cmd_export_diagnostics_bundle", {
    repoPath: repoPath?.trim() ? repoPath.trim() : null,
    outputPath: outputPath?.trim() ? outputPath.trim() : null,
  });
}
