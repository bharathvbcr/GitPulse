// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Scrolling done by the page instead of by WebKit, on macOS.
 *
 * WebKit there scrolls an `overflow: auto` box outside the web process, so on a
 * loaded machine a list moves past the rows that process has painted and is
 * blank until it runs again. Only `overflow: hidden` stops that: a box the
 * page scrolls from a wheel listener goes blank all the same while it is
 * `auto`. A `hidden` box has no scrollbar and no scroll keys, so this does the
 * wheel, the keys and a selection dragged past the edge, and
 * `ScrollThumb.svelte` draws the bar.
 *
 * A box that scrolls both ways has to be taken over both ways: left `auto`
 * sideways, WebKit still moves it, and it still goes blank when flung down.
 */

import { isMacOS } from "../platform";
import { OWNED_SCROLL, scrollsOnAxis, wheelDeltaPixels, type OverflowAxis } from "./overflowHint";

/** Sub-pixel movement not worth claiming an event for. */
const EPS = 0.5;
/** A wheel event this soon after the last belongs to the same gesture. */
export const GESTURE_GAP_MS = 150;
const ARROW_PX = 40;

/**
 * The box the current gesture scrolls. A list that slides under a pointer does
 * not take the wheel from the panel being scrolled, and a fling that reaches a
 * list's end does not carry on into the panel around it.
 */
let gesture: { el: Element; at: number } | null = null;

/** The same measures on either axis. */
function extent(el: Element, axis: OverflowAxis) {
  return axis === "y"
    ? { at: el.scrollTop, view: el.clientHeight, content: el.scrollHeight }
    : { at: el.scrollLeft, view: el.clientWidth, content: el.scrollWidth };
}

function scrollTo(el: Element, axis: OverflowAxis, to: number): void {
  if (axis === "y") el.scrollTop = to;
  else el.scrollLeft = to;
}

function roomToward(el: Element, axis: OverflowAxis, delta: number): boolean {
  const { at, view, content } = extent(el, axis);
  return delta < 0 ? at > EPS : at < content - view - EPS;
}

/** Whether a box between `from` and `el` would take this scroll itself. */
function innerTakes(from: EventTarget | null, el: Element, axis: OverflowAxis, delta: number): boolean {
  if (!(from instanceof Element)) return false;
  for (let node: Element | null = from; node && node !== el; node = node.parentElement) {
    const { view, content } = extent(node, axis);
    if (content > view + 1 && roomToward(node, axis, delta) && scrollsOnAxis(node, getComputedStyle(node), axis)) {
      return true;
    }
  }
  return false;
}

/** How far down a scroll key moves a box, or null for a key that is not one. */
export function keyScrollTarget(
  event: Pick<KeyboardEvent, "key" | "shiftKey" | "metaKey" | "altKey" | "ctrlKey">,
  box: Pick<Element, "scrollTop" | "scrollHeight" | "clientHeight">,
): number | null {
  if (event.altKey || event.ctrlKey) return null;
  const max = Math.max(0, box.scrollHeight - box.clientHeight);
  // WebKit keeps a strip of the last page in view.
  const page = Math.max(box.clientHeight * 0.875, box.clientHeight - 40);
  const to = (top: number) => Math.min(max, Math.max(0, top));
  if (event.metaKey) {
    if (event.key === "ArrowUp") return 0;
    return event.key === "ArrowDown" ? max : null;
  }
  switch (event.key) {
    case "ArrowUp": return to(box.scrollTop - ARROW_PX);
    case "ArrowDown": return to(box.scrollTop + ARROW_PX);
    case "PageUp": return to(box.scrollTop - page);
    case "PageDown": return to(box.scrollTop + page);
    case " ": return to(box.scrollTop + (event.shiftKey ? -page : page));
    case "Home": return 0;
    case "End": return max;
    default: return null;
  }
}

/** The same for the keys that move a box sideways. */
export function keyScrollLeft(
  event: Pick<KeyboardEvent, "key" | "shiftKey" | "metaKey" | "altKey" | "ctrlKey">,
  box: Pick<Element, "scrollLeft" | "scrollWidth" | "clientWidth">,
): number | null {
  if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return null;
  if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return null;
  const max = Math.max(0, box.scrollWidth - box.clientWidth);
  return Math.min(max, Math.max(0, box.scrollLeft + (event.key === "ArrowLeft" ? -ARROW_PX : ARROW_PX)));
}

