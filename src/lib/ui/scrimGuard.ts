/**
 * Guards a modal scrim against drag-out clicks. A press that starts inside the
 * dialog card (for example, dragging a text selection past the card edge) and
 * releases on the scrim is not a click on the scrim.
 */
export interface ScrimEventLike {
  target: unknown;
  currentTarget: unknown;
}

export interface ScrimGuard {
  onpointerdown(event: ScrimEventLike): void;
  onclick(event: ScrimEventLike): void;
}

/**
 * Returns paired `onpointerdown` and `onclick` handlers for a modal backdrop.
 * `onClose` fires only when both the pointer-down and click landed directly on
 * the scrim element (`event.target === event.currentTarget`).
 */
export function createScrimGuard(onClose: () => void): ScrimGuard {
  let pressedOnScrim = false;
  return {
    onpointerdown(event: ScrimEventLike) {
      pressedOnScrim = event.target === event.currentTarget;
    },
    onclick(event: ScrimEventLike) {
      const hit = pressedOnScrim && event.target === event.currentTarget;
      pressedOnScrim = false;
      if (hit) onClose();
    },
  };
}
