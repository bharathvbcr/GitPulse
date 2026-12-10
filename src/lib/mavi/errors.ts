/**
 * Centralized Mavi error model and formatting helper.
 *
 * Every user-facing Mavi failure flows through `formatMaviError` (for structured
 * error cards with retry/diagnostics actions) or `describeError` (for inline
 * strings and toasts). Both delegate to `formatError` / `reportPanelError`, so
 * JavaScript runtime faults are replaced with `INTERNAL_ERROR_COPY` and logged
 * once to Diagnostics instead of leaking raw stack/property errors into the UI.
 */
import { reportPanelError, type ReporterOptions } from "../diagnostics/report";
import { describeFailure, type FailureAction } from "../ui/copy/describeFailure";
import { isProgrammingError } from "../ui/formatError";

export type MaviErrorScope = "host" | "replay" | "send" | "diff" | "summary" | "action";

export interface MaviError {
  readonly scope: MaviErrorScope;
  readonly headline: string;
  readonly detail?: string;
  readonly retryable: boolean;
  readonly isInternalFault: boolean;
  readonly occurredAt: number;
}

export interface FormatMaviErrorOptions extends ReporterOptions {
  /** Override whether the notice offers a `Try again` action. */
  readonly retryable?: boolean;
  /** Maximum characters for the flattened one-line detail. */
  readonly maxDetailChars?: number;
}

const DEFAULT_RETRYABLE_SCOPES: ReadonlySet<MaviErrorScope> = new Set(["host", "replay", "diff"]);

/**
 * Formats an unknown thrown/rejected value into a structured `MaviError`,
 * reporting it once to Diagnostics under the `"mavi"` panel source.
 */
export function formatMaviError(
  scope: MaviErrorScope,
  action: FailureAction,
  err: unknown,
  opts: FormatMaviErrorOptions = {},
): MaviError {
  const isInternalFault = isProgrammingError(err);
  // Report first so `reportPanelError` records the raw error once in
  // Diagnostics and marks programming errors recorded before `describeFailure`
  // formats the display copy.
  const reported = reportPanelError("mavi", err, {
    severity: opts.severity ?? (isInternalFault ? "error" : "warning"),
  });
  const copy = describeFailure(action, isInternalFault ? err : reported, {
    maxDetailChars: opts.maxDetailChars,
  });
  return {
    scope,
    headline: copy.headline,
    ...(copy.detail ? { detail: copy.detail } : {}),
    retryable: opts.retryable ?? DEFAULT_RETRYABLE_SCOPES.has(scope),
    isInternalFault,
    occurredAt: Date.now(),
  };
}

/** Dispatches the app-wide event that opens the Diagnostics modal. */
export function openMaviDiagnostics(): void {
  if (typeof window !== "undefined") {
    window.dispatchEvent(new CustomEvent("gitpulse:diagnostics"));
  }
}