const TYPES_INTO = "input,textarea,select,[contenteditable]:not([contenteditable=false])";
const PRESSED_BY_SPACE = "button,summary,[role=button],[role=checkbox],[role=switch],[role=menuitem],[role=tab],[role=option]";

/** How far a selection held `past` the edge scrolls in one frame. */
export function selectionStep(past: number): number {
  return Math.sign(past) * Math.min(40, 2 + Math.abs(past) / 3);
}

/** Presses a nested box is already following, by axis. */
const pressed = { x: new WeakSet<Event>(), y: new WeakSet<Event>() };

/**
 * Follows one press that may become a text selection. WebKit scrolls an `auto`
 * box when a selection is dragged out of it, and leaves a `hidden` one alone.
 */
function followSelection(press: MouseEvent, el: HTMLElement, axis: OverflowAxis): () => void {
  let pointer = press;
  let selecting = false;
  let frame = 0;
  const step = () => {
    frame = 0;
    const box = el.getBoundingClientRect();
    const { at, view } = extent(el, axis);
    const [point, start] = axis === "y" ? [pointer.clientY, box.top] : [pointer.clientX, box.left];
    const past = point < start ? point - start : Math.max(0, point - start - view);
    const selection = getSelection();
    selecting ||= selection !== null && !selection.isCollapsed && el.contains(selection.anchorNode);
    if (!selecting || !selection || past === 0 || !roomToward(el, axis, past)) return;
    scrollTo(el, axis, at + selectionStep(past));
    // The pointer has not moved, so the selection has to be taken along.
    const inside = (value: number, from: number, size: number) => Math.min(from + size - 1, Math.max(from + 1, value));
    const caret = document.caretRangeFromPoint?.(
      inside(pointer.clientX, box.left, el.clientWidth),
      inside(pointer.clientY, box.top, el.clientHeight),
    );
    if (caret && selection.anchorNode && el.contains(caret.startContainer)) {
      selection.extend(caret.startContainer, caret.startOffset);
    }
    frame = requestAnimationFrame(step);
  };
  const move = (event: MouseEvent) => {
    if (!(event.buttons & 1)) return stop();
    pointer = event;
    if (!frame) frame = requestAnimationFrame(step);
  };
  const stop = () => {
    cancelAnimationFrame(frame);
    window.removeEventListener("mousemove", move);
    for (const type of ["mouseup", "blur", "dragstart"]) window.removeEventListener(type, stop, true);
  };
  window.addEventListener("mousemove", move);
  for (const type of ["mouseup", "blur", "dragstart"]) window.addEventListener(type, stop, true);
  return stop;
}

type KeyAnswer = (event: KeyboardEvent, from: Element | null) => void;

/** What answers the scroll keys for each box the page scrolls. */
const keyAnswers = new WeakMap<Element, Set<KeyAnswer>>();
/** The boxes around the last press, innermost first. */
let lastPressed: HTMLElement[] = [];
/** How many boxes a document has. Its listeners live as long as there is one. */
const boxesIn = new WeakMap<Document, number>();

function onDocumentPress(event: MouseEvent): void {
  lastPressed = [];
  for (let node = event.target instanceof Element ? event.target : null; node; node = node.parentElement) {
    if (keyAnswers.has(node)) lastPressed.push(node as HTMLElement);
  }
}

/**
 * With nothing focused a key goes to the body, past every list. WebKit then
 * scrolls the box pressed last, but only one it scrolls itself. The boxes are
 * remembered and not the row: a virtual list drops the row once it scrolls.
 */
function onDocumentKey(event: KeyboardEvent): void {
  const doc = event.currentTarget as Document;
  if (event.target !== doc.body && event.target !== doc.documentElement) return;
  for (const el of lastPressed) {
    // A pane kept mounted while another is shown has no size.
    if (!el.isConnected || el.clientHeight === 0) continue;
    keyAnswers.get(el)?.forEach((answer) => answer(event, null));
  }
}

function answerKeys(el: HTMLElement, answer: KeyAnswer): () => void {
  const doc = el.ownerDocument;
  const answers = keyAnswers.get(el) ?? new Set<KeyAnswer>();
  keyAnswers.set(el, answers.add(answer));
  const before = boxesIn.get(doc) ?? 0;
  boxesIn.set(doc, before + 1);
  if (before === 0) {
    // Captured: a row may keep its press to itself.
    doc.addEventListener("mousedown", onDocumentPress, true);
    doc.addEventListener("keydown", onDocumentKey);
  }
  return () => {
    answers.delete(answer);
    if (answers.size === 0) {
      keyAnswers.delete(el);
      lastPressed = lastPressed.filter((box) => box !== el);
    }
    const left = (boxesIn.get(doc) ?? 1) - 1;
    boxesIn.set(doc, left);
    if (left === 0) {
      doc.removeEventListener("mousedown", onDocumentPress, true);
      doc.removeEventListener("keydown", onDocumentKey);
    }
  };
}

