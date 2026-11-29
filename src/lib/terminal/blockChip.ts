/**
 * The chip drawn at the right end of a finished command's prompt row (OSC 133).
 *
 * xterm's BufferDecorationRenderer owns the decoration element's geometry and
 * re-applies it on EVERY render: `display` (`none` when the marker row is out of
 * view or the alt buffer is up, `block` otherwise), `width` (cells x cell width)
 * and `right`/`left` (`right` is cleared when the x offset is 0, which drops a
 * right-anchored element to the left edge). So the DOM is built once, but the
 * position is re-asserted on each render; nothing here relies on xterm leaving
 * a style alone.
 */

import { formatCommandDuration } from "./commandBlocks";

export interface BlockChipDetail {
  exitCode: number | null;
  durationMs: number | null;
}

export interface BlockChipAction {
  testId: string;
  label: string;
  title: string;
  onPress: (ev: MouseEvent) => void;
  danger?: boolean;
}

const BUILT = "gpOsc133";

/** Gap between the chip and the right edge of the terminal, in CSS pixels. */
const RIGHT_INSET = "6px";

/**
 * Pins the element to the right edge at its content width. Leaves xterm's
 * `display: none` alone, and otherwise lays the chip out as one non-wrapping row.
 */
export function anchorBlockChip(el: HTMLElement): void {
  if (el.style.display !== "none") el.style.display = "inline-flex";
  el.style.width = "auto";
  el.style.left = "auto";
  el.style.right = RIGHT_INSET;
  el.style.flexWrap = "nowrap";
  el.style.whiteSpace = "nowrap";
  el.style.zIndex = "6";
  el.style.pointerEvents = "auto";
}

export function blockChipLabel(detail: BlockChipDetail): string {
  const failed = detail.exitCode !== null && detail.exitCode !== 0;
  const dur = detail.durationMs !== null ? ` ${formatCommandDuration(detail.durationMs)}` : "";
  return failed ? `✕ exit ${detail.exitCode}${dur}` : `✓${dur || " ok"}`;
}

/** Builds the chip's children once, then re-anchors it on every call. */
export function renderBlockChip(el: HTMLElement, detail: BlockChipDetail, actions: readonly BlockChipAction[]): void {
  anchorBlockChip(el);
  if (el.dataset[BUILT] === "1") return;
  el.dataset[BUILT] = "1";
  const failed = detail.exitCode !== null && detail.exitCode !== 0;
  el.style.alignItems = "center";
  el.style.gap = "4px";
  el.style.padding = "0 5px";
  el.style.borderRadius = "4px";
  el.style.fontSize = "10px";
  el.style.lineHeight = "16px";
  el.classList.add("font-mono");
  el.style.background = failed ? "rgba(244, 63, 94, 0.16)" : "rgba(16, 185, 129, 0.14)";
  el.style.border = failed ? "1px solid rgba(244, 63, 94, 0.35)" : "1px solid rgba(16, 185, 129, 0.3)";
  el.style.color = failed ? "#fda4af" : "#6ee7b7";

  const badge = el.ownerDocument.createElement("span");
  badge.textContent = blockChipLabel(detail);
  el.appendChild(badge);

  for (const action of actions) {
    const btn = el.ownerDocument.createElement("button");
    btn.type = "button";
    btn.setAttribute("data-testid", action.testId);
    btn.textContent = action.label;
    btn.title = action.title;
    btn.style.marginLeft = "2px";
    btn.style.padding = "0 4px";
    btn.style.borderRadius = "3px";
    btn.style.background = action.danger ? "rgba(244, 63, 94, 0.22)" : "rgba(148, 163, 184, 0.16)";
    btn.style.color = action.danger ? "#ffe4e6" : "inherit";
    btn.style.cursor = "pointer";
    btn.addEventListener("mousedown", (ev) => ev.stopPropagation());
    btn.addEventListener("click", (ev) => {
      ev.preventDefault();
      ev.stopPropagation();
      action.onPress(ev);
    });
    el.appendChild(btn);
  }
}
