// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Runs the page's own drags (a file row, a tab, a pane header) from pointer
 * events, where the native window would swallow them.
 *
 * The window listens for files dropped from Finder or Explorer, and Tauri's
 * handler claims every drag it sees, not only the ones that carry files. On
 * macOS WebKit is then never told about the drag, and on Windows the window's
 * drop target replaces WebView2's. The page still gets `dragstart` and
 * `dragend`, but no `dragover` and no `drop`: a file dragged from the tree
 * lifted off its row and could be put down nowhere.
 *
 * So the bridge cancels the browser's drag as it starts and plays the same
 * events from the pointer. Components keep their ordinary `ondragstart`,
 * `ondragover` and `ondrop` handlers and need no other change. Linux keeps the
 * browser's drags: WebKitGTK hands them to the page itself.
 *
 * What it gives up: a bridged drag cannot leave the window.
 */

import { browserAdaptiveHost, createAdaptiveTimer, type AdaptiveHost } from "../runtime/adaptiveTimer";

/** Pause between `dragover` events while the pointer rests, as browsers do. */
const TICK_MS = 80;
/** Distance from a scroller's edge at which a held drag scrolls it. */
const EDGE_PX = 28;
const EDGE_STEP_PX = 14;
/** A press that strays no farther than this was a click by an unsteady hand. */
const CLICK_SLOP_PX = 8;
const GHOST_MAX_WIDTH = 280;
const GHOST_OFFSET = { x: 10, y: 8 };

/** The attributes the stylesheet draws from; every other one names the original. */
const GHOST_KEEPS = new Set(["data-tone", "data-size", "data-kind", "data-active", "data-variant"]);

type Effect = DataTransfer["dropEffect"];
type Allowed = DataTransfer["effectAllowed"];

/**
 * The transfer handed to the page. Not a constructed `DataTransfer`: Chromium
 * ignores `dropEffect` on one of those, so a target could not say what it does.
 */
export class PageDataTransfer {
  dropEffect: Effect = "none";
  effectAllowed: Allowed = "uninitialized";
  readonly files: readonly File[] = [];
  readonly items: readonly DataTransferItem[] = [];
  dragImage: { element: Element; x: number; y: number } | null = null;
  #data = new Map<string, string>();

