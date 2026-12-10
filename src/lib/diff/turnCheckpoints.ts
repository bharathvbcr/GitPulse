/**
 * IPC helpers and pure formatters for `refs/gitpulse/turns/` checkpoint browsing.
 */
import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";

/** Mirrors `TurnCheckpointSettings` in `src-tauri/src/tool_config.rs`. */
export interface TurnCheckpointSettings {
  enabled: boolean;
}

export interface TurnCheckpointSettingsState {
  loaded: boolean;
  loading: boolean;
  enabled: boolean;
  error: string | null;
}

const initialSettingsState: TurnCheckpointSettingsState = {
  loaded: false,
  loading: false,
  enabled: false,
  error: null,
};

export const turnCheckpointSettingsStore = writable<TurnCheckpointSettingsState>({
  ...initialSettingsState,
});

let settingsLoadInFlight: Promise<TurnCheckpointSettings> | null = null;

/** Reads `turn_checkpoints` from `tools.json` via Tauri IPC. */
export async function getTurnCheckpointSettings(): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings");
}

/** Persists `turn_checkpoints` to `tools.json` via Tauri IPC. */
export async function saveTurnCheckpointSettings(
  settings: TurnCheckpointSettings,
): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings_save", { settings });
}

/**
 * Loads the stored turn-checkpoint switch into the shared store.
 * Concurrent callers share one in-flight read so Settings and Agents stay in sync.
 */
export async function loadTurnCheckpointSettings(force = false): Promise<TurnCheckpointSettings> {
  if (!force && settingsLoadInFlight) return settingsLoadInFlight;
  turnCheckpointSettingsStore.update((state) => ({ ...state, loading: true, error: null }));
  const request = getTurnCheckpointSettings()
    .then((result) => {
      const enabled = Boolean(result?.enabled);
      turnCheckpointSettingsStore.set({
        loaded: true,
        loading: false,
        enabled,
        error: null,
      });
      return { enabled };
    })
    .catch((err: unknown) => {
      const message = extractErrorMessage(err) || "Failed to load turn checkpoint settings.";
      turnCheckpointSettingsStore.update((state) => ({
        ...state,
        loaded: true,
        loading: false,
        error: message,
      }));
      throw err;
    })
    .finally(() => {
      if (settingsLoadInFlight === request) settingsLoadInFlight = null;
    });
  settingsLoadInFlight = request;
  return request;
}

/** Saves `turn_checkpoints.enabled` and publishes the persisted state to the shared store. */
export async function setTurnCheckpointEnabled(enabled: boolean): Promise<TurnCheckpointSettings> {
  const saved = await saveTurnCheckpointSettings({ enabled });
  const persisted = Boolean(saved?.enabled);
  turnCheckpointSettingsStore.set({
    loaded: true,
    loading: false,
    enabled: persisted,
    error: null,
  });
  return { enabled: persisted };
}

/** Test seam: resets the shared settings store to its unloaded default. */
export function resetTurnCheckpointSettingsStoreForTests(
  overrides: Partial<TurnCheckpointSettingsState> = {},
): void {
  settingsLoadInFlight = null;
  turnCheckpointSettingsStore.set({ ...initialSettingsState, ...overrides });
}

function extractErrorMessage(err: unknown): string {
  if (typeof err === "string") return err;
  if (err instanceof Error) return err.message;
  if (err && typeof err === "object") {
    const record = err as Record<string, unknown>;
    if (typeof record.message === "string") return record.message;
    if (typeof record.detail === "string") return record.detail;
  }
  return "";
}

/**
 * Returns true when `cmd_restore_turn_checkpoint` refused the restore because
 * the working tree has uncommitted changes and requires explicit `force: true`.
 */
export function isDirtyWorktreeError(err: unknown): boolean {
  const msg = extractErrorMessage(err);
  return /working tree (has uncommitted changes|became dirty)|pass force=true/i.test(msg);
}

/** Mirrors `Omissions` in src-tauri/src/engine/turn_checkpoint.rs: what a checkpoint left out. */
export interface Omissions {
  untracked_found: number;
  untracked_admitted: number;
  env_files: number;
  secret_flagged: number;
  unreadable_or_special: number;
  too_large: number;
  nested_repos: number;
  tool_state: number;
  wholesale: string | null;
  wholesale_detail: string | null;
  cap_files: number;
  cap_bytes: number;
  found_bytes: number;
}

export interface TurnCheckpointSummary {
  id: string;
  ref_name: string;
  commit: string;
  tree: string;
  parent: string | null;
  created_at: number;
  label: string;
  event: string | null;
  session_id: string | null;
  branch: string | null;
  files: number;
  additions: number;
  deletions: number;
  stats_complete: boolean;
  omissions: Omissions;
}

