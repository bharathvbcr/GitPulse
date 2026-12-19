// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
 *
 * Looks live in the `.gp-block-*` rules of `src/app.css`. At rest the chip is a
 * status badge only; the actions sit to its left and open on hover or keyboard
 * focus, so the chip covers as little terminal text as it can.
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
  /** Full meaning for assistive tech; the visible label is terse. Defaults to `title`. */
  ariaLabel?: string;
  onPress: (ev: MouseEvent) => void;
  danger?: boolean;
}

const BUILT = "gpOsc133";

/** Gap between the chip and the right edge of the terminal, in CSS pixels. */
const RIGHT_INSET = "6px";

/** Commands faster than this show a bare check mark; a duration there is noise. */
const QUICK_MS = 500;

export function isBlockFailed(detail: BlockChipDetail): boolean {
  return detail.exitCode !== null && detail.exitCode !== 0;
}

/**
 * Pins the element to the right edge at its content width. Leaves xterm's
 * `display: none` alone, and otherwise lays the row out as a single
 * non-wrapping flex line whose only hit target is the chip inside it.
 */
export function anchorBlockChip(el: HTMLElement): void {
  if (el.style.display !== "none") el.style.display = "flex";
  el.style.width = "auto";
  el.style.left = "auto";
  el.style.right = RIGHT_INSET;
  el.style.flexWrap = "nowrap";
  el.style.whiteSpace = "nowrap";
  el.style.zIndex = "6";
  el.style.pointerEvents = "none";
}

/** "✓ 3.9s", "✓" for a very quick command, "✕ 1 · 3.9s" for a failure. */
export function blockChipLabel(detail: BlockChipDetail): string {
  const dur =
    detail.durationMs !== null && (isBlockFailed(detail) || detail.durationMs >= QUICK_MS)
      ? formatCommandDuration(detail.durationMs)
      : null;
  if (isBlockFailed(detail)) return dur ? `✕ ${detail.exitCode} · ${dur}` : `✕ ${detail.exitCode}`;
  return dur ? `✓ ${dur}` : "✓";
}

/** What a screen reader hears for the chip: the whole sentence, not the glyphs. */
export function blockChipAriaLabel(detail: BlockChipDetail): string {
  const dur = detail.durationMs !== null ? formatCommandDuration(detail.durationMs) : null;
  if (isBlockFailed(detail)) {
    return `Command failed with exit code ${detail.exitCode}${dur ? ` after ${dur}` : ""}`;
  }
  return `Command succeeded${dur ? ` in ${dur}` : ""}`;
}

/** Builds the chip's children once, then re-anchors it on every call. */
export function renderBlockChip(el: HTMLElement, detail: BlockChipDetail, actions: readonly BlockChipAction[]): void {
  anchorBlockChip(el);
  if (el.dataset[BUILT] === "1") return;
  el.dataset[BUILT] = "1";
  const doc = el.ownerDocument;
  el.classList.add("gp-block-deco");

  const chip = doc.createElement("div");
  chip.className = `gp-block-chip ${isBlockFailed(detail) ? "gp-block-chip--fail" : "gp-block-chip--ok"}`;
  chip.setAttribute("role", "group");
  chip.setAttribute("aria-label", blockChipAriaLabel(detail));
  chip.setAttribute("data-testid", "terminal-osc133-chip");

  if (actions.length > 0) {
    const tray = doc.createElement("span");
    tray.className = "gp-block-chip__actions";
    for (const action of actions) {
      const btn = doc.createElement("button");
      btn.type = "button";
      btn.className = `gp-block-chip__btn${action.danger ? " gp-block-chip__btn--danger" : ""}`;
      btn.setAttribute("data-testid", action.testId);
      btn.setAttribute("aria-label", action.ariaLabel ?? action.title);
      btn.textContent = action.label;
      btn.title = action.title;
      // The terminal must not see the press (focus, selection start); the
      // chip's own click is the whole interaction.
      btn.addEventListener("mousedown", (ev) => ev.stopPropagation());
      btn.addEventListener("click", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        action.onPress(ev);
      });
      tray.appendChild(btn);
    }
    chip.appendChild(tray);
  }

  const badge = doc.createElement("span");
  badge.className = "gp-block-chip__badge";
  badge.textContent = blockChipLabel(detail);
  chip.appendChild(badge);
  el.appendChild(chip);
}
