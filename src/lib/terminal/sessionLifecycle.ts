// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mergeTerminalNotice, type PtyBus, type TerminalExitEvent } from "./ptyBus";
import type { TerminalSpawned } from "./runResult";
import {
  CLOSE_SLOW_NOTICE, CONTEXT_READ_MS, CONTROL_QUICK_MS, INPUT_HARD_MS, KEEP_MS, KILL_HARD_MS, KILL_SOFT_MS, RENDERER_DRAIN_MS,
  TerminalTimeoutError, createTerminalInput, sessionIsGone, terminalDeadline, type DeadlineClock,
} from "./inputQueue";
import { SessionCapacityError, type createSessionRegistry } from "./sessionRegistry";
import { TASK_TERMINAL_STARTING, TERMINAL_ATTACH_SLOW } from "./sessionMessages";
import type { LauncherKind } from "./tabs";
import type { SessionEnding } from "./sessionContext";
import { describeError } from "../ui/copy/describeFailure";
import { protectedSkipOf, type KillOrigin } from "./killOrigin";
import { readIpcError } from "../ipc/invoke";
import { terminalResizeLog, type ResizeCause, type ResizeLog } from "./resizeLog";

type Slot = ReturnType<ReturnType<typeof createSessionRegistry>["reserve"]>;

/**
 * What the latest start did: a process is `started`; `deferred` when every
 * slot was taken and the tab took the refusal back to retry later; `failed`
 * otherwise, with the reason shown in the tab.
 */
export type LaunchOutcome = "started" | "deferred" | "failed";

export interface SessionTransport {
  spawn(): Promise<TerminalSpawned>;
  write(id: string, data: string, binary: boolean): Promise<void>;
  resize(id: string, rows: number, cols: number): Promise<void>;
  /** `origin` is sent only when a caller named one; absent is `unspecified` (a direct close). */
  kill(id: string, origin?: KillOrigin): Promise<void>;
  /**
   * Leave the process running with no view (`cmd_terminal_detach`). Resolves
   * whether there was a live session to keep.
   */
  detach(id: string): Promise<boolean>;
}
export interface SessionHooks {
  state(status: "starting" | "running" | "exited" | "error", message?: string): void;
  started(session: TerminalSpawned): void;
  /**
   * One message of output, whose length is exactly the credit Rust reserved for it.
   * `replay` (passed only when true) marks what a taken-over session already
   * printed: the ring it kept for this view, delivered as the subscription opens.
   * It is history, not activity, so it must not mark a tab unread.
   */
  output(bytes: Uint8Array, id: string, replay?: boolean): void;
  exit(event: TerminalExitEvent): void;
  reset(): void | Promise<void>;
  warning(message: string): void;
  /**
   * Typed input is queued behind a send the backend has not answered yet. Called
   * with the notice, and with null when that send settles. Not a warning: it
   * retracts itself and must not clear one the view is showing for another
   * reason.
   */
  slow?(message: string | null): void;
  /**
   * Output was skipped for this view, or is about to be replayed into it
   * (`terminal-loss`). What it had painted may end mid escape sequence; the view must leave that sequence before
   * the next chunk, or the emulator can swallow what follows.
   */
  skipped?(): void;
  /** This tab now holds a session slot; called once per slot taken. */
  admitted?(): void;
  /**
   * A close GitPulse made (the user's Close, a restart, an idle shell's view
   * going away) was acknowledged: the process is gone. Called even when the
   * view is already gone, because what the process left behind is not the
   * view's. The exit event of the same close may arrive first, or never.
   */
  closed?(): void;
  /**
   * Every session slot was taken when this tab asked for one. Return true to
   * take the refusal back — the tab will be retried later, so nothing is
   * shown — or false to have it reported as the tab's error.
   */
  refused?(message: string): boolean;
  /**
   * The backend refused to start the session because the repository is not
   * trusted (`repository_trust_required`), called right after the error state.
   * `path` is the checkout the refusal names, or null when it named none. The
   * kind decides this, never the message; the view offers the trust prompt.
   */
  trustRefused?(path: string | null): void;
  /**
   * The backend refused to start an agent session because preflight blocked
   * the launch (`preflight_blocked`). The view offers an explicit override path.
   */
  preflightRefused?(message: string): void;
}

