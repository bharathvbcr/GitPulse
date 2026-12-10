<script lang="ts" module>
  import type { DismissReason } from "../../ui/popover";

  /**
   * Whether closing a popover dialog for `reason` should restore focus back to
   * its anchor trigger. Escape and programmatic closes (selection, toggle)
   * return focus to the trigger; passive or external dismissals (outside click,
   * contextmenu, scroll, resize) leave focus where the user moved it.
   */
  export function shouldRestoreFocusOnDismiss(reason: DismissReason | "programmatic"): boolean {
    return reason === "escape" || reason === "programmatic";
  }
</script>

<script lang="ts">
  /**
   * Shared anchored dialog shell for Mavi popovers.
   *
   * Encapsulates body portaling, anchored placement/dismissal (popover action),
   * modal keyboard focus trapping (`trapFocus`), shared popup enter/exit
   * transitions, `role="dialog"`, `tabindex="-1"`, and automatic trigger focus
   * restoration on Escape or programmatic close.
   */
  import type { Snippet } from "svelte";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popupEnter } from "../../ui/headerMotion";
  import { trapFocus } from "../../ui/focusTrap";
  import {
    popover,
    popoverExit,
    restoreFocusTo,
    type DismissReason,
    type PopoverOptions,
  } from "../../ui/popover";

  let {
    open = $bindable(false),
    anchor,
    label,
    place = "below",
    align = "start",
    gap = 6,
    inset = 8,
    widthClass = "w-80",
    maxHeight,
    panelClass = "",
    inside,
    revision,
    dismissable = true,
    testId,
    initialFocus,
    onDismiss,
    onkeydown,
    panelEl = $bindable<HTMLDivElement | undefined>(undefined),
    children,
  }: {
    open?: boolean;
    /** Trigger element the dialog is anchored to and restores focus to on close. */
    anchor: HTMLElement | null | undefined;
    /** Accessible name for `role="dialog"`. */
    label: string;
    place?: "above" | "below";
    align?: "start" | "end";
    gap?: number;
    inset?: number;
    /** Tailwind width utility class (e.g. `w-72`, `w-80`). */
    widthClass?: string;
    /** Optional CSS `max-height` value; enables vertical scrolling when set. */
    maxHeight?: string;
    /** Optional extra classes appended to the dialog panel. */
    panelClass?: string;
    /** Selector for caller-owned elements (such as the trigger wrapper) that count as inside. */
    inside?: string;
    /** Value whose change triggers popover re-measurement/re-anchoring. */
    revision?: unknown;
    /** When false, Escape and outside dismissal are ignored (e.g. while an async submission runs). */
    dismissable?: boolean;
    testId?: string;
    /** Preferred element to focus when the dialog opens; falls back to first focusable or the shell. */
    initialFocus?: () => HTMLElement | null;
    /** Fired when the popover is dismissed by Escape, outside click, scroll, or resize. */
    onDismiss?: (reason: DismissReason) => void;
    /** Optional keydown handler on the dialog panel (e.g. roving arrow keys). */
    onkeydown?: (event: KeyboardEvent) => void;
    /** Bindable reference to the rendered dialog element while open. */
    panelEl?: HTMLDivElement | undefined;
    children: Snippet;
  } = $props();

  const dialogUid = $props.id();
  const dialogSelector = `[data-mavi-popover-dialog="${dialogUid}"]`;

  let lastDismissReason: DismissReason | null = null;
  let wasOpen = false;

  const popoverOptions: PopoverOptions = $derived({
    anchor: { kind: "element", element: anchor, gap, place, align },
    inset,
    revision,
    dismiss: {
      inside: inside ? `${inside}, ${dialogSelector}` : dialogSelector,
      escape: "capture",
      resize: true,
    },
    onDismiss: (reason) => {
      if (!dismissable) return;
      lastDismissReason = reason;
      open = false;
      onDismiss?.(reason);
    },
  });

  $effect(() => {
    if (open) {
      wasOpen = true;
      lastDismissReason = null;
      return;
    }
    if (wasOpen) {
      wasOpen = false;
      const reason = lastDismissReason ?? "programmatic";
      lastDismissReason = null;
      if (shouldRestoreFocusOnDismiss(reason)) {
        restoreFocusTo(anchor);
      }
    }
  });

  function trapped(node: HTMLElement) {
    return trapFocus(node, {
      initial: () => initialFocus?.() ?? null,
    });
  }
</script>

{#if open}
  <!-- `use:portal` precedes `use:popover` so placement measures the node after it moves to `body`.
       `use:trapped` precedes `use:popover` so its Tab handler runs first and calls preventDefault;
       the popover action's own dialog Tab trap then sees `defaultPrevented` and steps aside,
       so one Tab press moves focus exactly once. -->
  <div
    bind:this={panelEl}
    use:portal={"body"}
    use:trapped
    use:popover={popoverOptions}
    in:popupEnter
    out:popoverExit
    data-mavi-popover-dialog={dialogUid}
    data-testid={testId}
    class="fixed gp-menu {widthClass} {panelClass}"
    class:overflow-y-auto={Boolean(maxHeight)}
    style:z-index={LAYERS.MENU}
    style:max-height={maxHeight}
    role="dialog"
    aria-label={label}
    tabindex="-1"
    {onkeydown}
  >
    {@render children()}
  </div>
{/if}
