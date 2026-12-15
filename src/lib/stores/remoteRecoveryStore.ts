import { writable } from "svelte/store";
import { readIpcError, type IpcErrorKind } from "../ipc/invoke";
import type { MutationTarget } from "../repos/storeTypes";

export type RemoteFailureKind =
  | "remote_auth_failed"
  | "remote_host_key_untrusted"
  | "remote_non_fast_forward"
  | "remote_unreachable"
  | "remote_cancelled";

export type RemoteOperationKind = "fetch" | "pull" | "push";

export interface RemoteRecoveryState {
  kind: Exclude<RemoteFailureKind, "remote_cancelled">;
  operation: RemoteOperationKind;
  remote: string | null;
  branch: string | null;
  host: string | null;
  transport: string;
  canForceWithLease: boolean;
  rawStderr: string;
  target: MutationTarget | null;
}

const REMOTE_FAILURE_KINDS: ReadonlySet<IpcErrorKind> = new Set([
  "remote_auth_failed",
  "remote_host_key_untrusted",
  "remote_non_fast_forward",
  "remote_unreachable",
  "remote_cancelled",
]);

/** True when `error` is a typed remote failure produced by the backend classifier. */
export function isRemoteFailureError(error: unknown): boolean {
  const ipc = readIpcError(error);
  return ipc !== null && REMOTE_FAILURE_KINDS.has(ipc.kind);
}

/** True when `error` is specifically a user-cancelled remote operation. */
export function isRemoteCancelledError(error: unknown): boolean {
  return readIpcError(error)?.kind === "remote_cancelled";
}

function asStringOrNull(value: unknown): string | null {
  return typeof value === "string" && value.trim().length > 0 ? value.trim() : null;
}

/**
 * Redacts embedded credentials (`scheme://user:secret@host`) as a defense-in-depth
 * guard on the frontend before displaying stderr in the recovery drawer.
 */
export function redactRemoteStderr(text: string): string {
  return text.replace(
    /([a-z][a-z0-9+.-]*:\/\/)([^/\s@'"]+)@/gi,
    "$1***@",
  );
}

/**
 * Retains only hostname-safe characters before interpolating a host into a
 * suggested verification command.
 */
function safeHost(host: string | null): string | null {
  if (!host) return null;
  const trimmed = host.trim();
  if (!trimmed || !/^[A-Za-z0-9._:-]+$/.test(trimmed)) return null;
  return trimmed;
}

/**
 * Parses a typed remote `IpcError` into structured state for the Remote
 * Recovery Drawer. Returns `null` for non-remote errors or `remote_cancelled`
 * (which surfaces as a clean status notice rather than a recovery drawer).
 */
export function parseRemoteRecoveryState(
  error: unknown,
  fallback: {
    operation: RemoteOperationKind;
    remote?: string;
    branch?: string;
    target: MutationTarget | null;
  },
): RemoteRecoveryState | null {
  const ipc = readIpcError(error);
  if (!ipc || !REMOTE_FAILURE_KINDS.has(ipc.kind) || ipc.kind === "remote_cancelled") {
    return null;
  }
  const detail =
    ipc.detail && typeof ipc.detail === "object"
      ? (ipc.detail as Record<string, unknown>)
      : {};
  const rawOp = asStringOrNull(detail.operation);
  const operation: RemoteOperationKind =
    rawOp === "fetch" || rawOp === "pull" || rawOp === "push"
      ? rawOp
      : fallback.operation;
  const remote = asStringOrNull(detail.remote) ?? fallback.remote ?? null;
  const branch = asStringOrNull(detail.branch) ?? fallback.branch ?? null;
  const host = safeHost(asStringOrNull(detail.host));
  const transport = asStringOrNull(detail.transport) ?? "unknown";
  const canForceWithLease =
    typeof detail.can_force_with_lease === "boolean"
      ? detail.can_force_with_lease
      : operation === "push" && ipc.kind === "remote_non_fast_forward";

  return {
    kind: ipc.kind as Exclude<RemoteFailureKind, "remote_cancelled">,
    operation,
    remote,
    branch,
    host,
    transport,
    canForceWithLease,
    rawStderr: redactRemoteStderr(ipc.message),
    target: fallback.target,
  };
}

/**
 * Builds a safe, credential-free shell command the user can copy and run in
 * their own terminal to verify SSH host keys or authentication.
 */
export function verificationCommandFor(state: RemoteRecoveryState): string | null {
  const host = safeHost(state.host);
  if (!host) return null;
  if (state.kind === "remote_host_key_untrusted") {
    return `ssh-keyscan -H ${host}`;
  }
  if (state.kind === "remote_auth_failed" && state.transport === "ssh") {
    return `ssh -T git@${host}`;
  }
  if (state.kind === "remote_unreachable" && state.transport === "ssh") {
    return `ssh -T -o ConnectTimeout=10 git@${host}`;
  }
  return null;
}

function createRemoteRecoveryStore() {
  const { subscribe, set } = writable<RemoteRecoveryState | null>(null);
  return {
    subscribe,
    open(state: RemoteRecoveryState) {
      set(state);
    },
    close() {
      set(null);
    },
  };
}

export const remoteRecoveryStore = createRemoteRecoveryStore();
