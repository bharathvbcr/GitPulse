import { reportPanelError, type PanelSource, type ReporterOptions } from "../diagnostics/report";

/**
 * Default bounded backoff schedule for idempotent read/init operations.
 * Two automatic retries (500ms, then 1500ms) give transient host warm-up
 * races time to settle without leaving the user stuck waiting.
 */
export const DEFAULT_RETRY_DELAYS_MS = [500, 1500] as const;

/** Hard upper bound on automatic retries so a broken host never loops forever. */
export const MAX_AUTO_RETRIES = 2;

export type RecoverableStatus = "idle" | "running" | "retrying" | "error" | "succeeded";

export interface RetryPolicy {
  /**
   * Maximum automatic retry attempts after the initial call fails.
   * Clamped to `0..MAX_AUTO_RETRIES` (2). Defaults to `0` when omitted.
   */
  maxRetries?: number;
  /** Backoff delays in milliseconds between retries. Defaults to `[500, 1500]`. */
  delaysMs?: readonly number[];
  /** Optional predicate to skip retrying deterministic errors. Defaults to `true`. */
  shouldRetry?: (err: unknown, retryAttempt: number) => boolean;
}

export interface RecoverableActionOptions<TResult = void> {
  /** Diagnostics panel source tag recorded when the action settles in an error. */
  source: PanelSource;
  /** Diagnostics severity passed to `reportPanelError` (defaults to `"warning"`). */
  severity?: ReporterOptions["severity"];
  /**
   * Automatic retry policy for idempotent reads and init calls.
   * Omit (or pass `maxRetries: 0`) for mutating actions so they never auto-retry.
   */
  retry?: RetryPolicy;
  /** Injectable reporter for unit tests; defaults to `reportPanelError`. */
  report?: (source: PanelSource, err: unknown, opts?: ReporterOptions) => string;
  /** Optional hook invoked after a live attempt succeeds. */
  onSuccess?: (result: TResult) => void;
  /** Optional hook invoked when a live run settles in an error state. */
  onError?: (formatted: string, err: unknown) => void;
}

export type RecoverableRunResult<TResult> =
  | { ok: true; value: TResult }
  | { ok: false; error: string; cancelled?: boolean };

export interface RecoverableAction<TArgs extends unknown[], TResult> {
  readonly status: RecoverableStatus;
  readonly error: string | null;
  readonly visibleError: string | null;
  readonly busy: boolean;
  readonly retrying: boolean;
  readonly exhausted: boolean;
  readonly dismissed: boolean;
  readonly retriesDone: number;
  readonly maxRetries: number;
  /** Executes the wrapped async action with optional bounded retries. */
  run: (...args: TArgs) => Promise<RecoverableRunResult<TResult>>;
  /** Re-runs the most recent invocation immediately, clearing any dismissed state. */
  retry: () => Promise<RecoverableRunResult<TResult>>;
  /** Hides the current error banner while keeping the fault recorded in Diagnostics. */
  dismiss: () => void;
  /** Cancels any pending retry timer and resets state back to `"idle"`. */
  clear: () => void;
  /** Cancels any in-flight run and pending retry timer without clearing settled state. */
  cancel: () => void;
  /** Lifecycle cleanup hook for `onDestroy` / `onMount` teardown. */
  dispose: () => void;
}

/**
 * Opens the Diagnostics overlay without unmounting the active view, so unsaved
 * composer drafts and settings inputs stay intact.
 */
export function openDiagnostics(): void {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent("gitpulse:diagnostics"));
  }
}

function clampRetries(value: number | undefined): number {
  if (!value || !Number.isFinite(value) || value <= 0) return 0;
  return Math.min(Math.floor(value), MAX_AUTO_RETRIES);
}

/**
 * Shared resilience controller for panel async operations.
 *
 * Wraps an async call with:
 * - Sanitized error formatting and Diagnostics recording via `reportPanelError`
 * - Optional bounded automatic retries (`<= 2` attempts, default `500ms` / `1500ms`)
 *   reserved for idempotent read and init operations
 * - Safe timer cancellation and stale-completion guards on supersede or unmount
 */
