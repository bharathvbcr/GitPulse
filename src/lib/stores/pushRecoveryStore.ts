import { get, writable } from "svelte/store";
import type { MutationOutcome, MutationTarget } from "../repos/storeTypes";

/**
 * Structured `detail` attached to `IpcErrorKind::PushNonFastForward` by the
 * Rust backend (`GitWriter::push_planned_with_policy`). The frontend branches
 * strictly on these fields and never parses raw Git stderr text.
 */
export interface PushNonFastForwardDetail {
  readonly branch: string;
  readonly remote: string;
  readonly is_default: boolean;
  readonly is_protected: boolean;
  readonly stale_lease: boolean;
}

/**
 * Default protected branch names mirrored from `DEFAULT_PROTECTED_BRANCHES` in
 * `src-tauri/src/engine/deadbranch.rs` for pre-push confirmation dialogs before
 * a backend rejection has occurred.
 */
const DEFAULT_PROTECTED_BRANCH_NAMES = new Set([
  "main",
  "master",
  "develop",
  "staging",
  "production",
  "trunk",
]);

/** True when `branch` is the default branch or matches a default protected branch name. */
export function isProtectedBranchName(branch: string, isDefault: boolean = false): boolean {
  if (isDefault) return true;
  return DEFAULT_PROTECTED_BRANCH_NAMES.has(branch.trim().toLowerCase());
}

/**
 * Parses structured `detail` from a `push_non_fast_forward` `IpcError`.
 * Returns `null` when the payload is not an object; missing fields fall back
 * to safe defaults without inspecting any error message string.
 */
export function parsePushNonFastForwardDetail(
  detail: unknown,
  fallback?: { branch?: string; remote?: string },
): PushNonFastForwardDetail {
  const record =
    detail !== null && typeof detail === "object" && !Array.isArray(detail)
      ? (detail as Record<string, unknown>)
      : {};
  const branch =
    typeof record.branch === "string" && record.branch.trim().length > 0
      ? record.branch.trim()
      : fallback?.branch?.trim() ?? "";
  const remote =
    typeof record.remote === "string" && record.remote.trim().length > 0
      ? record.remote.trim()
      : fallback?.remote?.trim() || "origin";
  const isDefault = record.is_default === true;
  const isProtected = record.is_protected === true || isDefault;
  const staleLease = record.stale_lease === true;
  return {
    branch,
    remote,
    is_default: isDefault,
    is_protected: isProtected,
    stale_lease: staleLease,
  };
}

export type PushRecoveryMode = "rejected" | "confirm-force";

export interface PushRecoveryState {
  readonly id: number;
  readonly mode: PushRecoveryMode;
  readonly branch: string;
  /** Additional branches when confirming a multi-branch stack force-push. */
  readonly branches?: readonly string[];
  readonly remote: string;
  readonly isDefault: boolean;
  readonly isProtected: boolean;
  readonly staleLease: boolean;
  /** Exact repository target captured when the push started or was requested. */
  readonly target: MutationTarget | null;
  /** Original `remote` arg passed to `repoStore.push` (preserves implicit upstream when undefined). */
  readonly pushRemote?: string;
  /** Original `branch` arg passed to `repoStore.push`. */
  readonly pushBranch?: string;
  /** Error surfaced inside the dialog (e.g. policy denial on `command.force_push`), blocking retry loops. */
  readonly refusalMessage?: string;
  readonly forceBlocked?: boolean;
  /** Optional custom confirm handler (used by stacked PR submission). */
  readonly onConfirmForce?: () => Promise<MutationOutcome | void>;
}

let nextRequestId = 1;

/** Active push-rejection recovery or force-push confirmation request. */
export const pushRecoveryState = writable<PushRecoveryState | null>(null);

/** True while a push recovery or force-push confirmation dialog is open. */
export function isPushRecoveryOpen(): boolean {
  return get(pushRecoveryState) !== null;
}

/**
 * Opens (or transitions) the push recovery dialog in response to a typed
 * `push_non_fast_forward` IPC error on `target`.
 */
export function openPushRejected(
  detail: PushNonFastForwardDetail,
  context: {
    target: MutationTarget | null;
    remote?: string;
    branch?: string;
  },
): void {
  pushRecoveryState.set({
    id: nextRequestId++,
    mode: "rejected",
    branch: detail.branch || context.branch || "current branch",
    remote: detail.remote || context.remote || "origin",
    isDefault: detail.is_default,
    isProtected: detail.is_protected || detail.is_default,
    staleLease: detail.stale_lease,
    target: context.target,
    pushRemote: context.remote,
    pushBranch: context.branch,
  });
}

/**
 * Opens the confirmation dialog for an explicit `Force push with lease…`
 * action from BranchList, Command Palette, or CodeStackViewer.
 */
export function openForcePushConfirm(params: {
  branch: string;
  branches?: readonly string[];
  remote?: string;
  isDefault?: boolean;
  isProtected?: boolean;
  target: MutationTarget | null;
  pushRemote?: string;
  pushBranch?: string;
  onConfirmForce?: () => Promise<MutationOutcome | void>;
}): void {
  const isDefault = params.isDefault === true;
  const isProtected =
    params.isProtected === true || isProtectedBranchName(params.branch, isDefault);
  pushRecoveryState.set({
    id: nextRequestId++,
    mode: "confirm-force",
    branch: params.branch,
    branches: params.branches,
    remote: params.remote?.trim() || "origin",
    isDefault,
    isProtected,
    staleLease: false,
    target: params.target,
    pushRemote: params.pushRemote,
    pushBranch: params.pushBranch,
    onConfirmForce: params.onConfirmForce,
  });
}

/**
 * Records a non-lease refusal (such as a harness `command.force_push` policy
 * denial) inside the open recovery dialog and disables force-push retries so
 * the user is never trapped in an override loop.
 */
export function recordPushRecoveryRefusal(id: number, message: string): void {
  pushRecoveryState.update((current) => {
    if (!current || current.id !== id) return current;
    return {
      ...current,
      refusalMessage: message,
      forceBlocked: true,
    };
  });
}

/** Closes the push recovery / force-push confirmation dialog. */
export function closePushRecovery(): void {
  pushRecoveryState.set(null);
}
