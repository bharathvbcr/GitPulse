/**
 * Shared disclosure trigger attributes and Svelte action.
 *
 * Conditionally mounted panels (`{#if open}`) remove their target element from
 * the DOM while collapsed. Binding a static `aria-controls="panel-id"` on the
 * trigger then leaves a dangling IDREF, which violates WCAG 2.2 SC 4.1.2
 * (Name, Role, Value / axe `aria-valid-attr-value`).
 *
 * Centralizing trigger ARIA state here ensures every disclosure button,
 * toolbar toggle, menu button, and combobox input omits `aria-controls` while
 * closed and exposes the matching `aria-expanded` / `aria-pressed` state and
 * `aria-controls` ID together while open.
 *
 * Prefer spreading `{...disclosureTriggerAttrs(...)}` directly in Svelte
 * markup so attributes render synchronously during SSR and initial mount and
 * remain statically inspectable. Use `use:disclosureTrigger` when an element's
 * attributes must be managed imperatively.
 */

export type DisclosureStateKind = "expanded" | "pressed" | "none";

export type DisclosureHasPopup =
  | "menu"
  | "listbox"
  | "tree"
  | "grid"
  | "dialog"
  | "true"
  | boolean;

export interface DisclosureTriggerOptions {
  /**
   * Whether the controlled region is currently open/mounted.
   * Pass `undefined` when the control is not currently acting as a disclosure
   * trigger (both the state attribute and `aria-controls` are omitted).
   */
  open: boolean | undefined;
  /**
   * The DOM `id` of the controlled region. Emitted as `aria-controls` only
   * while `open` is `true` and `controls` is a non-empty string.
   */
  controls?: string | null;
  /**
   * Which ARIA state attribute tracks `open`:
   * - `"expanded"` (default): sets `aria-expanded`
   * - `"pressed"`: sets `aria-pressed` (for toolbar toggle buttons)
   * - `"none"`: omits both `aria-expanded` and `aria-pressed` (for controls
   *   that convey active state via another attribute such as `aria-current`)
   */
  kind?: DisclosureStateKind;
  /** Optional `aria-haspopup` value for menu, listbox, or dialog triggers. */
  haspopup?: DisclosureHasPopup;
}

export interface DisclosureTriggerAttributes {
  "aria-expanded"?: boolean;
  "aria-pressed"?: boolean;
  "aria-controls"?: string;
  "aria-haspopup"?: DisclosureHasPopup;
}

const MANAGED_ATTRS = [
  "aria-expanded",
  "aria-pressed",
  "aria-controls",
  "aria-haspopup",
] as const;

type ManagedAttr = (typeof MANAGED_ATTRS)[number];

/**
 * Build a plain ARIA attribute object for spreading onto a disclosure trigger:
 *
 * ```svelte
 * <button type="button" {...disclosureTriggerAttrs({ open, controls: "panel-id" })}>
 * ```
 *
 * Unused keys are omitted rather than set to `undefined`, so spreading onto an
 * element that independently sets another ARIA attribute (e.g., a button with
 * both `aria-pressed` for a dock toggle and `aria-expanded` for a hover menu)
 * never clobbers the sibling attribute.
 */
export function disclosureTriggerAttrs(
  options: DisclosureTriggerOptions,
): DisclosureTriggerAttributes {
  const { open, controls, kind = "expanded", haspopup } = options;
  const attrs: DisclosureTriggerAttributes = {};

  if (haspopup !== undefined && haspopup !== false) {
    attrs["aria-haspopup"] = haspopup;
  }

  if (open !== undefined) {
    if (kind === "expanded") {
      attrs["aria-expanded"] = open;
    } else if (kind === "pressed") {
      attrs["aria-pressed"] = open;
    }
  }

  if (open === true && typeof controls === "string" && controls.length > 0) {
    attrs["aria-controls"] = controls;
  }

  return attrs;
}

/**
 * Optional Svelte action for imperatively syncing disclosure trigger ARIA
 * attributes on a DOM element. Duck-typed for Node/SSR safety.
 */
export function disclosureTrigger(
  node: Pick<HTMLElement, "setAttribute" | "removeAttribute">,
  options: DisclosureTriggerOptions,
) {
  if (
    !node ||
    typeof node.setAttribute !== "function" ||
    typeof node.removeAttribute !== "function"
  ) {
    return {
      update(_next: DisclosureTriggerOptions) {},
      destroy() {},
    };
  }

  const owned = new Set<ManagedAttr>();

  const apply = (next: DisclosureTriggerOptions) => {
    const attrs = disclosureTriggerAttrs(next);
    for (const key of MANAGED_ATTRS) {
      const value = attrs[key];
      if (value !== undefined) {
        node.setAttribute(key, String(value));
        owned.add(key);
      } else if (owned.has(key)) {
        node.removeAttribute(key);
        owned.delete(key);
      }
    }
  };

  apply(options);

  return {
    update(next: DisclosureTriggerOptions) {
      apply(next);
    },
    destroy() {
      owned.clear();
    },
  };
}
