/**
 * What a terminal tab needs to know to be a window onto a remote runner
 * (docs/remote-runners.md sections 3 and 5). Frontend-only: nothing here crosses
 * the IPC boundary, so `scripts/check-coverage-types.mjs` has nothing to pin.
 *
 * A runner tab is the ordinary terminal view with a runner mode, not a second
 * terminal: its output is written by a program on another machine, so the view
 * turns the handlers that act on the sequences a program can write (OSC 7, 133,
 * 7501) off, and says so on the tab.
 */

/** The agent CLIs a runner runs (`runner::launch::LAUNCHERS`); a subset of the app's own launchers. */
export const RUNNER_LAUNCHERS = ["claude", "codex"] as const;
export type RunnerLauncher = (typeof RUNNER_LAUNCHERS)[number];

/**
 * The only permission modes a runner runs. `bypass`, `preapproved` and
 * `auto_review` approve without asking, and GitPulse's command gate does not
 * run on a runner, so Rust refuses them (`mode_not_allowed_remotely`). They are
 * never offered, so a refusal is not how a person finds out.
 */
export const RUNNER_MODES = ["inspect", "ask", "edit"] as const;
export type RunnerMode = (typeof RUNNER_MODES)[number];

export function isRunnerLauncher(value: unknown): value is RunnerLauncher {
  return RUNNER_LAUNCHERS.some((launcher) => launcher === value);
}

export function isRunnerMode(value: unknown): value is RunnerMode {
  return RUNNER_MODES.some((mode) => mode === value);
}

/**
 * Which command opens the tab. A start moves the work and starts the agent; a
 * reconnect only attaches (`tmux attach-session`, which cannot create a
 * session, so it can never send the prompt a second time).
 */
export type RunnerTabSpec =
  | {
      kind: "start";
      runnerId: string;
      /** The runner's label, shown on the tab. */
      label: string;
      launcher: RunnerLauncher;
      mode: RunnerMode;
      prompt: string | null;
      /**
       * The prepared task attempt this session runs. Rust takes the checkout,
       * agent, mode and brief from the attempt, so `prompt` is null with it.
       */
      attemptId?: string;
      /**
       * Optional named Mac Claude sign-in account for this start, on a host
       * that uses the Mac's sign-in; null/absent uses the host's own setting.
       */
      signinAccount?: string | null;
    }
  | { kind: "reconnect"; sessionId: string; label: string; launcher: RunnerLauncher };

/**
 * How long a runner tab waits for its start or its attach before it says it is
 * late (`startWatchdogMs`). A start pushes the work over ssh first, which for a
 * first push of a large repository is minutes; an attach is one ssh round trip
 * after Rust has asked the runner whether the session is still there.
 */
export const RUNNER_START_WATCHDOG_MS = 10 * 60_000;
export const RUNNER_ATTACH_WATCHDOG_MS = 60_000;

/** The word on the tab. */
export const UNGATED_WORD = "remote · ungated";

/** Section 5's wording, with the runner named. */
export function ungatedNotice(label: string): string {
  return `Waylode's command gate, collision guard and notifications do not run on ${label}; only the agent's own permission mode applies.`;
}

/** What closing a runner tab does, said before it happens. */
export function detachNotice(label: string): string {
  return `Closing this tab only detaches from ${label}. The session keeps running there; stop it from Fleet → Machines.`;
}

const MARK_KEY = "gitpulse.runnerTabs.v1";
const MAX_MARKS = 64;
const marks = new Map<string, string>();
let loaded = false;

function load(): void {
  if (loaded) return;
  loaded = true;
  try {
    const raw: unknown = JSON.parse(globalThis.sessionStorage?.getItem(MARK_KEY) ?? "{}");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return;
    for (const [id, label] of Object.entries(raw)) {
      if (typeof label === "string" && marks.size < MAX_MARKS) marks.set(id, label);
    }
  } catch {
    /* storage unavailable or unreadable: the marks of this page's own tabs still hold */
  }
}

function save(): void {
  try {
    globalThis.sessionStorage?.setItem(MARK_KEY, JSON.stringify(Object.fromEntries(marks)));
  } catch {
    /* storage unavailable */
  }
}

/**
 * Remembers that the PTY `ptyId` is a window onto a runner.
 *
 * Rust's session listing names the runner (`TerminalListing.runner`, read from
 * the session ledger, which survives an app restart), and the page marks every
 * listed runner PTY here before a tab can take it over, so the listing is the
 * source. The view also marks the PTY it started, which covers a webview reload
 * between the start and the next listing. A mark only ever ADDS runner mode: no
 * path treats a missing mark as proof that a PTY is local.
 */
export function markRunnerPty(ptyId: string, label: string): void {
  load();
  marks.delete(ptyId);
  marks.set(ptyId, label);
  while (marks.size > MAX_MARKS) {
    const oldest = marks.keys().next();
    if (oldest.done) break;
    marks.delete(oldest.value);
  }
  save();
}

/** The runner label of a PTY marked as a window onto one, or null for any other session. */
export function runnerLabelOfPty(ptyId: string | null | undefined): string | null {
  if (!ptyId) return null;
  load();
  return marks.get(ptyId) ?? null;
}

/**
 * The runner a tab is a window onto, or null: the tab's own spec, or the mark on
 * the PTY it took over after a reload. The dock asks this, never `tab.runner`
 * alone, so a taken-over runner tab is treated as the runner tab it is.
 */
export function runnerLabelOfTab(tab: { runner?: RunnerTabSpec; attachSessionId?: string }): string | null {
  return tab.runner?.label ?? runnerLabelOfPty(tab.attachSessionId);
}
