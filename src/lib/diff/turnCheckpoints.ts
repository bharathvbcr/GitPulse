/**
 * IPC helpers and pure formatters for `refs/gitpulse/turns/` checkpoint browsing.
 */
import { invoke } from "../ipc/invoke";
import type { LedgerEvent } from "../ledger/types";
import type { OpSnapshotList } from "../types";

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

export interface TurnCheckpointSettingsView {
  global_enabled: boolean;
  repo_override: boolean | null;
  effective_enabled: boolean;
  repositories: Record<string, boolean>;
}

export interface TurnCheckpointUndoOutcome {
  op_snapshot_ref: string;
  op_snapshot_seq: number;
  restored_from_stash: boolean;
  head_before: string | null;
  head_after: string | null;
}

export interface CommandSafetyVerdictEntry {
  id: string;
  ts: number;
  session_id: string | null;
  runtime: string;
  command: string;
  decision: "allow" | "ask" | "deny";
  rule: string | null;
  reason: string | null;
  source: string;
  target: string | null;
}

export interface RecentRestoreSnapshot {
  seq: number;
  op_ref: string;
  label: string;
  created_at: number;
  has_stash: boolean;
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

export async function undoTurnCheckpointRestore(
  repoPath: string,
  opSnapshotRef: string,
  options: { worktreePath?: string | null } = {},
): Promise<TurnCheckpointUndoOutcome> {
  return invoke<TurnCheckpointUndoOutcome>("cmd_undo_turn_checkpoint_restore", {
    repoPath,
    worktreePath: options.worktreePath ?? null,
    opSnapshotRef,
  });
}

export async function getTurnCheckpointSettings(
  repoPath: string | null,
): Promise<TurnCheckpointSettingsView> {
  return invoke<TurnCheckpointSettingsView>("cmd_turn_checkpoint_settings", {
    repoPath,
  });
}

export async function saveTurnCheckpointSettings(
  repoPath: string | null,
  enabled: boolean | null,
): Promise<TurnCheckpointSettingsView> {
  return invoke<TurnCheckpointSettingsView>("cmd_turn_checkpoint_settings_save", {
    repoPath,
    enabled,
  });
}

export async function listCommandSafetyVerdicts(
  repoPath: string,
  limit = 200,
): Promise<CommandSafetyVerdictEntry[]> {
  const rows = await invoke<LedgerEvent[]>("cmd_ledger_tail", {
    repoPath,
    cursor: 0,
    limit,
    newest: true,
    sessionIds: null,
    action: "command.safety.verdict",
  });
  const parsed: CommandSafetyVerdictEntry[] = [];
  for (const row of rows) {
    const entry = parseCommandSafetyVerdict(row);
    if (entry) parsed.push(entry);
  }
  return parsed;
}

export async function listRecentRestoreSnapshots(
  repoPath: string,
  limit = 15,
): Promise<RecentRestoreSnapshot[]> {
  const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", {
    repoPath,
    limit,
  });
  return list.entries
    .filter((entry) => entry.op_kind === "turn_checkpoint_restore")
    .map((entry) => ({
      seq: entry.seq,
      op_ref: entry.op_ref,
      label: entry.label,
      created_at: entry.timestamp,
      has_stash: entry.stash_oid !== null,
    }));
}

export function parseCommandSafetyVerdict(event: LedgerEvent): CommandSafetyVerdictEntry | null {
  if (!event.detail) return null;
  let data: Record<string, unknown>;
  try {
    const raw = JSON.parse(event.detail);
    if (!raw || typeof raw !== "object") return null;
    data = raw as Record<string, unknown>;
  } catch {
    return null;
  }
  const command = typeof data.command === "string" ? data.command : "";
  if (!command) return null;
  const rawDecision = typeof data.decision === "string" ? data.decision.toLowerCase() : "allow";
  const decision: "allow" | "ask" | "deny" =
    rawDecision === "deny" ? "deny" : rawDecision === "ask" ? "ask" : "allow";
  return {
    id: event.id,
    ts: Math.floor(event.ts > 1e11 ? event.ts / 1000 : event.ts),
    session_id: event.session_id ?? null,
    runtime: typeof data.runtime === "string" && data.runtime ? data.runtime : "hook",
    command,
    decision,
    rule: typeof data.rule === "string" && data.rule ? data.rule : null,
    reason: typeof data.reason === "string" && data.reason ? data.reason : null,
    source: typeof data.source === "string" && data.source ? data.source : "broker",
    target: typeof data.target === "string" && data.target ? data.target : null,
  };
}

/**
 * Links durable command safety verdicts to a specific turn checkpoint.
 * Matches by `session_id` when present (bounded to the turn's window when a
 * previous turn timestamp is provided), falling back to a timestamp window
 * when a checkpoint has no `session_id`.
 */
export function verdictsForTurn(
  turn: TurnCheckpointSummary,
  verdicts: readonly CommandSafetyVerdictEntry[],
  previousTurnCreatedAt: number | null = null,
): CommandSafetyVerdictEntry[] {
  const upperBound = turn.created_at + 10;
  const lowerBound =
    previousTurnCreatedAt !== null && previousTurnCreatedAt < turn.created_at
      ? previousTurnCreatedAt - 2
      : turn.created_at - 3600;

  return verdicts
    .filter((v) => {
      if (turn.session_id && v.session_id) {
        if (v.session_id !== turn.session_id) return false;
        if (previousTurnCreatedAt !== null && previousTurnCreatedAt < turn.created_at) {
          return v.ts >= lowerBound && v.ts <= upperBound;
        }
        return v.ts <= upperBound;
      }
      return v.ts >= lowerBound && v.ts <= upperBound;
    })
    .sort((a, b) => {
      if (a.decision === "deny" && b.decision !== "deny") return -1;
      if (b.decision === "deny" && a.decision !== "deny") return 1;
      return b.ts - a.ts;
    });
}

export function formatRuntimeBadge(runtime: string | null | undefined): string {
  if (!runtime) return "Agent";
  const lower = runtime.trim().toLowerCase();
  if (!lower) return "Agent";
  if (lower.includes("codex")) return "Codex";
  if (lower.includes("claude")) return "Claude";
  if (lower === "acp" || lower.includes("acp")) return "ACP";
  if (lower.includes("cursor")) return "Cursor";
  if (lower.includes("antigravity") || lower === "agy") return "Antigravity";
  if (lower === "mcp") return "MCP";
  return runtime.charAt(0).toUpperCase() + runtime.slice(1);
}

export function inferTurnRuntime(
  turn: TurnCheckpointSummary,
  turnVerdicts: readonly CommandSafetyVerdictEntry[],
): string {
  for (const v of turnVerdicts) {
    if (v.runtime && v.runtime !== "hook" && v.runtime !== "unknown") {
      return formatRuntimeBadge(v.runtime);
    }
  }
  const sid = (turn.session_id ?? "").toLowerCase();
  if (sid.includes("codex")) return "Codex";
  if (sid.includes("claude")) return "Claude";
  if (sid.includes("acp")) return "ACP";
  if (sid.includes("cursor")) return "Cursor";
  return "Agent";
}

export function isDirtyWorktreeError(message: string): boolean {
  const lower = message.toLowerCase();
  return (
    lower.includes("uncommitted") ||
    lower.includes("dirty") ||
    lower.includes("force") ||
    lower.includes("local changes")
  );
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
