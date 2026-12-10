import { createFrameScheduler, type Caf, type Raf } from "../motion/frameScheduler";
import type { ResizeCause } from "./resizeLog";

/**
 * The fewest milliseconds between two fits that were asked for by layout.
 *
 * A column change reflows the whole scrollback, and every fit that changes the
 * grid also tells the PTY, whose program repaints in answer. A drag that moves
 * the box a little every frame would otherwise do both at the display's frame
 * rate. 32 ms is what other terminal front ends use for the same job: half a
 * 60 Hz frame budget twice over, short enough that the grid still follows the
 * pointer.
 */
export const FIT_MIN_INTERVAL_MS = 32;

/**
 * Quiet interval (ms) required before fitting mid-drag when a dock or split
 * sash is actively held by the pointer.
 *
 * Full-screen TUIs (Claude Code, Antigravity, vim, htop) clear and repaint
 * their entire viewport on every `SIGWINCH`. Trailing-debouncing during an
 * active pointer drag suppresses intermediate `SIGWINCH` storms while the
 * pointer is moving, fits once if the user pauses mid-drag to inspect, and
 * commits immediately on `setDragging(false)` (pointer release).
 */
export const FIT_DRAG_SETTLE_MS = 96;

/**
 * Quiet interval (ms) that ends a native window live-resize. The window's
 * `resize` events are a gesture like a sash drag: the PTY hears of the final
 * size once, this long after the last event, not at the throttle's rate.
 */
export const FIT_WINDOW_SETTLE_MS = 100;
/**
 * How long (ms) the first observer-reported change waits before it fits, when the window's
 * viewport changed since the last fit, so that the window's own `resize` event right behind
 * it can claim the fit.
 *
 * A discrete window size change (Zoom, macOS tiling, Stage Manager, a display change) is
 * not announced first: the box changes width, the observer reports, and the window's own
 * `resize` event follows with the height. A fit at the first report tells the PTY a size
 * that is already out of date, and the event's hold then tells it the real one: two
 * SIGWINCHes, two full repaints of every program (seen in the release app: 71x38 -> 98x38
 * -> 98x47, with a log whose resolution, 1 s, cannot bound the gap between the two). The
 * event's `hold` drops this wait, so the PTY hears the final size once.
 *
 * The gap is not measured, so the bound is a budget, not a fact: 100 ms is the interval a
 * person starts to read as delay, and what a hold already waits after the event
 * (`FIT_WINDOW_SETTLE_MS`). The event's `hold` keeps the deferred fit's deadline, so the
 * whole wait is at most this long after the first report, however late the event comes (a
 * hold that is already running is extended by further events, as for any live resize). The
 * PTY still hears two sizes if the box changes again more than this long after the first
 * report: the double fit needs a second box change that late (the height after the width,
 * say), not a late window event. The wait only applies when the viewport changed, so a
 * layout change inside an unchanged window (a sidebar, a split opening) is fitted at once.
 */
export const FIT_OBSERVER_DEFER_MS = 100;
/** The same for a font-size slider: each step changes the cell size, only the last one the PTY. */
export const FIT_FONT_SETTLE_MS = 120;
/**
 * Quiet interval (ms) that ends a burst of observer-driven size changes: a sidebar
 * or dock whose width animates, with no pointer or window event beside it. The first
 * change after this long fits at once (after the window-event wait, if the window changed); changes that keep arriving inside it are
 * one gesture, fitted once after it.
 */
export const FIT_BURST_QUIET_MS = 100;
/**
 * The longest (ms) an observer-driven burst is held before the grid is fitted anyway,
 * and again at each interval after that while the burst goes on. A liveness backstop,
 * not a responsiveness feature: a pane held this long still shows its old grid
 * (clipped or with a blank margin), so a gesture no event announces (an app-level
 * sidebar drag, a long layout animation) must not leave it so until it stops.
 * Panel drags and the native window are announced and never reach this. 4 s is more
 * than twice the slowest recorded harness drag (51 frames: 0.85 s in Chrome at 60 Hz,
 * 1.7 s in WebKit at 30 Hz), so an ordinary drag, however slow the frame rate, is still
 * one resize at its end; a longer gesture repaints the program about every 4 s instead
 * of never.
 */
export const FIT_BURST_MAX_WAIT_MS = 4000;
/** And for a layout change that moves many panes at once (unzoom, split). */
export const FIT_UNZOOM_SETTLE_MS = 100;
/** Layout holds whose settle timer must not be bypassed by intermediate `settle()` or `reveal()` calls. */
export const LAYOUT_HOLD_CAUSES: readonly ResizeCause[] = ["unzoom", "split"];

function isLayoutHold(cause: ResizeCause): boolean {
  return LAYOUT_HOLD_CAUSES.includes(cause);
}

export interface FitSchedulerOptions {
  minIntervalMs?: number;
  dragSettleMs?: number;
  /** See `FIT_OBSERVER_DEFER_MS`. Zero (the default) fits the observer's first change at once. */
  observedDeferMs?: number;
  /**
   * The window's size as a comparable value (its inner width and height). The observer's
   * first change is deferred only when this differs from its value at the last fit: a
   * window size change is what a window event can follow. Without it every change defers.
   */
  viewport?: () => string;
  now?: () => number;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
  raf?: Raf;
  caf?: Caf;
}

