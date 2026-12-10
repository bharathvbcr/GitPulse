import type { EffectiveIsolation } from "../isolation/types";
import type { PolicyVerdict } from "../stores/harnessStore";

/**
 * Wire shape of `crate::terminal::TerminalRunResult`.
 *
 * Declared once. This interface previously existed three times — twice as a
 * named interface (`TerminalRunResult` in CoverageViewer, `TerminalRunResponse`
 * in TerminalPanel) and once inlined anonymously at HealthPanel's `invoke`
 * call — so a backend field rename could reach the UI as `undefined` in one
 * panel and be caught in none of them. `scripts/check-coverage-types.mjs`
 * checks this declaration against the Rust struct in both directions.
 */
/** One throttled chunk of live stdout/stderr emitted by `cmd_manvi_run_action`. */
export interface ManviActionOutputChunk {
  stream: string;
  text: string;
}

export interface TerminalRunResult {
  command: string;
  gated: boolean;
  policy?: PolicyVerdict | null;
  timed_out: boolean;
  cancelled: boolean;
  exit_code: number | null;
  stdout_tail: string;
  stderr_tail: string;
  truncated: boolean;
  /**
   * Why the tails are a prefix, when they are. Rendered instead of a guess:
   * "we stopped at the display budget" and "we never finished reading the
   * stream" are different facts, and one sentence for both asserts a cause
   * the UI cannot know.
   */
  truncation_reason: string | null;
  duration_ms: number;
}

/** A command succeeded only if it ran to completion and exited 0. */
export function runPassed(res: TerminalRunResult): boolean {
  return !res.timed_out && !res.cancelled && res.exit_code === 0;
}

function stream(value: unknown): string {
  return typeof value === "string" ? value.trim() : "";
}

function formatDuration(ms: unknown): string {
  if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) return "an unknown time";
  if (ms < 1000) return `${Math.round(ms)}ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(1)}s`;
  const minutes = Math.floor(seconds / 60);
  return `${minutes}m${Math.round(seconds - minutes * 60)}s`;
}

/**
 * A single line naming what happened, for the status row.
 *
 * Deliberately separate from {@link formatRunDetail}: one field was being
 * asked to be both a one-line teaser and a complete diagnostic, and could not
 * be both — labelling the streams in the detail would have reduced the row to
 * the word "stderr:".
 */
export function formatRunSummary(res: TerminalRunResult): string {
  if (res.cancelled) return `Stopped after ${formatDuration(res.duration_ms)}.`;
  if (res.timed_out) return `Timed out after ${formatDuration(res.duration_ms)} and was killed.`;
  const err = stream(res.stderr_tail);
  const out = stream(res.stdout_tail);
  if (!runPassed(res)) {
    const cause = failureLine(err, out);
    if (cause) return cause;
  }
  const firstLine = (text: string) => lines(text).find((line) => line.trim())?.trim() ?? "";
  const first = firstLine(err) || firstLine(out);
  if (first) return clampLine(first);
  return runPassed(res)
    ? "Command completed (exit 0)"
    : `Command failed (exit ${res.exit_code ?? "?"})`;
}

const MAX_SUMMARY_CHARS = 400;
const ANSI_ESCAPE = /\u001b\[[0-9;?]*[ -/]*[@-~]/g;

function lines(text: string): string[] {
  return text.replace(ANSI_ESCAPE, "").split(/\r?\n/);
}

function clampLine(line: string): string {
  return line.length <= MAX_SUMMARY_CHARS ? line : `${line.slice(0, MAX_SUMMARY_CHARS)}…`;
}

/**
 * Lines a failing build prints that name nothing: progress, advisories, and
 * the package header Go prints above its real error. The first line of a
 * failed run's output is very often one of these — `cargo llvm-cov` opens
 * with `info: … setting cfg(coverage)`, `go test` with `# <package>` — and
 * the status row used to show exactly that line in place of the cause.
 */
const NOISE_LINE = [
  /^(info|warning|warn|note|help|hint)(\[[^\]]*\])?:/i,
  /^#\s/,
  /^(Compiling|Checking|Running|Finished|Downloading|Downloaded|Updating|Locking|Blocking|Fresh|Documenting|Installing|Installed|Resolving|Fetching|Building)\b/,
  /^\d+\s*\|/,
];

