// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { observeResize } from "./observeResize";

/** Whether text of this width loses its start in a box of that width. Fractions of a pixel cut nothing. */
export function startIsCut(textWidth: number, boxWidth: number): boolean {
  return textWidth > boxWidth + 1;
}

/**
 * Says on `node` (`data-cut`) that the start of the text in it does not fit. `node` holds a box that
 * lines the text up at its end and clips it: the end is in view by layout alone, also when nothing
 * here runs. A right-to-left box with an ellipsis does the same in Blink, but engines differ in it.
 *
 * The mark is what keeps `evilbank.example` from being read as `bank.example`, so it stands from the
 * start and goes only once the text was measured to fit. No text at all loses nothing.
 */
export function cutStart(node: HTMLElement, _text: string) {
  const box = node.querySelector<HTMLElement>("[data-cut-box]");
  const text = box?.firstElementChild;
  const measure = () => {
    const fits = !!box && !!text && (text.textContent === "" || (box.clientWidth > 0 && !startIsCut(text.getBoundingClientRect().width, box.clientWidth)));
    node.toggleAttribute("data-cut", !fits);
  };
  measure();
  // The row's width decides, and the text's own: a font that arrives late changes it.
  const stop = box && text ? observeResize([node.parentElement ?? node, box, text], measure) : () => {};
  // Svelte tells before it puts the new text in, so that is measured after: still in the same frame.
  return { update: (_next: string) => { node.toggleAttribute("data-cut", true); queueMicrotask(measure); }, destroy: stop };
}
