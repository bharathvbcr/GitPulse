/**
 * Shared ARIA combobox/listbox ID and attribute controller for Mavi's inline
 * trigger menus (`/`, `@`, `&`). Both `MaviComposer` and `MaviNewThread` derive
 * their textarea combobox attributes and `MaviTriggerMenu` listbox/option IDs
 * from this helper so `aria-controls` and `aria-activedescendant` never drift.
 */

export interface TriggerComboboxIds {
  readonly listboxId: string;
  optionId: (index: number) => string;
}

export interface TriggerComboboxInput {
  /** Stable per-component ID (e.g. from `$props.id()`). */
  uid: string;
  /** Whether the trigger listbox is currently open and rendered. */
  open: boolean;
  /** Number of rendered option items in the active trigger list. */
  itemCount: number;
  /** Currently highlighted option index (0-based). */
  activeIndex: number;
}

export interface TriggerComboboxAttributes {
  role: "combobox";
  "aria-expanded": boolean;
  "aria-controls": string | undefined;
  "aria-autocomplete": "list";
  "aria-activedescendant": string | undefined;
}

/** Deterministic listbox ID for a Mavi trigger menu instance. */
export function triggerListboxId(uid: string): string {
  return `mavi-trigger-listbox-${uid}`;
}

/** Deterministic option ID for the `index`-th option inside a Mavi trigger menu. */
export function triggerOptionId(uid: string, index: number): string {
  return `mavi-trigger-option-${uid}-${index}`;
}

/** Creates paired listbox and option ID helpers for a single composer instance. */
export function createTriggerComboboxIds(uid: string): TriggerComboboxIds {
  const listboxId = triggerListboxId(uid);
  return {
    listboxId,
    optionId: (index: number) => triggerOptionId(uid, index),
  };
}

/**
 * Returns the ARIA combobox attributes to bind on a composer `<textarea>`.
 * `aria-controls` and `aria-activedescendant` are omitted while the menu is
 * closed (or empty) so assistive technology never follows a dangling ID.
 */
export function triggerComboboxAttrs(input: TriggerComboboxInput): TriggerComboboxAttributes {
  const { uid, open, itemCount, activeIndex } = input;
  const hasActiveOption = open && itemCount > 0 && activeIndex >= 0 && activeIndex < itemCount;
  return {
    role: "combobox",
    "aria-expanded": open,
    "aria-controls": open ? triggerListboxId(uid) : undefined,
    "aria-autocomplete": "list",
    "aria-activedescendant": hasActiveOption ? triggerOptionId(uid, activeIndex) : undefined,
  };
}