export interface FitScheduler {
  /**
   * Layout moved: fit now if the last fit was long enough ago, otherwise once
   * when it will have been. Any number of requests in the gap are one run, and
   * that run measures the box as it is then, so the last size of a drag is
   * always fitted.
   */
  request(cause?: ResizeCause): void;
  /**
   * The resize observer saw the box change. The first change after a quiet
   * period fits as `request` does, so one discrete resize is not delayed, except
   * that one that comes with a new window size waits `FIT_OBSERVER_DEFER_MS`
   * for the window's own event (a `hold` ends the wait); a
   * change that follows another within `FIT_BURST_QUIET_MS` is a gesture with no
   * event of its own (an animated layout), held like a window live-resize and
   * fitted once when the changes stop. A hold or a drag already in flight owns
   * the fit, and this only marks it owed.
   */
  observed(): void;
  /**
   * Marks whether a pointer drag (dock height handle or split sash) is in
   * flight. While true, layout requests use a trailing settle debounce so TUI
   * programs are not flooded with intermediate `SIGWINCH` resizes; setting
   * false settles on the next animation frame if any request arrived.
   */
  setDragging(dragging: boolean): void;
  /**
   * A gesture that is not a pointer drag (window live-resize, a font slider, an
   * unzoom that moves every pane) is under way: layout requests are held, and
   * once `quietMs` pass with no further call one fit runs on the next frame
   * with `cause`. Each call extends the hold.
   */
  hold(cause: ResizeCause, quietMs?: number): void;
  /**
   * Whether a hold is currently active. When `causes` is supplied, returns true
   * only if the active hold's cause is one of `causes`.
   */
  isHeld(causes?: readonly ResizeCause[]): boolean;
  /**
   * The terminal is being shown, or the metrics under its grid changed: fit
   * once on the next animation frame, which is after the layout that made it
   * visible, and drop the pending throttled run (this one measures the same
   * box). `after` runs once that fit is done.
   */
  settle(after?: () => void, cause?: ResizeCause): void;
  /** Teardown: nothing scheduled runs afterwards. */
  cancel(): void;
}

/**
 * Decides when `run` (one measurement and, if the grid changed, one resize)
 * happens. It never decides whether the terminal may be resized: that is
 * `run`'s own check, so every path here is guarded the same way.
 */