/**
 * rustc (and similar) diagnostic chrome: a file pointer, a gutter bar, or a
 * `= note:` continuation. These are prefix checks rather than one regular
 * expression, because a pattern written as `-->` is an HTML-comment closer
 * to a scanner and this filter is only discarding compiler chrome.
 */
function isDiagnosticChrome(line: string): boolean {
  if (line.startsWith("-->") || line.startsWith("|")) return true;
  return line.startsWith("=") && (line.length === 1 || /\s/.test(line.charAt(1)));
}

/** A line stating the cause: compiler, linker, runtime or test-runner error. */
const CAUSE_LINE = [
  /^error(\[[A-Z]*\d+\])?:/i,
  /^fatal( error)?:/i,
  /^Undefined symbols\b/,
  /^ld(\.lld)?: /,
  /^[\w./-]+:\d+(:\d+)?: (fatal )?error\b/i,
  /^([A-Z][A-Za-z]*)?(Error|Exception): /,
  /^E\s{2,}\S/,
  /\bpanicked at\b/,
  /: command not found$/,
  /\bcannot find (module|package)\b/i,
];

/** A line stating that something failed without saying why. */
const VERDICT_LINE = [/^FAIL\b/, /^--- FAIL\b/, /\[build failed\]/, /\bfailed\b/i, /\berror\b/i];

/**
 * The line of a failed run's output that says why it failed.
 *
 * A cause outranks a verdict ("ld: symbol(s) not found" over "FAIL … [build
 * failed]"), and a cause that is a complete sentence outranks one that only
 * introduces a list ("Undefined symbols for architecture arm64:"). Falls back
 * to the first line that is not progress noise, then to nothing, so the
 * caller's own fallback still applies.
 */
function failureLine(err: string, out: string): string {
  const candidates = [...lines(err), ...lines(out)].map((line) => line.trim()).filter(Boolean);
  const signal = candidates.filter(
    (line) => !isDiagnosticChrome(line) && !NOISE_LINE.some((pattern) => pattern.test(line)),
  );
  const causes = signal.filter((line) => CAUSE_LINE.some((pattern) => pattern.test(line)));
  const pick =
    causes.find((line) => !line.endsWith(":")) ??
    causes[0] ??
    signal.find((line) => VERDICT_LINE.some((pattern) => pattern.test(line))) ??
    signal[0] ??
    "";
  return pick ? clampLine(pick) : "";
}

/**
 * Everything the run told us, for the copied diagnostics.
 *
 * The rule this enforces is that **no captured stream is ever discarded**.
 * Three call sites previously built this detail as
 * `res.stderr_tail || res.stdout_tail`, so a non-empty stderr shadowed stdout
 * entirely. On the user's own Manvi repository that threw away the answer:
 * pytest wrote one near-content-free line to stderr ("mainloop: caught
 * unexpected SystemExit!") and 348 lines to stdout, ending in the file and
 * line number that caused it (`bench/stress_test.py:944`, `SystemExit: 0`,
 * "no tests ran"). Only the useless line survived, three times over.
 *
 * A timeout kept nothing at all — the longest-running failure yielded the
 * least information, when a partial log is exactly what a hung build needs.
 * Both streams are now kept in that case too.
 */
export function formatRunDetail(res: TerminalRunResult): string {
  const out = stream(res.stdout_tail);
  const err = stream(res.stderr_tail);
  const parts: string[] = [];

  if (res.cancelled || res.timed_out) parts.push(formatRunSummary(res));

  if (out && err) {
    // Both present: label them, because an unlabelled concatenation of two
    // streams reads as one confusing log.
    parts.push(`stderr:\n${err}`, `stdout:\n${out}`);
  } else if (err) {
    parts.push(err);
  } else if (out) {
    parts.push(out);
  } else if (res.cancelled) {
    parts.push("No output was captured before it was stopped.");
  } else if (!res.timed_out) {
    parts.push(
      runPassed(res)
        ? "Command completed (exit 0)"
        : `Command failed (exit ${res.exit_code ?? "?"}) and produced no output.`,
    );
  } else {
    parts.push("No output was captured before the timeout.");
  }

  // A clipped tail presented as the whole log is the same lie as a capped scan
  // presented as full coverage.
  if (res.truncated) parts.push("(output clipped)");
  return parts.join("\n");
}

