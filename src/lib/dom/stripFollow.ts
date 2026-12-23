// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Whether a strip still follows its active item, or the person has scrolled
 * that item away to look at others.
 *
 * Where the strip stands cannot tell the two apart. When the items get
 * narrower the browser pushes `scrollLeft` back to the new end, and if they
 * grow again before the next frame, all that is left to see is a strip that
 * moved. So a scroll counts as the person's only when it follows something
 * the person did. And as that scroll may start some frames later, an item that
 * is lost in between is not brought back before it is known whether it comes.
 */

/**
 * Frames without a scroll after which one is no longer put down to the last
 * input. Frames, not milliseconds: without a graphics card one frame can take
 * longer than any fixed time. More than one or two, because a smooth scroll
 * starts a few frames after the click that asked for it.
 */
export const HAND_FRAMES = 10;

/** `focusin`: the browser scrolls to what the Tab key focuses. `dragover`: a drag at the edge scrolls with no pointer events. */
const INPUTS = ["wheel", "touchmove", "pointerdown", "pointermove", "click", "keydown", "focusin", "dragover"] as const;

type Listening = Pick<EventTarget, "addEventListener" | "removeEventListener">;

export interface StripFollow {
  /**
   * Asked whenever the strip or an item has changed: must the active item be brought back into view?
   * No for now while a scroll by the person may still come. `again` is called when none has.
   */
  strayed(inView: boolean): boolean;
  /** The active item was brought into view: it is followed from here on, whatever the person did before. */
  revealed(): void;
  stop(): void;
}

/**
 * `host` holds the strip and its scroll buttons, which keep their events to themselves: hence the capture phase.
 * `again` has to look at the strip and ask `strayed` once more.
 */
export function followStrip(scroller: Listening, host: Listening, again: () => void): StripFollow {
  let following = true;
  let scrolledByHand = false;
  let framesLeft = 0;
  let frame = 0;
  let putOff = false;

  const countDown = () => {
    framesLeft -= 1;
    frame = framesLeft > 0 ? requestAnimationFrame(countDown) : 0;
    if (!frame && putOff) again();
  };
  const arm = () => {
    framesLeft = HAND_FRAMES;
    if (!frame) frame = requestAnimationFrame(countDown);
  };
  const disarm = () => {
    if (frame) cancelAnimationFrame(frame);
    frame = framesLeft = 0;
    putOff = false;
  };
  const onInput = (event: Event) => {
    // A pointer that only passes over the strip scrolls nothing.
    if (event.type === "pointermove" && !(event as PointerEvent).buttons) return;
    arm();
  };
  const onScroll = () => {
    if (!framesLeft) return;
    scrolledByHand = true;
    // Momentum and smooth scrolling go on without further input.
    arm();
  };
  for (const type of INPUTS) host.addEventListener(type, onInput, { capture: true, passive: true });
  scroller.addEventListener("scroll", onScroll, { passive: true });

  return {
    strayed(inView) {
      if (inView) following = true;
      else if (scrolledByHand) following = false;
      putOff = following && !inView && framesLeft > 0;
      if (putOff) return false;
      scrolledByHand = false;
      return following && !inView;
    },
    revealed() {
      following = true;
      scrolledByHand = false;
      disarm();
    },
    stop() {
      disarm();
      for (const type of INPUTS) host.removeEventListener(type, onInput, { capture: true });
      scroller.removeEventListener("scroll", onScroll);
    },
  };
}