export interface TurnCheckpointList {
  key: string;
  entries: TurnCheckpointSummary[];
  total: number;
  truncated: boolean;
}

export interface TurnCheckpointDiff {
  id: string;
  against: string | null;
  base_commit: string;
  commit: string;
  patch: string;
  truncated: boolean;
  redacted: boolean;
}

export interface TurnCheckpointRestore {
  checkpoint_ref: string;
  commit: string;
  tree: string;
  branch: string | null;
  head_before: string | null;
  head_after: string | null;
  op_snapshot_ref: string;
  op_snapshot_seq: number;
  forced: boolean;
}

export async function listTurnCheckpoints(
  repoPath: string,
  limit = 50,
): Promise<TurnCheckpointList> {
  return invoke<TurnCheckpointList>("cmd_list_turn_checkpoints", { repoPath, limit });
}

export async function diffTurnCheckpoint(
  repoPath: string,
  id: string,
  against: string | null = null,
): Promise<TurnCheckpointDiff> {
  return invoke<TurnCheckpointDiff>("cmd_diff_turn_checkpoint", { repoPath, id, against });
}

export async function restoreTurnCheckpoint(
  repoPath: string,
  checkpointRef: string,
  options: { worktreePath?: string | null; force?: boolean } = {},
): Promise<TurnCheckpointRestore> {
  return invoke<TurnCheckpointRestore>("cmd_restore_turn_checkpoint", {
    repoPath,
    worktreePath: options.worktreePath ?? null,
    checkpointRef,
    force: options.force ?? false,
  });
}

export function totalOmittedFiles(omissions: Omissions): number {
  const skippedUntracked = Math.max(0, omissions.untracked_found - omissions.untracked_admitted);
  return (
    skippedUntracked +
    omissions.env_files +
    omissions.secret_flagged +
    omissions.unreadable_or_special +
    omissions.too_large +
    omissions.nested_repos +
    omissions.tool_state
  );
}

export function formatOmissionSummary(omissions: Omissions): string[] {
  const notes: string[] = [];
  if (omissions.wholesale) {
    const detail = omissions.wholesale_detail ? `: ${omissions.wholesale_detail}` : "";
    notes.push(`Skipped untracked snapshot (${omissions.wholesale}${detail})`);
  } else {
    const skippedUntracked = Math.max(0, omissions.untracked_found - omissions.untracked_admitted);
    if (skippedUntracked > 0) {
      notes.push(
        `${skippedUntracked} untracked file${skippedUntracked === 1 ? "" : "s"} skipped by cap`,
      );
    }
  }
  if (omissions.env_files > 0) {
    notes.push(`${omissions.env_files} .env file${omissions.env_files === 1 ? "" : "s"} excluded`);
  }
  if (omissions.secret_flagged > 0) {
    notes.push(
      `${omissions.secret_flagged} secret-flagged file${omissions.secret_flagged === 1 ? "" : "s"} excluded`,
    );
  }
  if (omissions.unreadable_or_special > 0) {
    notes.push(
      `${omissions.unreadable_or_special} unreadable or special file${omissions.unreadable_or_special === 1 ? "" : "s"} skipped`,
    );
  }
  if (omissions.too_large > 0) {
    notes.push(`${omissions.too_large} oversized file${omissions.too_large === 1 ? "" : "s"} skipped`);
  }
  if (omissions.nested_repos > 0) {
    notes.push(
      `${omissions.nested_repos} nested ${omissions.nested_repos === 1 ? "repository" : "repositories"} skipped`,
    );
  }
  if (omissions.tool_state > 0) {
    notes.push(`${omissions.tool_state} tool-state file${omissions.tool_state === 1 ? "" : "s"} skipped`);
  }
  return notes;
}

export function filterTurnCheckpoints(
  entries: readonly TurnCheckpointSummary[],
  query: string,
): TurnCheckpointSummary[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [...entries];
  return entries.filter((entry) =>
    [entry.label, entry.branch ?? "", entry.session_id ?? "", entry.id, entry.event ?? "", entry.commit]
      .some((field) => field.toLowerCase().includes(needle)),
  );
}

export function formatRelativeTurnTime(
  epochSeconds: number,
  nowSeconds = Math.floor(Date.now() / 1000),
): string {
  if (!Number.isFinite(epochSeconds) || epochSeconds <= 0) return "";
  const delta = Math.max(0, Math.floor(nowSeconds - epochSeconds));
  if (delta < 60) return "just now";
  const mins = Math.floor(delta / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}
