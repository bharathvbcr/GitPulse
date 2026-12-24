// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Kept mounted but not shown: `.hidden` surfaces, and what `inert` covers. */
const OUT_OF_SIGHT = "[inert], .hidden";

function shown(element: Element): boolean {
  if (element.closest(OUT_OF_SIGHT)) return false;
  // Where the webview can say, any other way of not being drawn counts too.
  return element.checkVisibility?.({ visibilityProperty: true }) !== false;
}

/**
 * Whether nothing is in front of `card`, so that a window-wide shortcut may
 * answer it. Something is while Fleet, Tasks or Agents is in front of the
 * repository surface, under the expanded terminal dock, or behind a modal
 * (Settings, the command palette, a confirmation). A card scrolled out of view
 * still counts as reached.
 */
export function reachesReader(card: Element | undefined): boolean {
  if (!card?.isConnected || !shown(card)) return false;
  const modals = card.ownerDocument.querySelectorAll('[aria-modal="true"]');
  return !Array.from(modals).some((modal) => !modal.contains(card) && shown(modal));
}