/** What a view does for `reattach`. */
export interface ReattachSteps {
  /** Every acknowledgement sent so far has been answered: the host refuses one that comes after the detach. */
  settled(): Promise<void>;
  /** Whether the host lists the session, and so can hand it back. */
  holds(id: string): Promise<boolean>;
  /** `cmd_terminal_attach`. */
  attach(id: string): Promise<TerminalSpawned>;
}

/** One canonical owner of a tab's native process, even after its view is gone. */
export function createSessionLifecycle(options: {
  key: string;
  repoPath: string;
  /** See `TerminalSessionRecord.checkout`. */
  checkout?: string;
  label: string;
  /** See `TerminalSessionRecord.launcher`. */
  launcher?: LauncherKind;
  /** See `TerminalSessionRecord.customLauncher`. */
  customLauncher?: boolean;
  bus: PtyBus;
  registry: ReturnType<typeof createSessionRegistry>;
  transport: SessionTransport;
  hooks: SessionHooks;
  /** Native spawn reconnects this durable attempt; it can never create a successor. */
  singleAttempt?: boolean;
  /**
   * True when this start attaches to an already-running backend PTY rather than
   * spawning a new process, so the registry adopts it without double-counting
   * against the session ceiling.
   */
  adopting?: () => boolean;
  /** Panel-owned "bring this tab on screen"; see `TerminalSessionRecord.reveal`. */
  reveal?: () => void;
  /** Panel-owned question before a close, and before a restart that ends a live process; see `TerminalSessionRecord.confirmClose`. */
  confirmClose?: (ending?: SessionEnding) => Promise<boolean>;
  /** See `TerminalSessionRecord.title`, `.taskRunId` and `.continuesRunId`. */
  title?: string;
  taskRunId?: string;
  continuesRunId?: string;
  parentSessionId?: string;
  childAlias?: string;
  /**
   * Whether this session is positively idle — a plain shell at its prompt —
   * so a view going away may end it. Anything else, including "could not
   * tell", keeps the process. Absent: every session is kept.
   */
  idle?: (sessionId: string) => Promise<boolean>;
  /**
   * Prepares the Sessions record a still-running process becomes when its
   * view goes away. Called while this lifecycle still owns the slot; the
   * returned adopter takes the slot over synchronously after the host has
   * detached the session (`detachedSessions.keepDetached`). Null, a throw,
   * or absent: this lifecycle stays the owner, listed and stoppable.
   */
  keep?: (sessionId: string) => Promise<((slot: Slot) => void) | null>;
  /** The page's sense of time for every deadline here; absent, the real one. A test seam. */
  clock?: DeadlineClock;
  /** Where each resize sent to the backend is recorded; absent, the app-wide log. */
  resizeLog?: ResizeLog;
  /** Which renderer draws this session now, for the resize log. */
  renderer?: () => string;
}) {
  const { bus, registry, transport, hooks } = options;
  let id: string | null = null;
  let disposed = false;
  let starting: Promise<void> | null = null;
  /** Whether the start under way takes over a session that was already running. */
  let attaching = false;
  let restarting: Promise<LaunchOutcome> | null = null;
  let closing: Promise<void> | null = null;
  let subscription: (() => void) | null = null;
  let slot: ReturnType<typeof registry.reserve> | null = null;
  let input: ReturnType<typeof createTerminalInput> | null = null;
  let pendingSize: { rows: number; cols: number; cause: ResizeCause } | null = null;
  /** The size last sent to the backend, for the log's `from`. */
  let sentSize: { rows: number; cols: number } | null = null;
  const resizeLog = options.resizeLog ?? terminalResizeLog;
  let resizing = false;
  /** A resize failure was already reported and none has succeeded since. */
  let resizeWarned = false;
  let attemptEnded = false;
  /** Output kept back while `reattach` decides who shows it. */
  let held: Uint8Array[] | null = null;
  /** What the latest launch did; what `restart` resolves with. */
  let lastLaunch: LaunchOutcome = "failed";
  /** Banner text already shown. A later clean exit must not drop it. */
  let shownError: string | null = null;
  /**
   * Output that was lost on this process. A new process clears it. Closing,
   * or reconnecting this same process, must not.
   */
  let lossNotice: string | null = null;
  let currentTitle: string | undefined = options.title;
  let currentPlacement: {
    isActive: boolean;
    splitSlot: number | null;
    attention: string | null;
  } = {
    isActive: false,
    splitSlot: null,
    attention: null,
  };

  function state(status: "starting" | "running" | "exited" | "error", message?: string) {
    if (status === "starting" || status === "running") shownError = null;
    else if (status === "error") shownError = mergeTerminalNotice(shownError, message ?? null);
    // Publish the whole notice. A second loss must not hide the one already shown,
    // and a transport failure must not hide output that was already lost.
    const published = status === "error" ? mergeTerminalNotice(shownError, lossNotice) : message;
    slot?.update(published ?? status);
    if (!disposed) hooks.state(status, published ?? undefined);
  }
  function release() {
    input?.dispose(); input = null;
    subscription?.(); subscription = null;
    slot?.release(); slot = null;
    id = null;
    resizeWarned = false;
  }
  /** Tells the view when a failed start was a trust or preflight refusal, by its kind. */
  function noteTrustRefusal(error: unknown) {
    const refusal = readIpcError(error);
    if (!refusal || disposed) return;
    if (refusal.kind === "repository_trust_required") {
      const detail = refusal.detail;
      const named = detail && typeof detail === "object" ? (detail as { path?: unknown }).path : undefined;
      hooks.trustRefused?.(typeof named === "string" && named ? named : null);
    } else if (refusal.kind === "preflight_blocked") {
      hooks.preflightRefused?.(refusal.message);
    }
  }
  function fail(message: string, retain = false) {
    input?.dispose();
    // Retained failures describe bytes that are already gone. Reconnecting
    // this process does not bring them back.
    if (retain) lossNotice = mergeTerminalNotice(lossNotice, message);
    state("error", message);
  }
  /** The input queue for the live process `sessionId`; one owner, so a refused close can put it back. */
  function openInput(sessionId: string) {
    return createTerminalInput((data, binary) => transport.write(sessionId, data, binary), (message, fatal) => {
      if (fatal) fail(message);
      else if (!disposed) hooks.warning(message);
    }, { clock: options.clock, onSlow: (message) => { if (!disposed || message === null) hooks.slow?.(message); } });
  }
  async function closeCurrent(origin?: KillOrigin) {
    if (closing) return closing;
    const target = id;
    if (!target) { release(); return; }
    input?.dispose();
    const notice = mergeTerminalNotice(shownError, lossNotice);
    slot?.update(notice ?? "closing");
    // The bounds and the reason for each are in `inputQueue.ts` (KILL_HARD_MS).
    // A close is something the user is watching, so a slow one is said, in
    // the view and in Sessions, and retracted when it settles. A window nobody
    // can see does not count against it: the failure it would report, "Close
    // failed", could not be seen either, and the kill lands regardless.
    closing = terminalDeadline(origin ? transport.kill(target, origin) : transport.kill(target), KILL_HARD_MS, "Closing terminal", {
      clock: options.clock,
      pauseWhileHidden: true,
      softMs: KILL_SOFT_MS,
      onSlow: (slow) => {
        if (id === target) slot?.update(slow ? CLOSE_SLOW_NOTICE : notice ?? "closing");
        if (!disposed || !slow) hooks.slow?.(slow ? CLOSE_SLOW_NOTICE : null);
      },
    }).then(() => {
      if (id === target) {
        attemptEnded = true;
        release();
        hooks.closed?.();
        // Kill can finish without a terminal-exit event. A bare "exited"
        // would replace the loss the reader already saw.
        if (!disposed) {
          if (notice) state("error", notice);
          else hooks.state("exited");
        }
      }
    }).catch((error: unknown) => {
      // A protected session spared by a batch route is not a failed close: the
      // process runs on, so the tab keeps its input and says nothing is wrong.
      if (protectedSkipOf(error) !== null) {
        if (id === target && !disposed) {
          input = openInput(target);
          slot?.update(notice ?? "running");
        }
        throw error;
      }
      // Keep the slot and process id: a failed kill is not a closed process.
      state("error", `Close failed; use Sessions to try again. ${describeError(error, "terminal")}`);
      throw error;
    }).finally(() => { closing = null; });
    return closing;
  }
  /** `origin` is the route that asked (`killOrigin.ts`); a caller that names none is a direct close. */
  async function close(origin?: KillOrigin) {
    if (starting) await starting;
    await closeCurrent(origin);
  }
  /**
   * The view is going away and nobody asked to close it: an unmount from a
   * repository tab closing, a pane that crashed, the dock re-hosting its
   * panels. None of those is a reason to end an agent's work. The process is
   * detached and its slot handed to Sessions (`options.keep`); only a session
   * known to be an idle shell is closed, so empty prompts do not pile up.
   * A detach that fails keeps the slot and says so: never a silent kill.
   */
  async function leave() {
    if (starting) await starting;
    if (closing) { await closing; return; }
    const target = id;
    if (!target) { release(); return; }
    let idle = false;
    try {
      idle = options.idle ? await terminalDeadline(options.idle(target), CONTEXT_READ_MS, "Reading terminal context", { clock: options.clock }) : false;
    } catch { idle = false; }
    if (id !== target) return;
    if (idle) { await closeCurrent(); return; }
    let adopt: ((slot: Slot) => void) | null = null;
    try {
      adopt = options.keep ? await terminalDeadline(options.keep(target), KEEP_MS, "Listing terminal", { clock: options.clock }) : null;
    } catch { adopt = null; }
    if (id !== target) return;
    input?.dispose();
    let kept = false;
    try {
      kept = await terminalDeadline(transport.detach(target), CONTROL_QUICK_MS, "Detaching terminal", { clock: options.clock, pauseWhileHidden: true });
    } catch (error) {
      if (id === target) slot?.update(`Still running; its view closed but it couldn't be detached. ${describeError(error, "terminal")}`);
      throw error;
    }
    // Not kept: it had already ended, and its exit (still subscribed) releases.
    if (id !== target || !kept) return;
    const handed = slot;
    if (adopt && handed) {
      try {
        adopt(handed);
        slot = null;
        release();
        return;
      } catch { /* the slot was not taken; this lifecycle keeps it below */ }
    }
    slot?.setPlacement({ isActive: false, splitSlot: null, attention: null });
    slot?.update("Still running — its tab was closed");
  }
  async function launch(reconnect: boolean) {
    lastLaunch = "failed";
    if (disposed || (id && !reconnect)) return;
    let ready: (() => void) | null = null;
    let watchdog: ReturnType<typeof setTimeout> | null = null;
    let timedOut = false;
    attaching = Boolean(options.adopting?.());
    try {
      if (!slot) {
        const record = {
          key: options.key, repoPath: options.repoPath, label: options.label, status: "starting", close,
          ...(options.checkout ? { checkout: options.checkout } : {}),
          ...(options.launcher ? { launcher: options.launcher } : {}),
          ...(options.customLauncher ? { customLauncher: true } : {}),
          reveal: options.reveal, confirmClose: options.confirmClose,
          ...(currentTitle ? { title: currentTitle } : {}),
          ...(currentPlacement.isActive ? { isActive: true } : {}),
          ...(currentPlacement.splitSlot != null ? { splitSlot: currentPlacement.splitSlot } : {}),
          ...(currentPlacement.attention ? { attention: currentPlacement.attention } : {}),
          ...(options.taskRunId ? { taskRunId: options.taskRunId } : {}),
          ...(options.continuesRunId ? { continuesRunId: options.continuesRunId } : {}),
          ...(options.parentSessionId ? { parentSessionId: options.parentSessionId } : {}),
          ...(options.childAlias ? { childAlias: options.childAlias } : {}),
        };
        try {
          slot = options.adopting?.() ? registry.adopt(record) : registry.reserve(record);
        } catch (error) {
          // Every slot is taken. A caller that can wait for one takes the
          // refusal back (nothing started, nothing to report); anyone else
          // sees it as this tab's error, as before.
          if (error instanceof SessionCapacityError && hooks.refused?.(error.message)) {
            lastLaunch = "deferred";
            return;
          }
          throw error;
        }
        hooks.admitted?.();
      }
      state("starting");
      ready = await bus.prepare();
      if (disposed) { release(); return; }
      // Asked before the spawn, which is what takes the pending attach.
      const takingOver = Boolean(options.adopting?.());
      // A timeout is visible, but an unresolved spawn still owns its slot. A
      // retry must not spawn a duplicate, and a late success must be reclaimed.
      // A session taken over was running before this tab: late, it is shown, never ended.
      watchdog = setTimeout(() => {
        timedOut = !options.singleAttempt && !takingOver;
        state("error", options.singleAttempt
          ? TASK_TERMINAL_STARTING
          : takingOver ? TERMINAL_ATTACH_SLOW
          : "Starting terminal timed out; awaiting native cleanup");
      }, 15000);
      const spawned = await transport.spawn();
      clearTimeout(watchdog); watchdog = null;
      if (id && id !== spawned.id) throw new Error("Reconnect returned a different terminal. The existing session remains owned.");
      const reattached = id === spawned.id;
      id = spawned.id;
      // Published before the session can produce anything: a notification that
      // arrives before the registry knows this id has no tab to open.
      slot?.identify(spawned.id);
      slot?.setIsolation(spawned.isolation ?? null);
      if (timedOut) {
        await closeCurrent();
        state("error", "Starting terminal timed out; the late process was closed. Try again to start it.");
        return;
      }
      input?.dispose();
      subscription?.(); subscription = null;
      // The view went away mid-spawn. `dispose` waits for this launch and
      // then decides, so the new process is left for it, not killed here —
      // and it is not shown, typed into or journaled. It is still watched
      // below: its output is acknowledged and its exit releases its slot.
      if (!disposed) {
        input = openInput(spawned.id);
        state("running");
        if (!reattached) {
          // This id belongs to a new process. Its predecessor's loss does not.
          lossNotice = null;
          hooks.started(spawned);
        } else if (lossNotice) state("error", lossNotice);
      }
      lastLaunch = "started";
      listen(spawned.id, takingOver);
    } catch (error) {
      state("error", describeError(error, "terminal"));
      noteTrustRefusal(error);
      if (!id) release();
    } finally {
      if (watchdog !== null) clearTimeout(watchdog);
      attaching = false;
      ready?.();
    }
  }
  /** Hears the live process `sessionId`; `replaying` while the bus hands over what a taken-over one printed before. */
  function listen(sessionId: string, replaying: boolean) {
    // What a taken-over session printed before this view arrived is buffered
    // by the bus and delivered synchronously as the subscription opens.
    subscription = bus.subscribe(sessionId, {
      // Dispose must not swallow output. Rust already reserved these bytes,
      // and kill has not stopped the reader yet — dropping the chunk here
      // leaves that credit outstanding until the stall timeout. The view
      // acknowledges what it can no longer paint. After release(), `id` is
      // null and a late chunk belongs to a session the reader has finished.
      onOutput(bytes) {
        if (id !== sessionId) return;
        if (held) { held.push(bytes); return; }
        if (replaying) hooks.output(bytes, sessionId, true);
        else hooks.output(bytes, sessionId);
      },
      // A lost chunk is not a dead shell. The notice stays up, and the
      // keyboard stays up, until the process itself exits.
      onError(message) {
        if (id !== sessionId) return;
        lossNotice = mergeTerminalNotice(lossNotice, message);
        state("error", message);
      },
      // Output skipped while the view lagged. The process is fine and is
      // still running, so this is a warning, never an error status.
      onNotice(message) {
        if (id !== sessionId || disposed) return;
        hooks.skipped?.();
        hooks.warning(message);
      },
      // Ahead of the replay: what the lost connection cut short must not
      // swallow the start of it. Not after it, which is live output again.
      onScreenReset() {
        if (id !== sessionId || disposed) return;
        hooks.skipped?.();
      },
      onStatus(message) {
        if (id !== sessionId || disposed) return;
        hooks.warning(message);
      },
      onExit(event) {
        if (id !== sessionId) return;
        attemptEnded = true;
        // Nothing will replay the last output of a process that is gone.
        const last = held;
        held = null;
        if (last) for (const bytes of last) hooks.output(bytes, sessionId);
        const error = mergeTerminalNotice(mergeTerminalNotice(event.error, shownError), lossNotice);
        const delivered = error && error !== event.error ? { ...event, error } : event;
        release();
        if (!disposed) { hooks.exit(delivered); hooks.state(error ? "error" : "exited", error ?? undefined); }
      },
    });
    replaying = false;
    // An exit may have been replayed synchronously by subscribe().
    if (!id) { subscription(); subscription = null; }
    else if (!disposed) void resizeLatest();
  }
  /**
   * Has the host show this view its live session again, from the output it
   * keeps, because what the view held is gone. The process never notices.
   * Resolves false when that could not be done: the session has ended, or the
   * host does not list it (`holds`) and so could not give it back.
   *
   * Output that arrives meanwhile is held. The host's replay contains it; if
   * there is no replay, the view gets it after all.
   */
  function reattach(steps: ReattachSteps): Promise<boolean> {
    const target = id;
    if (disposed || closing) return Promise.resolve(false);
    // A start under way has shown nothing yet, so nothing is lost.
    if (starting) return Promise.resolve(true);
    if (!target) return Promise.resolve(false);
    held = [];
    const bounded = <T>(work: Promise<T>, what: string) => terminalDeadline(work, CONTROL_QUICK_MS, what, { clock: options.clock, pauseWhileHidden: true });
    const work = (async () => {
      let detached = false;
      let ready: (() => void) | null = null;
      try {
        await steps.settled();
        if (!(await bounded(steps.holds(target), "Listing terminal")) || id !== target) return false;
        ready = await bus.prepare();
        detached = await bounded(transport.detach(target), "Detaching terminal");
        if (!detached || id !== target) return false;
        // Closed before the attach, so the bus keeps the replay for the new one.
        subscription?.(); subscription = null;
        const spawned = await bounded(steps.attach(target), "Showing terminal again");
        if (spawned.id !== target) throw new Error("A different terminal came back.");
        held = null;
        listen(target, true);
        return true;
      } catch (error) {
        // Still attached: the view goes on with what arrives, and only the past is missing.
        if (id === target && detached) fail(`Couldn't show this terminal's output again; its program is still running. ${describeError(error, "terminal")}`, true);
        return false;
      } finally {
        const kept = held;
        held = null;
        // The host forgot what a detached view owed, so only a view that stayed attached is given these.
        if (kept && !detached && id === target) for (const bytes of kept) hooks.output(bytes, target);
        // Without a view it is still heard: its exit releases the slot.
        if (id === target && !subscription) listen(target, false);
        ready?.();
      }
    })();
    // Closing, restarting and leaving all wait for a start; they wait for this too.
    starting = work.then(() => {}).finally(() => { starting = null; });
    return work;
  }
  function start(reconnect = false): Promise<void> {
    if (starting) return starting;
    if (disposed || (id && !reconnect)) return Promise.resolve();
    if (options.singleAttempt && attemptEnded) {
      state("error", "This run ended. Start another run from the task details.");
      return Promise.resolve();
    }
    starting = launch(reconnect).finally(() => { starting = null; });
    return starting;
  }
  /**
   * Latest wins and one is in flight at a time: sizes that arrive while a resize
   * is being answered collapse into the one pending size. A slow answer is
   * awaited without a word (a window drag on a loaded host is a stream of
   * these); only a failure is said, and once per streak, because the next
   * resize carries the whole size and repairs it. A session that is gone is
   * the exit path's to report. The bound exists so that a resize which never
   * answers cannot hold `resizing` (this lifecycle's, not one session's) for
   * good; if the abandoned resize lands late it is stale by one size, which the
   * resize that followed it has already superseded or will.
   */
  async function resizeLatest() {
    if (resizing) return;
    resizing = true;
    try {
      while (pendingSize && id && !disposed) {
        const size = pendingSize, target = id;
        pendingSize = null;
        resizeLog.resize({
          sessionId: target,
          cause: size.cause,
          from: sentSize ? { cols: sentSize.cols, rows: sentSize.rows } : null,
          to: { cols: size.cols, rows: size.rows },
          renderer: options.renderer?.() ?? "unknown",
        });
        sentSize = { rows: size.rows, cols: size.cols };
        try {
          await terminalDeadline(transport.resize(target, size.rows, size.cols), INPUT_HARD_MS, "Terminal resize", { clock: options.clock, pauseWhileHidden: true });
          resizeWarned = false;
        } catch (error) {
          if (!disposed && id === target && !sessionIsGone(error) && !resizeWarned) {
            resizeWarned = true;
            hooks.warning(error instanceof TerminalTimeoutError
              ? `Resize failed: no answer from the terminal backend for ${Math.round(error.ms / 1000)} s; the host may be overloaded.`
              : `Resize failed: ${describeError(error, "terminal")}`);
          }
        }
      }
    } finally { resizing = false; }
  }
  return {
    start,
    reattach,
    /**
     * The grid the process this start opens (or takes over) is given. It
     * supersedes any size queued while there was no process to tell: that size
     * is older than this one, and sending it after the start would leave the
     * PTY at a grid the emulator has already left. A size queued after this
     * call is newer and still goes out.
     */
    startedAt(rows: number, cols: number) {
      pendingSize = null;
      sentSize = { rows, cols };
    },
    /**
     * Ends the current process (if any) and starts a new one. A process still
     * held is asked about first, as a close is (`confirmClose`), whichever
     * button led here; with none there is nothing to ask. Pressed while a
     * session is still being taken over, it waits for that session and keeps
     * it; only a takeover that fails is followed by a new one. Never rejects:
     * resolves with what the start did, so a caller counting relaunches counts
     * only real ones. A declined question started nothing and is "failed".
     */
    restart(): Promise<LaunchOutcome> {
      if (restarting) return restarting;
      restarting = (async (): Promise<LaunchOutcome> => {
        // Read before the wait, which ends with the attach.
        const waited = attaching;
        if (starting) await starting;
        if (disposed) return "failed";
        // Try again on a slow takeover asks for the session, not for its end.
        if (waited && id && lastLaunch === "started") return lastLaunch;
        lastLaunch = "failed";
        if (options.singleAttempt) { await start(true); return lastLaunch; }
        const asked = id;
        if (asked && options.confirmClose) {
          if (!(await options.confirmClose("restart"))) return "failed";
          // The host may have been showing the session again meanwhile.
          if (starting) await starting;
          // The answer was about that process: it may have ended, but no other is ended for it.
          if (disposed || (id && id !== asked)) return "failed";
        }
        await closeCurrent();
        await terminalDeadline(Promise.resolve(hooks.reset()), RENDERER_DRAIN_MS, "Draining terminal renderer", { clock: options.clock, pauseWhileHidden: true });
        await start();
        return lastLaunch;
      })().catch((error: unknown): LaunchOutcome => {
        state("error", describeError(error, "terminal"));
        noteTrustRefusal(error);
        return "failed";
      }).finally(() => { restarting = null; });
      return restarting;
    },
    write: (data: string, binary = false) => input?.write(data, binary) ?? false,
    resize(rows: number, cols: number, cause: ResizeCause = "unknown") {
      if (!Number.isFinite(rows) || !Number.isFinite(cols) || rows < 1 || cols < 1) return;
      pendingSize = { rows: Math.min(1000, Math.round(rows)), cols: Math.min(1000, Math.round(cols)), cause };
      void resizeLatest();
    },
    fail,
    /** A notice in the status row that leaves keyboard input open. */
    warn(message: string) {
      if (!disposed) hooks.warning(message);
    },
    retitle(nextTitle: string | undefined) {
      currentTitle = nextTitle;
      slot?.retitle(nextTitle);
    },
    setPlacement(placement: {
      isActive?: boolean;
      splitSlot?: number | null;
      attention?: string | null;
    }) {
      currentPlacement = {
        isActive: placement.isActive ?? false,
        splitSlot: placement.splitSlot ?? null,
        attention: placement.attention?.trim() || null,
      };
      slot?.setPlacement(currentPlacement);
    },
    /** The user's Close: ends the process. A view going away uses `dispose`. */
    close,
    isCurrent: (sessionId: string) => !disposed && id === sessionId,
    /** Whether a process is held or may yet be: one that `started` never announced, or a start still unanswered. */
    holding: () => id !== null || starting !== null,
    dispose() {
      disposed = true;
      input?.dispose();
      pendingSize = null;
      // Failures keep the slot in the global registry, with an explicit Try again.
      void leave().catch(() => { /* leave/closeCurrent retained and reported ownership */ });
    },
  };
}