export function createRecoverableAction<TArgs extends unknown[], TResult>(
  fn: (...args: TArgs) => Promise<TResult>,
  options: RecoverableActionOptions<TResult>,
): RecoverableAction<TArgs, TResult> {
  const maxRetries = clampRetries(options.retry?.maxRetries);
  const delaysMs = options.retry?.delaysMs ?? DEFAULT_RETRY_DELAYS_MS;
  const shouldRetry = options.retry?.shouldRetry ?? (() => true);
  const report = options.report ?? reportPanelError;
  const severity = options.severity;

  let status = $state<RecoverableStatus>("idle");
  let error = $state<string | null>(null);
  let retriesDone = $state(0);
  let dismissed = $state(false);

  let runToken = 0;
  let timerId: ReturnType<typeof setTimeout> | null = null;
  let pendingTimerResolve: (() => void) | null = null;
  let lastArgs: TArgs | null = null;
  let hasLastArgs = false;

  function clearPendingTimer() {
    if (timerId !== null) {
      clearTimeout(timerId);
      timerId = null;
    }
    if (pendingTimerResolve) {
      const resolve = pendingTimerResolve;
      pendingTimerResolve = null;
      resolve();
    }
  }

  function waitForDelay(ms: number, token: number): Promise<boolean> {
    return new Promise<boolean>((resolve) => {
      if (token !== runToken) {
        resolve(false);
        return;
      }
      pendingTimerResolve = () => resolve(false);
      timerId = setTimeout(() => {
        timerId = null;
        pendingTimerResolve = null;
        resolve(token === runToken);
      }, ms);
    });
  }

  function cancel() {
    runToken += 1;
    clearPendingTimer();
    if (status === "running" || status === "retrying") {
      status = error ? "error" : "idle";
    }
  }

  function clear() {
    runToken += 1;
    clearPendingTimer();
    status = "idle";
    error = null;
    retriesDone = 0;
    dismissed = false;
  }

  function dismiss() {
    dismissed = true;
  }

  async function run(...args: TArgs): Promise<RecoverableRunResult<TResult>> {
    lastArgs = args;
    hasLastArgs = true;
    const token = ++runToken;
    clearPendingTimer();

    status = "running";
    error = null;
    retriesDone = 0;
    dismissed = false;

    for (let attempt = 0; attempt <= maxRetries; attempt++) {
      if (token !== runToken) {
        return { ok: false, error: "", cancelled: true };
      }

      try {
        const value = await fn(...args);
        if (token !== runToken) {
          return { ok: false, error: "", cancelled: true };
        }
        status = "succeeded";
        error = null;
        retriesDone = 0;
        options.onSuccess?.(value);
        return { ok: true, value };
      } catch (err: unknown) {
        if (token !== runToken) {
          return { ok: false, error: "", cancelled: true };
        }

        const nextRetry = attempt + 1;
        if (nextRetry <= maxRetries && shouldRetry(err, nextRetry)) {
          retriesDone = nextRetry;
          status = "retrying";
          const delay = delaysMs[attempt] ?? delaysMs[delaysMs.length - 1] ?? DEFAULT_RETRY_DELAYS_MS[1];
          const stillLive = await waitForDelay(delay, token);
          if (!stillLive || token !== runToken) {
            return { ok: false, error: "", cancelled: true };
          }
          continue;
        }

        const formatted = report(options.source, err, severity ? { severity } : undefined);
        if (token !== runToken) {
          return { ok: false, error: "", cancelled: true };
        }
        error = formatted;
        status = "error";
        options.onError?.(formatted, err);
        return { ok: false, error: formatted };
      }
    }

    return { ok: false, error: error ?? "Unknown error" };
  }

  async function retry(): Promise<RecoverableRunResult<TResult>> {
    if (!hasLastArgs) {
      return run(...([] as unknown as TArgs));
    }
    return run(...(lastArgs as TArgs));
  }

  return {
    get status() {
      return status;
    },
    get error() {
      return error;
    },
    get visibleError() {
      return dismissed ? null : error;
    },
    get busy() {
      return status === "running" || status === "retrying";
    },
    get retrying() {
      return status === "retrying";
    },
    get exhausted() {
      return status === "error" && maxRetries > 0 && retriesDone >= maxRetries;
    },
    get dismissed() {
      return dismissed;
    },
    get retriesDone() {
      return retriesDone;
    },
    get maxRetries() {
      return maxRetries;
    },
    run,
    retry,
    dismiss,
    clear,
    cancel,
    dispose: cancel,
  };
}
