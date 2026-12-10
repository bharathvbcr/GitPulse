<script lang="ts" module>
  import { cycleFocus, enumerateFocusables } from "../ui/focusTrap";
  import { restoreFocusTo, type PopoverAnchor } from "../ui/popover";

  function isHtmlElement(value: unknown): value is HTMLElement {
    return typeof HTMLElement !== "undefined" && value instanceof HTMLElement;
  }

  /**
   * Whether `document.activeElement` currently sits on `node` or inside its subtree.
   * Duck-typed so unit tests can exercise it in plain Node with minimal DOM doubles.
   */
  export function isFocusInside(node: { contains?: (target: unknown) => boolean }): boolean {
    if (typeof document === "undefined") return false;
    const active = document.activeElement;
    if (!active) return false;
    return active === node || (typeof node.contains === "function" && node.contains(active));
  }

  /**
   * Resolve which element should regain focus when a non-modal popover closes.
   * Explicit `restoreTo` wins; otherwise an element anchor's trigger is used so
   * Escape restoration works identically in WebKit/WKWebView (where mouse clicks
   * do not focus `<button>` elements).
   */
  export function resolveRestoreTarget(
    restoreTo: HTMLElement | null | undefined,
    anchor: PopoverAnchor | undefined,
  ): HTMLElement | null {
    if (restoreTo) return restoreTo;
    if (anchor?.kind === "element" && anchor.element) return anchor.element;
    return null;
  }

  export interface PopoverFocusOptions {
    /** Whether focus moves into the dialog on mount (defaults to `true`). */
    autofocus?: boolean;
    /** Preferred initial-focus target; falls back to first focusable or the container. */
    initial?: () => HTMLElement | null;
    /** Target element to restore focus to on close; falls back to the opener activeElement. */
    restoreTo?: () => HTMLElement | null | undefined;
    /** Whether teardown should restore focus (false for outside pointer clicks). */
    shouldRestore?: (node: HTMLElement) => boolean;
  }

  /**
   * Svelte action: non-modal popover dialog focus management.
   *
   * On mount, moves focus inside `node` (`initial()` -> first focusable from
   * `enumerateFocusables` -> `node` itself when `tabindex` is set) and traps
   * Tab / Shift+Tab within `node` using `cycleFocus`. On destroy, restores
   * focus via `restoreFocusTo` only when `shouldRestore(node)` returns true,
   * so Escape and internal closes return focus to the trigger without stealing
   * focus back after an outside pointer click.
   */
  export function popoverFocus(node: HTMLElement, options: PopoverFocusOptions = {}) {
    if (typeof document === "undefined") {
      return { update(_next: PopoverFocusOptions) {}, destroy() {} };
    }

    const previous = isHtmlElement(document.activeElement) ? document.activeElement : null;
    let config = options;

    const placeInitialFocus = () => {
      if (config.autofocus === false) return;
      const preferred = config.initial?.() ?? null;
      if (isHtmlElement(preferred)) {
        preferred.focus();
        return;
      }
      const first = enumerateFocusables(node).find((el): el is HTMLElement => isHtmlElement(el));
      if (first) first.focus();
      else if (node.hasAttribute("tabindex")) node.focus();
    };

    function onKeyDown(event: KeyboardEvent) {
      if (event.key !== "Tab" || event.altKey || event.ctrlKey || event.metaKey) {
        return;
      }
      event.preventDefault();
      cycleFocus(node, !event.shiftKey);
    }

    node.addEventListener("keydown", onKeyDown);
    placeInitialFocus();

    return {
      update(next: PopoverFocusOptions) {
        config = next;
      },
      destroy() {
        node.removeEventListener("keydown", onKeyDown);
        const allowRestore = config.shouldRestore ? config.shouldRestore(node) : true;
        if (!allowRestore) return;
        const target = config.restoreTo?.() ?? previous;
        restoreFocusTo(target);
      },
    };
  }
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { portal } from "../dom/portal";
  import { popupEnter } from "../ui/headerMotion";
  import { LAYERS } from "../ui/layers";
  import {
    popover,
    popoverExit,
    type DismissReason,
    type PopoverDismissOptions,
    type PopoverOptions,
  } from "../ui/popover";

  type AccessibleName =
    | { label: string; labelledBy?: never }
    | { labelledBy: string; label?: never };

  export type PopoverDialogProps = AccessibleName & {
    open?: boolean;
    anchor?: PopoverAnchor;
    estimate?: { width: number; height: number };
    inset?: number;
    revision?: unknown;
    dismiss?: PopoverDismissOptions;
    /** Set false to block outside-click and Escape dismissal (e.g. while submitting). */
    dismissable?: boolean;
    /** Preferred element to focus on open; falls back to first focusable or the dialog. */
    initialFocus?: () => HTMLElement | null;
    /** Element to restore focus to on Escape or internal close; defaults to `anchor.element`. */
    restoreTo?: HTMLElement | null | undefined;
    class?: string;
    style?: string;
    dataAttrs?: Record<string, string | boolean | undefined>;
    testId?: string;
    onclose?: (reason?: DismissReason) => void;
    children: Snippet;
    [key: `data-${string}`]: string | boolean | number | undefined;
  };

  /**
   * Shared shell for portaled non-modal `role="dialog"` popovers.
   *
   * Mirrors `Dialog.svelte` for anchored/floating dialogs: owns portal mounting
   * to `document.body`, placement and dismissal via `use:popover`, enter/exit
   * motion (`in:popupEnter` / `out:popoverExit`), `LAYERS.MENU` stacking,
   * required ARIA naming (`label` or `labelledBy`), initial focus entry,
   * Tab/Shift+Tab cycling, and trigger focus restoration on Escape or internal
   * close (skipping restoration on outside pointer clicks).
   */
  let {
    open = $bindable(false),
    label,
    labelledBy,
    anchor,
    estimate,
    inset,
    revision,
    dismiss,
    dismissable = true,
    initialFocus,
    restoreTo,
    class: className = "",
    style,
    dataAttrs,
    testId,
    onclose,
    children,
    ...rest
  }: PopoverDialogProps = $props();

  let lastDismissReason: DismissReason | null = null;
  let openerOnMount: HTMLElement | null = null;

  function handleDismiss(reason: DismissReason) {
    if (!dismissable) return;
    lastDismissReason = reason;
    open = false;
    if (reason === "escape") {
      restoreFocusTo(resolveRestoreTarget(restoreTo, anchor) ?? openerOnMount);
    }
    onclose?.(reason);
  }

  const popoverConfig = $derived<PopoverOptions>({
    anchor,
    estimate,
    inset,
    revision,
    dismiss: {
      escape: "capture",
      ...dismiss,
    },
    onDismiss: handleDismiss,
  });

  const extraAttrs = $derived({
    ...(dataAttrs ?? {}),
    ...rest,
    ...(testId !== undefined ? { "data-testid": testId } : {}),
  });

  function manageFocus(node: HTMLElement) {
    // Fresh mount: clear any dismiss reason from a prior open cycle.
    lastDismissReason = null;
    openerOnMount =
      typeof document !== "undefined" &&
      typeof HTMLElement !== "undefined" &&
      document.activeElement instanceof HTMLElement
        ? document.activeElement
        : null;
    return popoverFocus(node, {
      initial: initialFocus,
      restoreTo: () => resolveRestoreTarget(restoreTo, anchor),
      shouldRestore: (el) => lastDismissReason === null && isFocusInside(el),
    });
  }
</script>

{#if open}
  <!-- Action order matters: `use:portal` moves the node to `<body>` before
       `use:popover` measures/places it and before `use:manageFocus` focuses it
       (moving a focused node via appendChild drops focus to `<body>`). -->
  <div
    use:portal={"body"}
    use:popover={popoverConfig}
    use:manageFocus
    in:popupEnter
    out:popoverExit
    role="dialog"
    tabindex="-1"
    aria-label={label}
    aria-labelledby={labelledBy}
    class={className}
    {style}
    style:z-index={LAYERS.MENU}
    {...extraAttrs}
  >
    {@render children()}
  </div>
{/if}
