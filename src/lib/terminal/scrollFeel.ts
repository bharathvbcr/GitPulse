// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * How a terminal's history scrolls: the options GitPulse sets on xterm for
 * wheel feel, the "scrolled back" test the Latest-output button uses, a
 * per-event wheel-notch classifier, and a guard for one race smooth scrolling
 * opens.
 *
 * ## What xterm does (6.1.0-beta.317, read in node_modules/@xterm/xterm/src)
 *
 *  - `smoothScrollDuration` defaults to 0 (`common/services/OptionsService.ts`),
 *    so a mouse-wheel notch moves the viewport by whole rows at once: 100 px of
 *    `deltaY` is 2.5 ticks of 50 px (`scrollableElement.ts`, `SCROLL_WHEEL_SENSITIVITY`),
 *    about 8 rows at this font size.
 *  - With a duration set, only events xterm's own `MouseWheelClassifier` takes
 *    for a physical wheel are animated (`isPhysicalMouseWheel`, `_handleMouseWheel`).
 *    That classifier scores whole-number deltas as a wheel, and a trackpad can
 *    send whole numbers, so GitPulse does not rely on it alone: `isWheelNotch`
 *    decides per event and the duration is 0 while the gesture is not a notch.
 *    xterm derives the delta it scrolls by from `wheelDeltaY / 120` when the
 *    event has it (`mouseEvent.ts`, `StandardWheelEvent`), so a notch is an
 *    event whose `wheelDeltaY` is a non-zero multiple of 120, or whose
 *    `deltaMode` is lines.
 *  - The viewport is row-quantized: `Viewport._handleScroll` rounds the
 *    animated pixel position to a row, so "smooth" means the same distance in
 *    smaller row steps, not sub-row motion.
 *
 * ## The race, and the guard
 *
 * While the view sits at the bottom, output carries it along (`ydisp` follows
 * `ybase`), because the buffer only counts the user as scrolling once a whole
 * row of scroll has been delivered to it (`BufferService.scrollLines` sets
 * `isUserScrolling`, reached from `Viewport._handleScroll`'s row diff). A smooth
 * wheel animation starts slowly, so its first frames round to zero rows; if a
 * line of output lands in that window, `Viewport._sync` sees `ydisp` differ from
 * the animation's row, treats that as another component moving the view,
 * cancels the animation and snaps to the output. The gesture is swallowed and
 * the view stays at the bottom: scrolling back while output streams would not
 * scroll back. Measured with the bench: docs/PERFORMANCE.md (2026-11-06).
 * The guard closes it, and only for events xterm would animate (a notch): on
 * the first such event at the bottom it delivers one row at once, before
 * xterm's own handler runs. The buffer is then scrolled back, output no longer
 * moves it, and the animation continues from there.
 *
 * `Terminal.scrollLines` goes through the viewport, which animates whenever the
 * duration is not 0, and xterm has no public way to scroll without it
 * (`Viewport.scrollToLine(line, true)` is internal), so the guard writes the
 * option: 0 for the one call, then back. Each write refreshes every row
 * (and the DOM renderer rewrites its CSS); the bench measures that cost
 * (docs/PERFORMANCE.md) and the writes happen at most twice per gesture that
 * starts at the bottom and once when the device changes, never per event.
 */

/** How long one wheel notch takes to glide, in ms. Chosen by the sweep in docs/PERFORMANCE.md. */
export const SMOOTH_SCROLL_MS = 150;
/** One notch in `wheelDeltaY` units (`mouseEvent.ts` divides by it). */
export const WHEEL_NOTCH_UNITS = 120;
/** A pause this long ends a gesture; the next event is judged afresh. */
export const GESTURE_GAP_MS = 250;
/** How long after sub-row scroll stops before the visual transform settles to exact row alignment. */
export const SUBROW_SETTLE_MS = 140;
const SETTLE_TRANSITION = "transform 90ms ease-out";
/** Sub-pixel offsets smaller than this snap to 0 so resting lines carry no transform layer. */
const SUBROW_EPSILON_PX = 0.25;
/** Below this many pixels an event is noise, never a notch (a trackpad's resting jitter). */
export const MIN_WHEEL_DELTA = 1;
/** Samples the opt-in wheel log keeps. */
export const WHEEL_LOG_LIMIT = 50;

const REDUCED_MOTION = "(prefers-reduced-motion: reduce)";

/** The person asked the system for less motion. */
export function prefersReducedMotion(): boolean {
  try {
    return typeof globalThis.matchMedia === "function" && globalThis.matchMedia(REDUCED_MOTION).matches === true;
  } catch {
    return false;
  }
}

/** The glide duration when nothing else is known about the input: 0 if the glide is off or motion is reduced. */
export function glideDuration(enabled: boolean = true): number {
  return enabled && !prefersReducedMotion() ? SMOOTH_SCROLL_MS : 0;
}

/** The xterm options this module owns. */
export function scrollFeelOptions(enabled: boolean = true): { smoothScrollDuration: number } {
  return { smoothScrollDuration: glideDuration(enabled) };
}

export interface ScrollBuffer {
  readonly viewportY: number;
  readonly baseY: number;
  readonly type?: "normal" | "alternate";
}

/** The view is above the newest output: the "Latest output" button shows. */
export function isScrolledBack(buffer: ScrollBuffer): boolean {
  return buffer.viewportY < buffer.baseY;
}

export interface WheelLike {
  readonly deltaY: number;
  readonly deltaMode?: number;
  /** Chromium and WebKit's legacy field, which xterm reads before `deltaY`. */
  readonly wheelDeltaY?: number;
  readonly timeStamp?: number;
}

const DOM_DELTA_LINE = 1;

/**
 * Whether one event is a wheel notch, the only input xterm should animate.
 * A trackpad's deltas are fractional or not multiples of a notch, and its
 * resting jitter is under a pixel.
 */
export function isWheelNotch(event: WheelLike): boolean {
  if (!Number.isFinite(event.deltaY) || Math.abs(event.deltaY) < MIN_WHEEL_DELTA) return false;
  if (event.deltaMode === DOM_DELTA_LINE) return true;
  const legacy = event.wheelDeltaY;
  if (typeof legacy === "number") return legacy !== 0 && Math.abs(legacy) % WHEEL_NOTCH_UNITS === 0;
  // No legacy field (Gecko): xterm falls back to `deltaY / 40`; a whole number is the best signal left.
  return Number.isInteger(event.deltaY);
}

export interface WheelSample {
  readonly at: number;
  readonly deltaY: number;
  readonly wheelDeltaY: number | null;
  readonly deltaMode: number;
  /** The event on its own. */
  readonly notch: boolean;
  /** What the gesture was taken for: the glide applies only when this is true. */
  readonly gestureNotch: boolean;
}

/**
 * Judges events in gestures. The first event after a pause decides the class
 * of the gesture; a later event that is not a notch ends the notch class for
 * the rest of it (a trackpad's whole-number frames among its fractional ones
 * must not keep a glide on). Deciding per gesture, not per event, is what
 * keeps the duration from toggling mid-scroll.
 */
export function createGestureClassifier(gapMs: number = GESTURE_GAP_MS): (event: WheelLike, at: number) => WheelSample {
  let last = Number.NEGATIVE_INFINITY;
  let gesture = false;
  return (event, at) => {
    const notch = isWheelNotch(event);
    if (at - last > gapMs) gesture = notch;
    else if (!notch) gesture = false;
    last = at;
    return {
      at,
      deltaY: event.deltaY,
      wheelDeltaY: typeof event.wheelDeltaY === "number" ? event.wheelDeltaY : null,
      deltaMode: event.deltaMode ?? 0,
      notch,
      gestureNotch: gesture,
    };
  };
}

/** The last `limit` wheel samples, for the opt-in diagnostic. */
export function createWheelLog(limit: number = WHEEL_LOG_LIMIT): { push(sample: WheelSample): void; samples(): WheelSample[] } {
  const kept: WheelSample[] = [];
  return {
    push(sample) {
      kept.push(sample);
      if (kept.length > limit) kept.shift();
    },
    samples: () => [...kept],
  };
}

/**
 * Computes the sub-row vertical CSS translation (in px) that makes xterm's
 * row-quantized viewport (`Math.round(scrollTop / cellHeight)`) move smoothly
 * pixel-by-pixel across row boundaries without patching `@xterm/xterm`.
 *
 * Strictly bounded to `[-cellHeight / 2, +cellHeight / 2]`, and returns `0`
 * at exact row boundaries (`scrollTop === 0`, bottom of scrollback, or within
 * `SUBROW_EPSILON_PX` of a row).
 */
export function subRowOffsetPx(scrollTop: number, cellHeight: number): number {
  if (!Number.isFinite(scrollTop) || !Number.isFinite(cellHeight) || cellHeight <= 0) return 0;
  const snappedRow = Math.round(scrollTop / cellHeight);
  const remainder = scrollTop - snappedRow * cellHeight;
  if (Math.abs(remainder) < SUBROW_EPSILON_PX) return 0;
  return -remainder;
}

/** What xterm says of a scroll (`IScrollEvent`), as far as it is read here. */
export interface SubRowScrollEvent {
  readonly scrollTop: number;
  /** False when only the range changed. */
  readonly scrollTopChanged?: boolean;
  /** A step of a glide: raised inside an animation frame. */
  readonly inSmoothScrolling?: boolean;
}

interface SubRowScrollableInternal {
  readonly onScroll?: (listener: (event: SubRowScrollEvent) => void) => { dispose(): void };
  setScrollPosition?(update: { scrollTop: number; reuseAnimation?: boolean }): void;
  getScrollPosition?(): { readonly scrollTop: number };
  getScrollDimensions?(): { readonly height: number; readonly scrollHeight: number };
  /** The model below it: the glide under way, if any. Times are `Date.now()`, ms. */
  readonly _scrollable?: {
    readonly _smoothScrolling?: { readonly to: { readonly scrollTop: number }; startTime: number; duration: number } | null;
  };
  setScrollDimensions?(update: { height: number; scrollHeight: number }): void;
}

/** xterm's private fields. Each name is pinned against the real xterm in `scrollFeel.internals.test.ts`. */
interface SubRowCoreInternal {
  /** `CoreBrowserTerminal._viewport`. */
  readonly _viewport?: {
    readonly _scrollableElement?: SubRowScrollableInternal;
    /** True while xterm itself moves the position, to follow its buffer. */
    readonly _isSyncing?: boolean;
  };
  readonly _renderService?: {
    /** `sync` draws now instead of in the next animation frame. */
    refreshRows?(start: number, end: number, sync?: boolean): void;
    /** The rows the next animation frame is to draw. */
    readonly _renderDebouncer?: { _rowStart?: number; _rowEnd?: number };
    readonly dimensions?: { readonly css?: { readonly cell?: { readonly height?: number } } };
  };
}

function asSubRowCore(core: unknown): SubRowCoreInternal | null {
  return typeof core === "object" && core !== null ? (core as SubRowCoreInternal) : null;
}

export interface ScrollGuardTerminal {
  readonly element?: HTMLElement;
  options: { smoothScrollDuration?: number };
  readonly buffer: { readonly active: ScrollBuffer };
  readonly modes: { readonly mouseTrackingMode: string };
  readonly dimensions?: { readonly css?: { readonly cell?: { readonly height?: number } } };
  readonly _core?: SubRowCoreInternal | object;
  readonly rows?: number;
  /** After the rows were drawn, in the same task. */
  onRender?(listener: () => void): { dispose(): void };
  scrollLines(amount: number): void;
}

/**
 * True when a wheel event heading toward history should move the view off the
 * bottom now: it is pinned there, there is history, the program is not
 * reading the wheel itself (mouse tracking), and this is the normal buffer.
 */
export function shouldLeaveBottom(deltaY: number, terminal: Pick<ScrollGuardTerminal, "buffer" | "modes">): boolean {
  const buffer = terminal.buffer.active;
  return deltaY < 0
    && buffer.type !== "alternate"
    && terminal.modes.mouseTrackingMode === "none"
    && buffer.baseY > 0
    && !isScrolledBack(buffer);
}

export interface ScrollFeelConfig {
  /** The "Smooth mouse-wheel scrolling" setting. Read on every event. */
  enabled?: () => boolean;
  /** Where each wheel sample goes (the opt-in diagnostic). */
  onSample?: (sample: WheelSample) => void;
}

export interface ScrollFeel {
  /** Re-applies the duration after the setting or the system's motion preference changed. */
  refresh(): void;
  detach(): void;
}

/**
 * Sets the glide for notches only, guards the first notch at the bottom, and
 * follows the reduced-motion preference. A terminal that is not open yet has
 * nothing to guard.
 */
export function createScrollFeel(terminal: ScrollGuardTerminal, config: ScrollFeelConfig = {}): ScrollFeel {
  const element = terminal.element;
  if (!element) return { refresh: () => {}, detach: () => {} };
  const enabled = config.enabled ?? (() => true);
  const classify = createGestureClassifier();
  let gestureNotch = true;
  let media: MediaQueryList | null = null;
  let reducedMotion = false;
  try {
    media = typeof globalThis.matchMedia === "function" ? globalThis.matchMedia(REDUCED_MOTION) : null;
    reducedMotion = media?.matches === true;
  } catch {
    media = null;
    reducedMotion = false;
  }
  const wanted = () => (gestureNotch && enabled() && !reducedMotion ? SMOOTH_SCROLL_MS : 0);
  const apply = (duration: number) => {
    if (terminal.options.smoothScrollDuration !== duration) terminal.options.smoothScrollDuration = duration;
  };
  const onWheel = (event: WheelEvent) => {
    const sample = classify(event, event.timeStamp ?? Date.now());
    config.onSample?.(sample);
    gestureNotch = sample.gestureNotch;
    const want = wanted();
    if (sample.notch && want > 0 && shouldLeaveBottom(event.deltaY, terminal)) {
      const duration = terminal.options.smoothScrollDuration;
      if (duration) terminal.options.smoothScrollDuration = 0;
      try {
        terminal.scrollLines(-1);
      } finally {
        if (duration) terminal.options.smoothScrollDuration = duration;
      }
    }
    apply(want);
  };
  // Capture: before xterm's listener on its scrollable element reads the position.
  element.addEventListener("wheel", onWheel, { capture: true, passive: true });

  // Sub-row scrolling. xterm keeps a fractional scroll position but draws whole
  // rows, the nearest one at the top. The rest of the way, half a row at most,
  // is a shift of `.xterm-screen`. Mouse, link and selection coordinates are
  // measured from that element and the IME's textarea sits inside it, so all of
  // them follow. Never rest because of a click: the next row would slide under
  // the pointer before xterm looks for what was clicked.
  //
  // The shift and the rows it belongs to must reach the screen in one frame:
  // the old rows at the new shift are a jump back of almost a whole row. So a
  // shift waits for the draw of its rows, which `onRender` reports.
  const core = asSubRowCore(terminal._core);
  const scrollable = core?._viewport?._scrollableElement;
  const canShift = typeof scrollable?.onScroll === "function" && typeof terminal.onRender === "function";
  const cellHeight = (): number =>
    terminal.dimensions?.css?.cell?.height ?? core?._renderService?.dimensions?.css?.cell?.height ?? 0;
  let screenEl: HTMLElement | null = null;
  /** The shift the scroll position asks for, and the one on screen, px. */
  let wantedShift = 0;
  let shownShift = 0;
  /** The top row last drawn. */
  let drawnRow = terminal.buffer.active.viewportY;
  let drawnHeight = cellHeight();
  let gliding = false;
  let easing = false;
  /** Which way the position last moved, and where it is: 1 towards newer rows. */
  let travel = 0;
  let position = terminal.buffer.active.viewportY * cellHeight();
  /** Where the row being coasted to starts from, once it is drawn; 0 when none is. */
  let coastFrom = 0;
  /** Moving xterm's position to a whole row: its event, raised during the call, is not a scroll. */
  let resting = false;
  let settleTimer: ReturnType<typeof setTimeout> | null = null;

  const shiftable = () => {
    const buffer = terminal.buffer.active;
    return enabled() && !reducedMotion && buffer.type !== "alternate" && buffer.baseY > 0 && terminal.modes.mouseTrackingMode === "none";
  };
  const show = (px: number, ease = false) => {
    if (px === shownShift && !easing) return;
    if (!screenEl?.isConnected) screenEl = element.querySelector<HTMLElement>(".xterm-screen");
    if (!screenEl) return;
    if (ease !== easing) { screenEl.style.transition = ease ? SETTLE_TRANSITION : ""; easing = ease; }
    screenEl.style.transform = px === 0 ? "" : `translate3d(0, ${px.toFixed(2)}px, 0)`;
    shownShift = px;
  };
  // With a full history every new line drops the oldest one, and xterm moves its
  // position up a row to keep the same text in view. It sets a whole row and
  // ends the glide under way, once per line: while a program printed, a wheel
  // notch or a slow trackpad scroll moved nothing at all. Keep both.
  let carrying = false;
  /** When the glide under way last moved the position. */
  let glidedAt = 0;
  const plainSetPosition = scrollable?.setScrollPosition;
  const setPosition = (update: { scrollTop: number; reuseAnimation?: boolean }) => plainSetPosition?.call(scrollable, update);
  const viewport = core?._viewport;
  const model = scrollable?._scrollable;
  /** Whether it took the update over. Runs once per line of output: the first test is all that a view at the bottom may cost. */
  const carried = (update: { scrollTop: number }): boolean => {
    const glide = model?._smoothScrolling;
    const at = scrollable?.getScrollPosition?.().scrollTop;
    if (at === undefined || (at === update.scrollTop && !glide) || viewport?._isSyncing !== true) return false;
    const height = core?._renderService?.dimensions?.css?.cell?.height ?? cellHeight();
    if (!(height > 0) || height !== drawnHeight || terminal.buffer.active.type === "alternate") return false;
    const row = Math.round(at / height) * height;
    // The rows on screen are the same text under lower numbers, and are not drawn again.
    const dropped = Math.round((update.scrollTop - row) / height);
    if (dropped < 0) drawnRow += dropped;
    if (at === row && !glide) return false;
    const size = scrollable?.getScrollDimensions?.();
    carrying = true;
    try {
      // Not rounded: near the middle between two rows that would be another row.
      setPosition({ scrollTop: update.scrollTop + at - row });
      if (glide) {
        const toBottom = size !== undefined && glide.to.scrollTop >= size.scrollHeight - size.height;
        setPosition({ reuseAnimation: true, scrollTop: toBottom ? glide.to.scrollTop : glide.to.scrollTop + update.scrollTop - row });
        const rest = model?._smoothScrolling;
        if (rest) {
          // From where it last moved, for the time that was left then. An
          // ease-out cut short and started again like this is the same curve.
          rest.startTime = Math.max(glide.startTime, glidedAt);
          rest.duration = Math.max(1, glide.startTime + glide.duration - rest.startTime);
        }
      }
    } finally { carrying = false; }
    return true;
  };
  const carry = (update: { scrollTop: number; reuseAnimation?: boolean }) => {
    let taken = false;
    try {
      taken = carried(update);
    } catch (error) {
      // xterm calls this in the middle of following its buffer, and would never
      // follow it again after an exception.
      if (plainSetPosition) scrollable!.setScrollPosition = plainSetPosition;
      console.warn("[gitpulse-terminal] scrolling falls back to whole rows while output streams", error);
    }
    if (!taken) setPosition(update);
  };
  if (canShift && plainSetPosition) scrollable!.setScrollPosition = carry;

  const restAt = (row: number) => {
    resting = true;
    try { scrollable?.setScrollPosition?.({ scrollTop: row * cellHeight() }); } finally { resting = false; }
  };
  const measureRange = () => {
    resting = true;
    try {
      scrollable?.setScrollDimensions?.({
        height: (terminal.rows ?? 1) * cellHeight(),
        scrollHeight: (terminal.buffer.active.baseY + (terminal.rows ?? 1)) * cellHeight(),
      });
    } finally { resting = false; }
  };
  /**
   * Rests on a whole row: with `ease` the next one the way the view was going,
   * so that it never drifts back. xterm's own position goes there too, or the
   * next scroll would start with a jump.
   */
  const settle = (ease: boolean) => {
    if (settleTimer !== null) { clearTimeout(settleTimer); settleTimer = null; }
    const { viewportY, baseY } = terminal.buffer.active;
    const shift = shownShift;
    const onward = viewportY + travel;
    // A nudge at the very bottom goes back there: a row up would stop following output.
    const leavesBottom = travel < 0 && viewportY >= baseY;
    wantedShift = 0;
    if (ease && !leavesBottom && shift * travel < 0 && onward >= 0 && onward <= baseY) {
      // The row drawn lies behind. The one ahead is drawn first, where it is now.
      coastFrom = shift + travel * cellHeight();
      restAt(onward);
      return;
    }
    show(0, ease && shift !== 0);
    if (shift !== 0 && !gliding) restAt(viewportY);
  };
  /** How far the easing to a whole row still has to go, px. */
  const easingLeft = (): number =>
    easing && screenEl && typeof getComputedStyle === "function" ? new DOMMatrixReadOnly(getComputedStyle(screenEl).transform).m42 : 0;
  const onScroll = ({ scrollTop, scrollTopChanged, inSmoothScrolling }: SubRowScrollEvent) => {
    // Every new line also raises this event, for the longer range. Nothing has
    // moved then: taken for a scroll, it kept a shift from ever coming to rest.
    // (It can come from inside a scroll's own event, before that one, and has its
    // position already: the event says so itself.)
    if (scrollTopChanged === false || scrollTop === position) return;
    const moved = scrollTop - position;
    position = scrollTop;
    if (carrying) return;
    if (resting) return;
    // xterm following its buffer, onto a whole row: not a scroll either.
    if (viewport?._isSyncing === true) { wantedShift = 0; return; }
    gliding = inSmoothScrolling === true;
    if (gliding) glidedAt = Date.now();
    travel = Math.sign(moved);
    // Scrolled on before the easing ended: go on from where the rows are, not
    // from where they were going. A glide is left alone, as this would end it.
    const left = gliding ? 0 : easingLeft();
    if (left !== 0) {
      // Held where it is until the row it now belongs to is drawn: left easing,
      // the next event before that would take the same way off again.
      show(left);
      resting = true;
      try { scrollable?.setScrollPosition?.({ scrollTop: scrollTop - left }); } finally { resting = false; }
    }
    coastFrom = 0;
    const offset = subRowOffsetPx(position, core?._renderService?.dimensions?.css?.cell?.height ?? cellHeight());
    wantedShift = offset !== 0 && shiftable() ? offset : 0;
    if (wantedShift === 0 && shownShift === 0) return;
    if (gliding && terminal.buffer.active.viewportY !== drawnRow) {
      // Already in an animation frame: xterm's own draw would come one frame
      // late. Draw now, and drop that one, which would only repeat this.
      const render = core?._renderService;
      render?.refreshRows?.(0, (terminal.rows ?? 1) - 1, true);
      const queued = render?._renderDebouncer;
      if (queued && terminal.buffer.active.viewportY === drawnRow) queued._rowStart = queued._rowEnd = undefined;
    }
    if (terminal.buffer.active.viewportY === drawnRow) show(wantedShift);
    if (settleTimer !== null) clearTimeout(settleTimer);
    settleTimer = setTimeout(() => { gliding = false; settle(true); }, SUBROW_SETTLE_MS);
  };
  const onDrawn = () => {
    drawnRow = terminal.buffer.active.viewportY;
    if (cellHeight() !== drawnHeight) {
      // Another font size: xterm's position and range still count the old rows'
      // pixels, and it would take the next scroll from another row altogether.
      // The larger range goes first: a position outside the range is clamped,
      // and a clamped position scrolls.
      const row = drawnRow;
      const grown = cellHeight() > drawnHeight;
      drawnHeight = cellHeight();
      wantedShift = coastFrom = 0;
      show(0);
      if (grown) measureRange();
      restAt(row);
      if (!grown) measureRange();
      return;
    }
    if (wantedShift === 0 && shownShift === 0) { coastFrom = 0; return; }
    if (!shiftable()) wantedShift = coastFrom = 0;
    if (coastFrom === 0) { show(wantedShift); return; }
    show(coastFrom);
    coastFrom = 0;
    // The browser must have seen the start for there to be a way from it.
    void screenEl?.offsetHeight;
    show(0, true);
  };
  const subscriptions = canShift ? [scrollable!.onScroll!(onScroll), terminal.onRender!(onDrawn)] : [];

  const onMotionChange = () => {
    reducedMotion = media ? media.matches === true : prefersReducedMotion();
    if (reducedMotion) settle(false);
    apply(wanted());
  };
  try {
    if (typeof media?.addEventListener === "function") media.addEventListener("change", onMotionChange);
  } catch {
    // Some embedded runtimes expose matchMedia without EventTarget support.
  }
  return {
    refresh: () => {
      reducedMotion = media ? media.matches === true : prefersReducedMotion();
      if (!enabled() || reducedMotion) settle(false);
      apply(wanted());
    },
    detach: () => {
      if (settleTimer !== null) clearTimeout(settleTimer);
      show(0);
      if (canShift && plainSetPosition) scrollable!.setScrollPosition = plainSetPosition;
      for (const subscription of subscriptions) subscription.dispose();
      element.removeEventListener("wheel", onWheel, { capture: true });
      if (typeof media?.removeEventListener === "function") media.removeEventListener("change", onMotionChange);
    },
  };
}

/** `createScrollFeel` for a caller that only needs to take it down again. */
export function attachScrollGuard(terminal: ScrollGuardTerminal, config: ScrollFeelConfig = {}): () => void {
  return createScrollFeel(terminal, config).detach;
}
