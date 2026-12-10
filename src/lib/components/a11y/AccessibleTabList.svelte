<script lang="ts">
  /**
   * Headless accessible tablist primitive enforcing strict WAI-ARIA 1.2
   * `role="tablist"` -> `role="tab"` DOM ownership.
   *
   * - Secondary controls (close, dirty preview, split-view, inline rename,
   *   overflow triggers) render in the sibling `actions` snippet OUTSIDE
   *   `role="tablist"`, never inside it.
   * - Optional `ScrollCue` renders as a sibling OUTSIDE `role="tablist"`,
   *   avoiding non-tab `<button>` children inside the tablist.
   * - Roving keyboard focus (`ArrowLeft`, `ArrowRight`, `Home`, `End`) moves
   *   across `[role="tab"]` descendants via `nextRovingIndex`.
   */
  import type { Snippet } from "svelte";
  import type { HTMLAttributes } from "svelte/elements";
  import { nextRovingIndex, type RovingKey } from "../../dom/rovingFocus";
  import ScrollCue from "../ScrollCue.svelte";

  interface Props extends Omit<HTMLAttributes<HTMLDivElement>, "role" | "aria-label" | "onkeydown" | "class" | "children"> {
    /** Accessible name announced for the tablist. */
    ariaLabel: string;
    /** Tab items rendered strictly inside `role="tablist"`. */
    tabs: Snippet;
    /** Optional secondary controls rendered as a sibling OUTSIDE `role="tablist"`. */
    actions?: Snippet;
    /** Render a horizontal `ScrollCue` outside `role="tablist"`. */
    scrollCue?: boolean;
    /** Pass `diffuse` through to `ScrollCue`. */
    scrollCueDiffuse?: boolean;
    /**
     * Optional custom target element for `ScrollCue` when an inner sub-scroller
     * inside the tablist owns horizontal overflow (e.g. `RepoTabBar`).
     * Defaults to the `role="tablist"` element itself.
     */
    scrollCueTarget?: HTMLElement | undefined;
    /** Bindable reference to the `role="tablist"` element. */
    tablistEl?: HTMLDivElement | undefined;
    /** Classes applied to the outer wrapper holding tablist, ScrollCue, and actions. */
    wrapperClass?: string;
    /** Classes applied to the `role="tablist"` element. */
    class?: string;
    /** Classes applied to the sibling actions container. */
    actionsClass?: string;
    /**
     * Optional caller keydown hook invoked before built-in roving navigation.
     * Call `event.preventDefault()` to suppress default roving handling for
     * caller-owned chords (e.g. Ctrl+Shift+Arrow reorder or custom tab activation).
     */
    onKeydown?: (event: KeyboardEvent) => void;
    /**
     * When true, skip built-in roving focus (for callers whose tab buttons
     * handle activation-follows-focus on ArrowLeft/ArrowRight themselves).
     */
    manualRoving?: boolean;
  }

  let {
    ariaLabel,
    tabs,
    actions,
    scrollCue = false,
    scrollCueDiffuse = false,
    scrollCueTarget,
    tablistEl = $bindable<HTMLDivElement | undefined>(undefined),
    wrapperClass = "",
    class: className = "",
    actionsClass = "",
    onKeydown,
    manualRoving = false,
    ...restProps
  }: Props = $props();

  let cueTarget = $derived(scrollCueTarget ?? tablistEl);

  function handleKeydown(event: KeyboardEvent) {
    onKeydown?.(event);
    if (event.defaultPrevented || manualRoving) return;
    if (event.ctrlKey || event.altKey || event.metaKey) return;
    const key = event.key as RovingKey;
    if (key !== "ArrowLeft" && key !== "ArrowRight" && key !== "Home" && key !== "End") return;

    const tabNodes = tablistEl?.querySelectorAll<HTMLElement>('[role="tab"]') ?? [];
    if (tabNodes.length === 0) return;

    const current = Array.from(tabNodes).findIndex((el) => el === document.activeElement);
    const next = nextRovingIndex(current, tabNodes.length, key, "horizontal");
    if (next === null) return;

    event.preventDefault();
    tabNodes[next]?.focus();
  }
</script>

<div class="relative flex min-w-0 items-center {wrapperClass}">
  <div
    bind:this={tablistEl}
    role="tablist"
    aria-label={ariaLabel}
    aria-orientation="horizontal"
    tabindex="-1"
    class={className}
    onkeydown={handleKeydown}
    {...restProps}
  >
    {@render tabs()}
  </div>
  {#if scrollCue}
    <ScrollCue target={cueTarget} axis="x" diffuse={scrollCueDiffuse} />
  {/if}
  {#if actions}
    <div class="flex shrink-0 items-center gap-1 {actionsClass}" data-tablist-actions>
      {@render actions()}
    </div>
  {/if}
</div>
