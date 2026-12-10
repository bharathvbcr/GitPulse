/**
 * Typed error boundary for Mavi.
 *
 * Every Mavi IPC rejection and UI catch routes through this module so:
 *   1. Errors are classified into `transient`, `host_unavailable`,
 *      `action_failed`, or `internal_fault`.
 *   2. User-facing copy follows Waylode's `formatError` + `describeFailure`
 *      (`UI_RULES §3`) rules and never leaks raw JS runtime faults or
 *      `[object Object]`.
 *   3. Faults are recorded in Diagnostics under `"mavi"` (once per error
 *      object for JavaScript runtime faults).
 *   4. Host startup recovery uses bounded exponential backoff (max 3 attempts).
 */
import { diagnostics, formatDiagnosticFailure } from "../diagnostics/diagnostics";
import { readIpcError } from "../ipc/invoke";
import {
  describeFailure,
  failureLine,
  type FailureAction,
  type FailureCopy,
  type FailureOptions,
} from "../ui/copy/describeFailure";
import { formatError, isProgrammingError } from "../ui/formatError";

export type MaviErrorKind = "transient" | "host_unavailable" | "action_failed" | "internal_fault";

export type MaviRetryKey =
  | "init"
  | "replay"
  | "send"
  | "flush_queue"
  | "summarize"
  | "file_diff"
  | "stop"
  | "mode";

export interface MaviFailureState {
  readonly kind: MaviErrorKind;
  readonly copy: FailureCopy;
  readonly retryKey: MaviRetryKey;
  readonly attempts: number;
  readonly maxAttempts?: number;
  readonly nextRetryAt?: number | null;
  readonly retryable: boolean;
}

/** Maximum automatic startup retry attempts before pausing for manual action. */
export const MAVI_STARTUP_MAX_RETRIES = 3;

/** Base delay for exponential startup retry backoff (attempt 1 = 2 s, 2 = 4 s, 3 = 8 s). */
export const MAVI_STARTUP_BASE_DELAY_MS = 2_000;