export function createFitScheduler(run: (cause: ResizeCause) => void, options: FitSchedulerOptions = {}): FitScheduler {
  const minInterval = options.minIntervalMs ?? FIT_MIN_INTERVAL_MS;
  const dragSettle = options.dragSettleMs ?? FIT_DRAG_SETTLE_MS;
  const observedDefer = options.observedDeferMs ?? 0;
  const viewport = options.viewport;
  let fittedViewport = viewport?.();
  const now = options.now ?? (() => performance.now());
  const setTimer = options.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer = options.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));
  const frames = createFrameScheduler(options.raf, options.caf);
  const afterFit = new Set<() => void>();
  let lastRun = Number.NEGATIVE_INFINITY;
  let timer: unknown = null;
  let dragging = false;
  let dragDirty = false;
  let held = false;
  let holdTimer: unknown = null;
  let holdCause: ResizeCause = "unknown";
  let lastObserved = Number.NEGATIVE_INFINITY;
  /** When the burst now being held began; a burst held this long is fitted anyway. */
  let burstStart = Number.NEGATIVE_INFINITY;
  /**
   * When a fit last stood for "the terminal was just mounted or shown" (a spawn fit,
   * a reveal). The resize observer reports the box once right after that although
   * nothing changed; that report is not the start of a burst.
   */
  let armedAt = Number.NEGATIVE_INFINITY;

  /** The cause of the fit that is pending; the newest one that names itself wins. */
  let pendingCause: ResizeCause | null = null;
  /** When the pending observer defer (`timer`) fires; the window event's hold may not wait past it. */
  let deferUntil: number | null = null;
  const runNow = (fallback: ResizeCause) => {
    const cause = pendingCause ?? fallback;
    pendingCause = null;
    lastRun = now();
    fittedViewport = viewport?.();
    run(cause);
  };
  const dropTimer = () => {
    if (timer === null) return;
    clearTimer(timer);
    timer = null;
    deferUntil = null;
  };
  const dropHold = () => {
    if (holdTimer !== null) clearTimer(holdTimer);
    holdTimer = null;
    held = false;
  };

  const settleFit: FitScheduler["settle"] = (after, cause) => {
    if (after) afterFit.add(after);
    // Layout holds (unzoom, split) own the next fit so sibling panes settle
    // once after the layout stops moving; queued `afterFit` callbacks run when
    // that hold finishes. Non-layout holds (e.g. window-resize) still allow a
    // reveal to fit on the next frame.
    if (held && isLayoutHold(holdCause)) return;
    if (cause) pendingCause = cause;
    dragDirty = false;
    dropTimer();
    frames.schedule(() => {
      const done = [...afterFit];
      afterFit.clear();
      dropTimer();
      runNow("reveal");
      for (const callback of done) callback();
    });
  };

  /** A reveal or a metrics change: the observer's report that follows it is not a burst's first change. */
  const settle: FitScheduler["settle"] = (after, cause) => {
    armedAt = now();
    settleFit(after, cause);
  };

  const scheduler: FitScheduler = {
    request(requested) {
      if (requested) pendingCause = requested;
      if (requested === "spawn") armedAt = now();
      // A hold ends in its own fit, so a layout request inside one only marks the
      // fit as owed; arming the drag's shorter timer as well would fit twice.
      if (held) {
        dragDirty = true;
        return;
      }
      if (dragging) {
        dragDirty = true;
        dropTimer();
        timer = setTimer(() => {
          timer = null;
          dragDirty = false;
          runNow("drag-settle");
        }, dragSettle);
        return;
      }
      if (timer !== null) return;
      const wait = lastRun + minInterval - now();
      if (wait <= 0) {
        runNow("observer");
        return;
      }
      timer = setTimer(() => {
        timer = null;
        runNow("observer");
      }, wait);
    },
    setDragging(next) {
      if (dragging === next) return;
      dragging = next;
      if (!next && !held && (dragDirty || timer !== null)) {
        settleFit(undefined, "drag-settle");
      }
    },
    hold(resizeCause, quietMs = FIT_WINDOW_SETTLE_MS) {
      // The window's own event claims a pending observer defer, but the fit still lands by the
      // defer's deadline: the report came with the final box as often as not (a tile, a Zoom that
      // keeps the height), and restarting a whole quiet window would double the wait. Events that
      // keep coming (a live resize) extend the hold as before.
      const bound = resizeCause === "window-resize" && deferUntil !== null ? Math.max(0, deferUntil - now()) : null;
      if (bound !== null) quietMs = Math.min(quietMs, bound);
      holdCause = resizeCause;
      pendingCause = resizeCause;
      held = true;
      dropTimer();
      if (holdTimer !== null) clearTimer(holdTimer);
      holdTimer = setTimer(() => {
        holdTimer = null;
        held = false;
        // A drag in flight owns the fit; owe it so the drag's end settles.
        if (dragging) dragDirty = true;
        else settleFit(undefined, holdCause);
      }, quietMs);
    },
    isHeld(causes) {
      if (!held) return false;
      return causes ? causes.includes(holdCause) : true;
    },
    observed() {
      const at = now();
      // The observer's first report after a mount or a reveal is not a change: it
      // fits as any one change does but does not count toward a burst.
      if (at - armedAt < FIT_BURST_QUIET_MS) {
        armedAt = Number.NEGATIVE_INFINITY;
        scheduler.request("observer");
        return;
      }
      const continuing = at - lastObserved < FIT_BURST_QUIET_MS;
      lastObserved = at;
      if (continuing && !dragging && (!held || holdCause === "observer")) {
        if (!held) burstStart = at;
        // A burst that has gone on this long is fitted now, and the next change
        // starts the hold again.
        if (held && at - burstStart >= FIT_BURST_MAX_WAIT_MS) {
          dropHold();
          settleFit(undefined, "observer");
          return;
        }
        scheduler.hold("observer", FIT_BURST_QUIET_MS);
      } else if (observedDefer > 0 && !held && !dragging && timer === null && (!viewport || viewport() !== fittedViewport)) {
        // Leave room for a window event that follows this report; its `hold` drops the wait.
        pendingCause = "observer";
        const wait = Math.max(observedDefer, lastRun + minInterval - at);
        deferUntil = at + wait;
        timer = setTimer(() => {
          timer = null;
          deferUntil = null;
          runNow("observer");
        }, wait);
      } else scheduler.request("observer");
    },
    settle,
    cancel() {
      dragging = false;
      dragDirty = false;
      dropHold();
      dropTimer();
      pendingCause = null;
      frames.cancel();
      afterFit.clear();
      lastObserved = Number.NEGATIVE_INFINITY;
      burstStart = Number.NEGATIVE_INFINITY;
      armedAt = Number.NEGATIVE_INFINITY;
    },
  };
  return scheduler;
}

/**
 * Applies only the newest of a stream of values, once per animation frame.
 * A pointer drag delivers events faster than frames; measuring and relaying
 * out for each one is forced layout the screen never shows. `flush` applies
 * the pending value now (the release of the gesture), `cancel` drops it.
 */
export interface MoveCoalescer<T> {
  push(value: T): void;
  flush(): void;
  cancel(): void;
}

export function createMoveCoalescer<T>(apply: (latest: T) => void, raf?: Raf, caf?: Caf): MoveCoalescer<T> {
  const frames = createFrameScheduler(raf, caf);
  let latest: { value: T } | null = null;
  const run = () => {
    const pending = latest;
    latest = null;
    if (pending) apply(pending.value);
  };
  return {
    push(value) {
      latest = { value };
      frames.schedule(run);
    },
    flush() {
      frames.cancel();
      run();
    },
    cancel() {
      frames.cancel();
      latest = null;
    },
  };
}