/** Takes over a box's scrolling along one axis on macOS; elsewhere it does nothing. */
export function ownScroll(el: HTMLElement, axis: OverflowAxis, mac = isMacOS()): () => void {
  if (!mac) return () => {};
  const keyTarget = (event: KeyboardEvent) => (axis === "y" ? keyScrollTarget(event, el) : keyScrollLeft(event, el));

  const onWheel = (event: WheelEvent) => {
    if (event.defaultPrevented || event.ctrlKey || event.metaKey) return;
    // The longer way is the way meant. Each axis answers only for itself.
    const [delta, across] = axis === "y" ? [event.deltaY, event.deltaX] : [event.deltaX, event.deltaY];
    if (!Number.isFinite(delta) || Math.abs(delta) <= Math.abs(across)) return;
    const live = gesture && event.timeStamp - gesture.at < GESTURE_GAP_MS ? gesture : null;
    // The panel around this list is mid-gesture: leave the event to it.
    if (live && live.el !== el && live.el.contains(el)) return;
    if (live?.el !== el && innerTakes(event.target, el, axis, delta)) return;
    if (roomToward(el, axis, delta)) {
      const { at, view } = extent(el, axis);
      scrollTo(el, axis, at + wheelDeltaPixels(delta, event.deltaMode, view));
    } else if (live?.el !== el) {
      return;
    }
    gesture = { el, at: event.timeStamp };
    event.preventDefault();
  };

  // Decided after every other listener has run: a list that moves its own
  // selection with the arrows cancels the key, often further up the page.
  const answerKey: KeyAnswer = (event, target) => {
    if (target?.closest(TYPES_INTO) || (event.key === " " && target?.closest(PRESSED_BY_SPACE))) return;
    if (keyTarget(event) === null) return;
    setTimeout(() => {
      if (event.defaultPrevented || keyed.has(event)) return;
      const to = keyTarget(event);
      const { at } = extent(el, axis);
      if (to === null || Math.abs(to - at) < EPS || innerTakes(target, el, axis, to - at)) return;
      keyed.add(event);
      scrollTo(el, axis, to);
    }, 0);
  };
  const onKey = (event: KeyboardEvent) => answerKey(event, event.target instanceof Element ? event.target : null);

  let unfollow = () => {};
  const onPress = (event: MouseEvent) => {
    const { view, content } = extent(el, axis);
    if (event.button !== 0 || event.defaultPrevented || content <= view + 1 || pressed[axis].has(event)) return;
    pressed[axis].add(event);
    unfollow();
    unfollow = followSelection(event, el, axis);
  };

  el.addEventListener("wheel", onWheel, { passive: false });
  el.addEventListener("mousedown", onPress);
  el.addEventListener("keydown", onKey);
  const stopAnswering = answerKeys(el, answerKey);
  el.toggleAttribute(OWNED_SCROLL[axis], true);
  return () => {
    el.removeEventListener("wheel", onWheel);
    el.removeEventListener("keydown", onKey);
    stopAnswering();
    el.removeEventListener("mousedown", onPress);
    unfollow();
    el.toggleAttribute(OWNED_SCROLL[axis], false);
    if (gesture?.el === el) gesture = null;
  };
}

/** Keys a nested list has already answered. */
const keyed = new WeakSet<Event>();

/** The bar's thumb, along the bar. */
export interface Thumb {
  start: number;
  length: number;
}

export const MIN_THUMB_PX = 24;

/** Where the bar's thumb sits in a track as long as the box, or null when everything fits. */
export function thumbFor(scrolled: number, view: number, content: number): Thumb | null {
  if (!(view > 0) || !(content > view + 1)) return null;
  const length = Math.min(view, Math.max(MIN_THUMB_PX, (view * view) / content));
  const at = Math.min(1, Math.max(0, scrolled / (content - view)));
  return { start: at * (view - length), length };
}

/** The scroll position that puts the thumb's start at `start`. */
export function scrollForThumb(start: number, view: number, content: number): number {
  const thumb = thumbFor(0, view, content);
  const travel = thumb ? view - thumb.length : 0;
  if (travel <= 0) return 0;
  return Math.min(1, Math.max(0, start / travel)) * (content - view);
}