  get types(): readonly string[] {
    return [...this.#data.keys()];
  }

  setData(format: string, data: string): void {
    this.#data.set(normalizeFormat(format), String(data));
  }

  getData(format: string): string {
    return this.#data.get(normalizeFormat(format)) ?? "";
  }

  clearData(format?: string): void {
    if (format === undefined) this.#data.clear();
    else this.#data.delete(normalizeFormat(format));
  }

  setDragImage(element: Element, x: number, y: number): void {
    this.dragImage = { element, x, y };
  }
}

function normalizeFormat(format: string): string {
  const lower = format.toLowerCase();
  if (lower === "text") return "text/plain";
  return lower === "url" ? "text/uri-list" : lower;
}

/** The effect a target is offered before it chooses one, by `effectAllowed`. */
export function defaultDropEffect(allowed: Allowed): Effect {
  switch (allowed) {
    case "none":
      return "none";
    case "move":
    case "copyMove":
    case "linkMove":
      return "move";
    case "link":
      return "link";
    default:
      return "copy";
  }
}

/** Whether `effectAllowed` lets a target answer with `effect`. */
export function effectPermitted(allowed: Allowed, effect: Effect): boolean {
  if (effect === "none") return false;
  if (allowed === "uninitialized" || allowed === "all") return true;
  return allowed.toLowerCase().includes(effect);
}

export interface PageDragOptions {
  /** Asked as each drag starts, so a host profile that arrives late counts. */
  enabled?: () => boolean;
  /** Which `dragstart` is the browser's own. Tests pass their own rule. */
  isNative?: (event: Event) => boolean;
  /** Where the held-drag timer runs; the window by default. */
  timerHost?: AdaptiveHost;
  /** Stacking order of the image that follows the pointer. */
  ghostZIndex?: number;
}

interface Point {
  x: number;
  y: number;
}

interface PageDrag {
  source: Element;
  transfer: PageDataTransfer;
  point: Point;
  keys: Pick<MouseEvent, "altKey" | "ctrlKey" | "metaKey" | "shiftKey">;
  /** Where the pointer was when the drag began. */
  from: Point;
  /** The pointer has been far enough from there to mean a drag. */
  meant: boolean;
  over: Element | null;
  accepted: boolean;
  ghost: HTMLElement | null;
  stopTimer: () => void;
}

function keysOf(event: MouseEvent): PageDrag["keys"] {
  return {
    altKey: event.altKey,
    ctrlKey: event.ctrlKey,
    metaKey: event.metaKey,
    shiftKey: event.shiftKey,
  };
}

/**
 * Installs the bridge on `win`. Returns its teardown, which also ends a drag
 * in progress.
 */
export function installPageDragBridge(win: Window, options: PageDragOptions = {}): () => void {
  const doc = win.document;
  const enabled = options.enabled ?? (() => true);
  const isNative = options.isNative ?? ((event: Event) => event.isTrusted);
  let drag: PageDrag | null = null;
  let stopSwallowingClick: (() => void) | null = null;

  function send(
    type: string,
    target: Element,
    current: Pick<PageDrag, "transfer" | "point" | "keys">,
    relatedTarget: Element | null = null,
  ): boolean {
    const View = win as unknown as { DragEvent: typeof DragEvent };
    const event = new View.DragEvent(type, {
      bubbles: true,
      composed: true,
      cancelable: type !== "dragleave" && type !== "dragend",
      clientX: current.point.x,
      clientY: current.point.y,
      buttons: type === "drop" || type === "dragend" ? 0 : 1,
      relatedTarget,
      ...current.keys,
    });
    Object.defineProperty(event, "dataTransfer", { value: current.transfer });
    return !target.dispatchEvent(event);
  }

  function onDragStart(event: DragEvent) {
    if (!isNative(event) || !enabled()) return;
    const source = event.target;
    // A picture, a link or selected text is the browser's to drag; only what a
    // component marked draggable has handlers waiting for it.
    if (!isElement(source) || source.getAttribute("draggable") !== "true") return;
    event.preventDefault();
    event.stopImmediatePropagation();
    if (drag) finish(false);

    const start = {
      transfer: new PageDataTransfer(),
      point: { x: event.clientX, y: event.clientY },
      keys: keysOf(event),
    };
    // The component may refuse, as it does for a drag that began in its rename field.
    if (send("dragstart", source, start)) return;
    // Built before anything the handler changed is drawn: this is how it looked when lifted.
    const ghost = buildGhost(source, start.transfer);
    drag = {
      ...start,
      source,
      from: start.point,
      meant: false,
      over: null,
      accepted: false,
      ghost,
      stopTimer: createAdaptiveTimer(tick, TICK_MS, options.timerHost ?? browserAdaptiveHost()),
    };
    listenWhileDragging(true);
    move();
  }

  /** One round of enter, leave and over for whatever is under the pointer now. */
  function move() {
    const current = drag;
    if (!current) return;
    placeGhost(current);
    const under = doc.elementFromPoint(current.point.x, current.point.y);
    const previous = current.over;
    if (under !== previous) {
      current.over = under;
      // Enter first, then leave: a target that counts depth never reads zero between its children.
      if (under) send("dragenter", under, current, previous);
      if (previous) send("dragleave", previous, current, under);
      // Either handler may have ended the drag, by unmounting the app or opening a dialog.
      if (drag !== current) return;
    }
    const { transfer } = current;
    transfer.dropEffect = defaultDropEffect(transfer.effectAllowed);
    current.accepted =
      under !== null &&
      send("dragover", under, current) &&
      effectPermitted(transfer.effectAllowed, transfer.dropEffect);
    if (drag !== current) return;
    if (!current.accepted) transfer.dropEffect = "none";
    doc.documentElement.dataset.pageDrag = transfer.dropEffect;
  }

  function tick() {
    if (!drag) return;
    if (drag.accepted && drag.over) scrollAtEdge(win, drag.over, drag.point);
    move();
  }

  function finish(drop: boolean) {
    const current = drag;
    if (!current) return;
    drag = null;
    current.stopTimer();
    listenWhileDragging(false);
    current.ghost?.remove();
    delete doc.documentElement.dataset.pageDrag;
    const { transfer, source, over } = current;
    try {
      if (over) {
        if (drop && current.accepted) send("drop", over, current);
        else send("dragleave", over, current);
      }
    } finally {
      if (!drop || !current.accepted) transfer.dropEffect = "none";
      send("dragend", source, current);
      // A row a virtual list has recycled is out of the page, so its event
      // reaches its own handler but none of the page's.
      if (!source.isConnected) send("dragend", doc.documentElement, current);
    }
  }

  function quiet(event: Event) {
    event.preventDefault();
    event.stopImmediatePropagation();
  }

  function onPointerMove(event: PointerEvent) {
    if (!drag) return;
    quiet(event);
    // The button came up where the page could not hear it.
    if (event.buttons === 0) {
      finish(false);
      return;
    }
    track(drag, event);
    move();
  }

  /** Moves the drag to where the pointer is now. */
  function track(current: PageDrag, event: PointerEvent) {
    current.point = { x: event.clientX, y: event.clientY };
    current.keys = keysOf(event);
    current.meant ||= Math.hypot(current.point.x - current.from.x, current.point.y - current.from.y) > CLICK_SLOP_PX;
  }

  function onPointerUp(event: PointerEvent) {
    if (!drag) return;
    track(drag, event);
    if (!drag.meant) {
      // The browser goes on to make this a click, and the row under it opens.
      finish(false);
      return;
    }
    quiet(event);
    move();
    swallowNextClick();
    finish(true);
  }

  /** The release ends a drag, so the click the browser derives from it is not one. */
  function swallowNextClick() {
    stopSwallowingClick?.();
    const stop = () => {
      win.removeEventListener("click", quiet, true);
      clearTimeout(timer);
      stopSwallowingClick = null;
    };
    const timer = setTimeout(stop, 0);
    win.addEventListener("click", quiet, true);
    stopSwallowingClick = stop;
  }

  function onKey(event: KeyboardEvent) {
    if (!drag) return;
    if (event.key === "Escape") {
      quiet(event);
      finish(false);
      return;
    }
    // Alt changes what a tab drop does, so a press shows without moving.
    drag.keys = keysOf(event as unknown as MouseEvent);
    move();
  }

  function cancel() {
    finish(false);
  }

  /** Heard in the capture phase, where a control losing focus is a `blur` too: a pane that opens under the drag takes focus, and must not end it. */
  function onBlur(event: Event) {
    if (event.target === win) finish(false);
  }

  const whileDragging: [string, (event: never) => void][] = [
    ["pointermove", onPointerMove],
    ["pointerup", onPointerUp],
    ["pointercancel", cancel],
    ["mousemove", quiet],
    ["mouseup", quiet],
    ["selectstart", quiet],
    ["keydown", onKey],
    ["keyup", onKey],
    ["blur", onBlur],
  ];

  function listenWhileDragging(on: boolean) {
    for (const [type, listener] of whileDragging) {
      if (on) win.addEventListener(type, listener as EventListener, true);
      else win.removeEventListener(type, listener as EventListener, true);
    }
  }

  function buildGhost(source: Element, transfer: PageDataTransfer): HTMLElement | null {
    const shown = transfer.dragImage?.element ?? source;
    const rect = shown.getBoundingClientRect();
    const copy = shown.cloneNode(true) as HTMLElement;
    // A copy must not answer for the original: not by id, test id, or role.
    for (const el of [copy, ...copy.querySelectorAll<HTMLElement>("*")]) {
      for (const name of el.getAttributeNames()) {
        if (/^(?:id|name|role|draggable|aria-.*|data-.*)$/.test(name) && !GHOST_KEEPS.has(name)) {
          el.removeAttribute(name);
        }
      }
    }
    const ghost = doc.createElement("div");
    ghost.className = "gp-drag-ghost";
    ghost.setAttribute("aria-hidden", "true");
    ghost.inert = true;
    ghost.style.width = `${Math.min(rect.width, GHOST_MAX_WIDTH)}px`;
    ghost.style.height = `${rect.height}px`;
    ghost.style.zIndex = String(options.ghostZIndex ?? 0);
    ghost.append(copy);
    doc.body.append(ghost);
    return ghost;
  }

  function placeGhost(current: PageDrag) {
    if (!current.ghost) return;
    const x = current.point.x + GHOST_OFFSET.x;
    const y = current.point.y + GHOST_OFFSET.y;
    current.ghost.style.transform = `translate(${x}px, ${y}px)`;
  }

  win.addEventListener("dragstart", onDragStart, true);
  return () => {
    finish(false);
    stopSwallowingClick?.();
    win.removeEventListener("dragstart", onDragStart, true);
  };
}

function isElement(value: unknown): value is Element {
  return typeof (value as Element | null)?.getAttribute === "function";
}

/** How far a scroller moves this tick for a pointer at `at` between `start` and `end`. */
export function edgeStep(at: number, start: number, end: number): number {
  // A box too short for two bands and a middle would scroll wherever it is held.
  if (end - start < EDGE_PX * 3) return 0;
  if (at < start + EDGE_PX) return -EDGE_STEP_PX;
  return at > end - EDGE_PX ? EDGE_STEP_PX : 0;
}

/** Browsers scroll a list held at its edge during a drag; so does this. */
function scrollAtEdge(win: Window, from: Element, point: Point): void {
  for (let el: Element | null = from; el; el = el.parentElement) {
    const tall = el.scrollHeight > el.clientHeight + 1;
    const wide = el.scrollWidth > el.clientWidth + 1;
    if (!tall && !wide) continue;
    const style = win.getComputedStyle(el);
    const scrolls = (overflow: string) => overflow === "auto" || overflow === "scroll";
    const rect = el.getBoundingClientRect();
    const dy = tall && scrolls(style.overflowY) ? edgeStep(point.y, rect.top, rect.bottom) : 0;
    const dx = wide && scrolls(style.overflowX) ? edgeStep(point.x, rect.left, rect.right) : 0;
    if (dx === 0 && dy === 0) continue;
    el.scrollBy(dx, dy);
    return;
  }
}