const HOST_UNAVAILABLE_PATTERN =
  /\b(host unavailable|could not reach|couldn't reach|connection refused|econnrefused|unreachable|host.*not running|daemon.*not running|host.*exited|host.*closed|socket.*closed|broken pipe|epipe|ssh.*closed|ssh.*unreachable|failed to start.*host|ipc.*unavailable)\b/i;

const TRANSIENT_PATTERN =
  /\b(timed?\s*out|timeout|deadline|deferred|under load|temporar(?:ily|y)|try again|eagain|econnreset|etimedout|connection reset|network.*(?:error|changed|reset)|still running|busy|rate limit|429|503)\b/i;

/** Tracks non-programming errors already logged to Diagnostics so repeated wrapping never duplicates entries. */
const loggedDiagnosticObjects = new WeakSet<object>();

export class MaviError extends Error {
  readonly kind: MaviErrorKind;
  readonly command?: string;
  readonly retryable: boolean;

  constructor(options: {
    kind: MaviErrorKind;
    message: string;
    command?: string;
    cause?: unknown;
  }) {
    super(options.message, options.cause !== undefined ? { cause: options.cause } : undefined);
    this.name = "MaviError";
    this.kind = options.kind;
    this.command = options.command;
    this.retryable = options.kind === "transient" || options.kind === "host_unavailable";
  }

  override toString(): string {
    return this.message;
  }
}

/**
 * Classifies an arbitrary rejection or thrown value into one of Mavi's four
 * error categories. JavaScript runtime faults always map to `internal_fault`.
 */
export function classifyMaviError(err: unknown, command?: string): MaviErrorKind {
  if (err instanceof MaviError) return err.kind;
  if (isProgrammingError(err)) return "internal_fault";

  const ipc = readIpcError(err);
  if (ipc?.kind === "deferred_under_load") return "transient";

  if (err instanceof Error && (err.name === "DeadlineError" || err.name === "AbortError")) {
    return "transient";
  }

  const raw = formatDiagnosticFailure(err);
  if (HOST_UNAVAILABLE_PATTERN.test(raw)) return "host_unavailable";
  if (TRANSIENT_PATTERN.test(raw)) return "transient";

  // Startup listing failing without a more specific domain error indicates the host is unreachable.
  if (command === "cmd_mavi_list" && /\b(failed|error|closed|disconnected|unavailable)\b/i.test(raw)) {
    return "host_unavailable";
  }

  return "action_failed";
}

function logNonFaultDiagnostic(kind: MaviErrorKind, err: unknown, command?: string): void {
  if (kind !== "host_unavailable") return;
  if (typeof err === "object" && err !== null) {
    if (loggedDiagnosticObjects.has(err)) return;
    loggedDiagnosticObjects.add(err);
  }
  const detail = formatDiagnosticFailure(err);
  diagnostics.warn("mavi", command ? `${command}: ${detail}` : detail);
}

/**
 * Normalizes any thrown value or IPC rejection into a typed `MaviError`.
 *
 * - JavaScript runtime faults (`TypeError`, `ReferenceError`, etc.) are
 *   formatted via `formatError(err, "mavi")`, which logs the raw fault to
 *   Diagnostics under `"mavi"` exactly once per error object and replaces
 *   the visible message with `INTERNAL_ERROR_COPY`.
 * - Already-wrapped `MaviError` instances are returned as-is (idempotent).
 */
export function toMaviError(err: unknown, command?: string): MaviError {
  if (err instanceof MaviError) return err;
  const kind = classifyMaviError(err, command);
  const message = formatError(err, "mavi");
  if (kind !== "internal_fault") {
    logNonFaultDiagnostic(kind, err, command);
  }
  return new MaviError({ kind, message, command, cause: err });
}

/** Formats any Mavi error into user-safe text via the typed boundary. */
export function formatMaviError(err: unknown, command?: string): string {
  return toMaviError(err, command).message;
}

/** Builds a single-line UI_RULES §3 failure sentence for toasts and compact notices. */
export function formatMaviFailureLine(action: FailureAction, err: unknown, command?: string): string {
  const maviErr = toMaviError(err, command);
  const copy = describeFailure(action, maviErr);
  return failureLine(copy.headline, copy.detail);
}

export interface CreateMaviFailureOptions extends FailureOptions {
  readonly retryKey: MaviRetryKey;
  readonly command?: string;
  readonly attempts?: number;
  readonly maxAttempts?: number;
  readonly nextRetryAt?: number | null;
}

/**
 * Builds a typed `MaviFailureState` carrying `UI_RULES §3` copy, error
 * classification, retry callback key, and automatic retry metadata.
 */
export function createMaviFailure(
  action: FailureAction,
  err: unknown,
  options: CreateMaviFailureOptions,
): MaviFailureState {
  const maviErr = toMaviError(err, options.command);
  const copy = describeFailure(action, maviErr, { maxDetailChars: options.maxDetailChars });
  return {
    kind: maviErr.kind,
    copy,
    retryKey: options.retryKey,
    attempts: options.attempts ?? 0,
    ...(options.maxAttempts !== undefined ? { maxAttempts: options.maxAttempts } : {}),
    ...(options.nextRetryAt !== undefined ? { nextRetryAt: options.nextRetryAt } : {}),
    retryable: maviErr.retryable,
  };
}

/**
 * Exponential backoff delay for 1-based startup retry `attempt` (1..3).
 * Returns `null` once `attempt` exceeds `MAVI_STARTUP_MAX_RETRIES`.
 */
export function startupRetryDelayMs(attempt: number): number | null {
  if (!Number.isInteger(attempt) || attempt < 1 || attempt > MAVI_STARTUP_MAX_RETRIES) {
    return null;
  }
  return MAVI_STARTUP_BASE_DELAY_MS * 2 ** (attempt - 1);
}

/** Whether a host startup failure should schedule another automatic retry. */
export function shouldAutoRetryStartup(kind: MaviErrorKind, attempts: number): boolean {
  return (kind === "transient" || kind === "host_unavailable") && attempts < MAVI_STARTUP_MAX_RETRIES;
}

/** Opens Waylode's existing Diagnostics modal without duplicating it inside Mavi. */
export function openMaviDiagnostics(): void {
  if (typeof window === "undefined") return;
  window.dispatchEvent(new CustomEvent("gitpulse:diagnostics"));
}
