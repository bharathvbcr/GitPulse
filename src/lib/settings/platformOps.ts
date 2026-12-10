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

export interface ImportedRepoEntry {
  path: string;
  name: string;
  source: string;
  group: string | null;
  exists: boolean;
}

export interface ImportedMcpEntry {
  name: string;
  command: string;
  args: string[];
  source: string;
}

export interface WorkspaceImportPreview {
  scanned_sources: string[];
  repositories: ImportedRepoEntry[];
  mcp_servers: ImportedMcpEntry[];
  warnings: string[];
}

export type ImportTargetKind = "waylode" | "claude_code" | "codex" | "cursor";

export type PlannedServerAction = "add" | "skip" | "conflict";

export type ConflictResolution = "skip" | "rename" | "overwrite";

export interface WorkspaceImportPlanRequest {
  mcp_servers: ImportedMcpEntry[];
  targets: ImportTargetKind[];
}

export interface PlannedMcpServerItem {
  name: string;
  command: string;
  args: string[];
  source: string;
  action: PlannedServerAction;
  existing_command: string | null;
  suggested_rename: string | null;
  reason: string | null;
}

export interface TargetImportPlan {
  target: ImportTargetKind;
  target_label: string;
  config_path: string;
  exists: boolean;
  blocked: boolean;
  warning: string | null;
  items: PlannedMcpServerItem[];
}

export interface WorkspaceImportPlan {
  targets: TargetImportPlan[];
  warnings: string[];
}

export interface McpConflictChoice {
  target: ImportTargetKind;
  server_name: string;
  source: string;
  resolution: ConflictResolution;
  rename_to: string | null;
}

export interface WorkspaceImportApplyRequest {
  mcp_servers: ImportedMcpEntry[];
  targets: ImportTargetKind[];
  resolutions: McpConflictChoice[];
}

export interface TargetApplyResult {
  target: ImportTargetKind;
  target_label: string;
  config_path: string;
  backup_path: string | null;
  added: string[];
  overwritten: string[];
  renamed: string[];
  skipped: string[];
  warning: string | null;
}

export interface WorkspaceImportApplyResult {
  targets: TargetApplyResult[];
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

/** Runs a read-only dry-run plan for syncing selected MCP servers into target agent configs. */
export function planWorkspaceImport(
  request: WorkspaceImportPlanRequest,
): Promise<WorkspaceImportPlan> {
  return invoke<WorkspaceImportPlan>("cmd_workspace_import_plan", { request });
}

/** Applies a user-confirmed MCP migration plan atomically with timestamped backups. */
export function applyWorkspaceImport(
  request: WorkspaceImportApplyRequest,
): Promise<WorkspaceImportApplyResult> {
  return invoke<WorkspaceImportApplyResult>("cmd_workspace_import_apply", { request });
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