/** The spawn acknowledgement: which session was started, and where. */
export interface TerminalSpawned {
  id: string;
  shell: string;
  cwd: string;
  /** The isolation the session runs under; absent for a session started without any. */
  isolation?: EffectiveIsolation;
  /** Monotonic `Ring::written` byte counter at the end of attach replay (or 0 on fresh spawn). */
  written_offset?: number;
  /** Exact bytes delivered in the attach replay (after stripping cursor queries). */
  replayed_bytes?: number;
  /** True when attach accepted `sinceOffset` and replayed only unseen delta bytes. */
  delta_replayed?: boolean;
}

/**
 * A live PTY as `cmd_terminal_sessions` lists it. What a reloaded page needs
 * to count, name and take over the sessions the page before it started.
 */
export interface TerminalListing {
  id: string;
  shell: string;
  cwd: string;
  repo: string;
  launcher: string | null;
  run_id: string | null;
  detached: boolean;
  /** Its terminal has closed but its process has not been reaped; it can be stopped, not shown. */
  ending?: boolean;
  /** Parent session id when spawned as an Option A child session. */
  parent_session_id?: string;
  /** Live or user-named session title, when recorded by the host or durable ledger. */
  title?: string;
  /** Optional parent-scoped alias assigned at orchestrated spawn/grant time. */
  name?: string;
  /**
   * Milliseconds since its terminal last printed, when the host that holds the
   * PTY can say. Absent is unknown, never quiet.
   */
  quiet_ms?: number | null;
  /** Spared by batch closes, Stop children, agent closes and the load governor. Absent is not protected. */
  protected?: boolean;
  /**
   * The isolation the session runs under, as its spawn reported it. Absent for
   * a session started without isolation, and from an older terminal host:
   * absent claims nothing.
   */
  isolation?: EffectiveIsolation;
}

/**
 * What a live session is running and where, read once on request
 * (`cmd_terminal_context`). Every field can be unknown: the OS may decline to
 * describe a process, and unknown is never read as idle or as the root.
 */
export interface TerminalContext {
  process: string | null;
  /**
   * Which agent CLI holds the foreground ("claude", "codex", "antigravity", ...),
   * classified by the backend from its executable, or absent/null for anything
   * else. `process` cannot say this: Claude Code runs as a version-named binary.
   */
  agent?: string | null;
  /** A job other than the session's own process holds the foreground. */
  busy: boolean | null;
  /** The shell has a job left under it, foreground or not (`cmd &`, a `^Z`'d editor). */
  jobs?: boolean | null;
  cwd: string | null;
  /** `cwd` relative to the repository root (`""` is the root), or null outside it. */
  repo_dir: string | null;
}

/** Sent once when a session ends. Unknown exit status is null; signals and transport failures are separate. */
export interface TerminalExitPayload {
  id: string;
  exit_code: number | null;
  signal: string;
  error: string | null;
  /** False when the native host could not confirm process termination. */
  reaped: boolean;
  /**
   * GitPulse ended it: a Close (from the tab or from Sessions), the app's
   * shutdown, or the reader stopping a session it could not serve (then
   * `error` says why). False for the program's own end or a signal from
   * outside. Mirrors `terminal::TerminalExitPayload::ended_by_gitpulse`.
   */
  ended_by_gitpulse: boolean;
}

/**
 * Companion plan/task artifact read for an active Antigravity session
 * (`cmd_terminal_read_agent_artifact`). Mirrors `terminal::AgentArtifactRead`.
 */
export interface AgentArtifactRead {
  title: string;
  absolute_path: string;
  repo_relative_path: string | null;
  content: string;
}
