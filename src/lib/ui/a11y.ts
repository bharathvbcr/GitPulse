/**
 * Shared accessibility helpers for WCAG 2.2 SC 2.5.3 (Label in Name) compliance.
 */

export interface AccessibleOptionInput {
  /** Unique DOM id referenced by the owning combobox's `aria-activedescendant`. */
  id: string;
  /** Whether this option is currently highlighted/selected in the listbox. */
  selected: boolean;
  /** Whether activating this option is currently disabled. */
  disabled?: boolean;
  /** Optional `data-testid` hook for automated tests and harnesses. */
  testId?: string;
}

/**
 * Returns listbox option semantics for a `<button role="option">` without
 * `aria-label` or `aria-describedby`, so the option's native visible content
 * supplies its accessible name in exact visual order (WCAG Technique G211).
 */
export function accessibleOptionProps(input: AccessibleOptionInput) {
  return {
    id: input.id,
    type: "button" as const,
    role: "option" as const,
    tabindex: -1,
    "aria-selected": input.selected,
    "aria-disabled": Boolean(input.disabled),
    "data-highlighted": input.selected ? "true" : "false",
    ...(input.testId ? { "data-testid": input.testId } : {}),
  };
}
