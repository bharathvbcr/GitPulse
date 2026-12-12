<script lang="ts" module>
  import type { TransitionConfig } from "svelte/transition";
  import { motionDuration, type MediaMatch } from "../motion/easing";
  import { cardScale, cardScaleOut, CARD_IN_MS, CARD_OUT_MS } from "../ui/transitions";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { enumerateFocusables, type FocusableProbe } from "../ui/focusTrap";

  export type DialogSize = "md" | "lg" | "xl" | "full" | "sheet";
  export type DialogLayer = "modal" | "prompt";
  export type SheetEdge = "left" | "right";

  /**
   * Whether this key closes a dialog. Escape closes it, except the Escape that
   * belongs to an IME composition, and only when the dialog may be dismissed.
   * A dialog guarding unsaved or in-flight work passes `dismissable={false}`
   * and keeps its own Cancel button as the only way out.
   */
  export function closesOnKey(event: { key: string; isComposing?: boolean; keyCode?: number }, dismissable: boolean): boolean {
    return dismissable && isDialogEscape(event);
  }

  type Region<E extends FocusableProbe> = { querySelectorAll(selectors: string): ArrayLike<E> };

  /**
   * Where focus lands on open. The header's close button is the first
   * focusable in the card, and a dialog that opens with Close focused makes
   * Enter dismiss it, so look in the body, then the footer, and fall back to
   * the card itself.
   */
  export function preferredFocus<
    E extends FocusableProbe,
    C extends {
      querySelector(selectors: string): Region<E> | null;
      querySelectorAll?: (selectors: string) => ArrayLike<E>;
    },
  >(card: C): E | C {
    let hasStandardRegion = false;
    for (const part of ["[data-dialog-body]", "[data-dialog-footer]"]) {
      const region = card.querySelector(part);
      if (region) {
        hasStandardRegion = true;
        const first = enumerateFocusables(region)[0];
        if (first) return first;
      }
    }
    if (!hasStandardRegion && card.querySelectorAll) {
      const first = enumerateFocusables(card as Region<E>)[0];
      if (first) return first;
    }
    return card;
  }

  /** `translateX` percentage of a sheet that is `progress` (0 hidden, 1 shown) of the way in. */
  export function sheetOffset(progress: number, edge: SheetEdge): number {
    const hidden = 1 - Math.min(1, Math.max(0, progress));
    return hidden === 0 ? 0 : (edge === "left" ? -1 : 1) * hidden * 100;
  }

  /**
   * The slide of a `sheet`: a transform from the anchored edge, on the same
   * duration and curve the dialog card uses (spatial in, exit out), so a sheet
   * and a centered card feel like one family. The eased progress is clamped to
   * 1 because the spatial spring overshoots, and an overshoot would pull the
   * panel off the edge it is anchored to and show the page behind it. The
   * outro fades as it slides, so the shorter exit reads as leaving.
   */
  export function sheetSlide(
    _node: Element,
    params: { edge: SheetEdge; outro?: boolean; media?: MediaMatch | null },
  ): TransitionConfig {
    const { edge, outro = false, media } = params;
    const curve = outro ? cardScaleOut(media) : cardScale(media);
    return {
      duration: motionDuration(outro ? CARD_OUT_MS : CARD_IN_MS, media),
      easing: curve.easing,
      css: (t) => {
        const offset = sheetOffset(t, edge);
        return outro
          ? `transform: translateX(${offset}%); opacity: ${Math.min(1, Math.max(0, t))};`
          : `transform: translateX(${offset}%);`;
      },
    };
  }
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { fade, scale } from "svelte/transition";
  import { X } from "@lucide/svelte";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { portal as portalAction } from "../dom/portal";
  import { scrollEdgeFade } from "../ui/scrollEdgeFade";

  /**
   * The one dialog and sheet shell (design language section 9): a scrim, a
   * card, a title, a body and an optional footer. Callers supply content; the
   * shell owns the stacking, the focus trap, Escape, the scrim click, the
   * enter and exit transitions and the reduced-motion handling, so a dialog
   * can no longer ship without an outro.
   *
   * `size`: `md` is 480 wide, `lg` 720, `xl` 896, `full` 1024, and `sheet` is
   * a full-height panel anchored to `edge` that slides in with a transform.
   * Focus moves into the card on open and returns to the element that held it
   * when the dialog closes (the focus trap records it on mount). In WebKit a
   * mouse click does not focus a button, so a dialog opened by click returns
   * focus to nothing in particular; it is exact for keyboard opens.
   *
   * `open` is bindable and `onclose` fires after the shell sets it false. Set
   * `dismissable={false}` to disable Escape, the scrim click and the close
   * button while the dialog guards work in flight.
   */
  let {
    open = $bindable(false),
    title,
    subtitle,
    headerActions,
    children,
    footer,
    size = "md",
    layer = "modal",
    portal = false,
    edge = "right",
    dismissable = true,
    scrimDismiss = true,
    header = true,
    chromeless = false,
    beforeClose,
    onclose,
    initialFocus,
    restoreFocus,
    titleId: customTitleId,
    descriptionId,
    ariaLabel,
    ariaBusy,
    testId,
    closeLabel = "Close",
    showEscHint = true,
    dataCommandPalette = false,
    onkeydown: onCardKeydown,
    scrimClass = "",
    cardClass = "",
    cardStyle = "",
    bodyClass = "",
    scrollBody = true,
    scrollFade = false,
  }: {
    open?: boolean;
    /** Plain text, or a snippet for a title with an icon. Optional in chromeless or header={false} mode. */
    title?: string | Snippet;
    /** Optional subtitle rendered directly beneath the title. */
    subtitle?: string | Snippet;
    /** Optional controls rendered on the right side of the header before the close button. */
    headerActions?: Snippet;
    /** The body. */
    children: Snippet;
    /** Buttons row; omitted when the dialog has no actions of its own. */
    footer?: Snippet;
    size?: DialogSize;
    /** Stacking layer: `modal` (LAYERS.MODAL) or `prompt` (LAYERS.PROMPT). */
    layer?: DialogLayer;
    /** Mount the scrim on `document.body` to avoid `contain:paint` clipping. */
    portal?: boolean;
    /** Which edge a `sheet` is anchored to. Ignored for centered sizes. */
    edge?: SheetEdge;
    dismissable?: boolean;
    /** Whether clicking the scrim dismisses the dialog. Defaults to true. */
    scrimDismiss?: boolean;
    /** Whether to render the standard dialog header bar. Defaults to true. */
    header?: boolean;
    /** Render children directly inside the card without header or body padding. */
    chromeless?: boolean;
    /** Optional sync or async guard invoked before closing; return false to keep open. */
    beforeClose?: () => boolean | Promise<boolean>;
    onclose?: () => void;
    /** Preferred element to focus on open; the first focusable otherwise. */
    initialFocus?: () => HTMLElement | null;
    /** Whether to restore focus to the opener on close (defaults to true). */
    restoreFocus?: () => boolean;
    /** Override the generated title id for aria-labelledby. */
    titleId?: string;
    /** Optional id for aria-describedby (e.g. a subtitle or description element). */
    descriptionId?: string;
    /** Optional aria-label for dialogs without a visible title or requiring an explicit label. */
    ariaLabel?: string;
    /** Optional aria-busy state forwarded to role="dialog". */
    ariaBusy?: boolean;
    /** Optional data-testid forwarded to role="dialog". */
    testId?: string;
    /** Accessible label for the header close button. */
    closeLabel?: string;
    /** Show the subtle Esc keycap hint beside the close button when dismissable. */
    showEscHint?: boolean;
    /** Marks the dialog with data-command-palette for modal occupancy checks. */
    dataCommandPalette?: boolean;
    /** Optional additional keydown listener on the dialog card. */
    onkeydown?: (event: KeyboardEvent) => void;
    /** Optional extra classes on the scrim container. */
    scrimClass?: string;
    /** Optional extra classes on the dialog card. */
    cardClass?: string;
    /** Optional extra inline styles on the dialog card. */
    cardStyle?: string;
    /** Optional extra classes on the dialog body wrapper. */
    bodyClass?: string;
    /** When false, children manage their own scrollable [data-dialog-body] region. */
    scrollBody?: boolean;
    /** Apply edge-fade masks to the scrollable [data-dialog-body] container when overflowing. */
    scrollFade?: boolean;
  } = $props();

  const uid = $props.id();
  const resolvedTitleId = $derived(customTitleId ?? `dialog-title-${uid}`);
  const showHeader = $derived(header && !chromeless);
  const labelledBy = $derived(
    customTitleId ? customTitleId : showHeader && title !== undefined ? resolvedTitleId : undefined,
  );
  const sheet = $derived(size === "sheet");
  const zIndex = $derived(layer === "prompt" ? LAYERS.PROMPT : LAYERS.MODAL);
  const widthClass = $derived(
    size === "full"
      ? "max-w-5xl"
      : size === "xl"
        ? "max-w-4xl"
        : size === "lg"
          ? "max-w-180"
          : "max-w-120",
  );

  let closing = false;
  function close() {
    if (!dismissable) return;
    if (beforeClose) {
      if (closing) return;
      closing = true;
      void Promise.resolve()
        .then(() => beforeClose())
        .then((allowed) => {
          if (allowed) {
            open = false;
            onclose?.();
          }
        })
        .catch(() => {
          // Keep the dialog open if the guard throws or rejects; finally clears `closing`.
        })
        .finally(() => {
          closing = false;
        });
      return;
    }
    open = false;
    onclose?.();
  }

  function onKeydown(event: KeyboardEvent) {
    onCardKeydown?.(event);
    if (event.defaultPrevented) return;
    if (!closesOnKey(event, dismissable)) return;
    event.preventDefault();
    event.stopPropagation();
    close();
  }

  // A press that starts inside the card and ends on the scrim (a text
  // selection dragged past the edge) is not a click on the scrim.
  let pressedOnScrim = false;
  function onScrimPointerDown(event: PointerEvent) {
    pressedOnScrim = event.target === event.currentTarget;
  }
  function onScrimClick(event: MouseEvent) {
    const hit = pressedOnScrim && event.target === event.currentTarget;
    pressedOnScrim = false;
    if (hit && scrimDismiss) close();
  }

  function maybePortal(node: HTMLElement, enabled: boolean) {
    let originParent: Node | null = null;
    let originAnchor: Comment | null = null;
    let handle: ReturnType<typeof portalAction> | null = null;

    const mount = () => {
      if (handle) return;
      if (node.parentNode) {
        originParent = node.parentNode;
        originAnchor = document.createComment("dialog-portal-anchor");
        originParent.insertBefore(originAnchor, node);
      }
      handle = portalAction(node, "body");
    };

    const restore = () => {
      if (!handle) return;
      if (originParent && originAnchor && originAnchor.parentNode === originParent) {
        originParent.insertBefore(node, originAnchor);
        originAnchor.remove();
      } else if (originParent && originParent.isConnected) {
        originParent.appendChild(node);
      }
      originParent = null;
      originAnchor = null;
      handle = null;
    };

    if (enabled) mount();
    return {
      update(next: boolean) {
        if (next && !handle) mount();
        else if (!next && handle) restore();
      },
      destroy() {
        originAnchor?.remove();
        originAnchor = null;
        originParent = null;
        handle?.destroy();
        handle = null;
      },
    };
  }

  function maybeScrollFade(node: HTMLElement, enabled: boolean) {
    let handle = enabled ? scrollEdgeFade(node) : null;
    return {
      update(next: boolean) {
        if (next && !handle) handle = scrollEdgeFade(node);
        else if (!next && handle) {
          handle.destroy();
          handle = null;
        }
      },
      destroy() {
        handle?.destroy();
        handle = null;
      },
    };
  }

  function trapped(card: HTMLElement) {
    return trapFocus(card, {
      initial: () => {
        const requested = initialFocus ? initialFocus() : null;
        if (requested) return requested;
        const preferred = preferredFocus(card);
        return preferred instanceof HTMLElement ? preferred : card;
      },
      restoreFocus,
    });
  }

  const sheetRadius = $derived(
    edge === "left"
      ? "0 var(--gp-r-xl) var(--gp-r-xl) 0"
      : "var(--gp-r-xl) 0 0 var(--gp-r-xl)",
  );
</script>

{#if open}
  <!-- The card's transitions are `|global`: Svelte transitions are local by
       default, and the card sits in a nested `{#if sheet}` block, so a local
       outro would be skipped when `open` (the outer block) goes false and the
       card would vanish with the scrim's fade as its only exit. -->
  <!-- Justified: the scrim is a pointer-only dismiss target. Keyboard users
       close the dialog with Escape on the card (role="dialog", which owns the
       key handler), so a key handler here would be a second, unreachable path. -->
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div
    use:maybePortal={portal}
    role="presentation"
    data-dialog-scrim
    onpointerdown={onScrimPointerDown}
    onclick={onScrimClick}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim gp-gpu flex select-none bg-black/50 {sheet
      ? edge === 'left'
        ? 'justify-start'
        : 'justify-end'
      : 'items-center justify-center p-4'} {scrimClass}"
    style="z-index: {zIndex};"
  >
    {#if sheet}
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={labelledBy}
        aria-describedby={descriptionId}
        aria-label={ariaLabel}
        aria-busy={ariaBusy}
        tabindex="-1"
        data-dialog-size={size}
        data-testid={testId}
        data-command-palette={dataCommandPalette ? "" : undefined}
        use:trapped
        onkeydown={onKeydown}
        in:sheetSlide|global={{ edge }}
        out:sheetSlide|global={{ edge, outro: true }}
        class="gp-card gp-gpu flex h-full w-full max-w-120 select-text flex-col overflow-hidden shadow-float {cardClass}"
        style="border-radius: {sheetRadius}; --gp-r-outer: var(--gp-r-xl); {cardStyle}"
      >
        {@render shell()}
      </div>
    {:else}
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={labelledBy}
        aria-describedby={descriptionId}
        aria-label={ariaLabel}
        aria-busy={ariaBusy}
        tabindex="-1"
        data-dialog-size={size}
        data-testid={testId}
        data-command-palette={dataCommandPalette ? "" : undefined}
        use:trapped
        onkeydown={onKeydown}
        in:scale|global={cardScale()}
        out:scale|global={cardScaleOut()}
        class="gp-card gp-gpu flex max-h-[85vh] w-full select-text flex-col overflow-hidden shadow-float {widthClass} {cardClass}"
        style="border-radius: var(--gp-r-xl); --gp-r-outer: var(--gp-r-xl); {cardStyle}"
      >
        {@render shell()}
      </div>
    {/if}
  </div>
{/if}

{#snippet shell()}
  {#if chromeless}
    {@render children()}
  {:else}
    {#if showHeader}
      <div class="flex shrink-0 items-start gap-3 px-5 pt-5 pb-3">
        <div class="min-w-0 flex-1">
          {#if title !== undefined}
            <h2 id={resolvedTitleId} class="m-0 text-lg font-semibold text-textPrimary">
              {#if typeof title === "string"}{title}{:else}{@render title()}{/if}
            </h2>
          {/if}
          {#if subtitle !== undefined}
            <p id={descriptionId} class="m-0 mt-0.5 text-xs text-textMuted">
              {#if typeof subtitle === "string"}{subtitle}{:else}{@render subtitle()}{/if}
            </p>
          {/if}
        </div>
        {#if headerActions}
          <div class="flex shrink-0 items-center gap-2">
            {@render headerActions()}
          </div>
        {/if}
        {#if dismissable}
          <div class="flex shrink-0 items-center gap-1.5 -mr-1.5 -mt-1">
            {#if showEscHint}
              <kbd class="gp-keycap text-micro font-sans font-medium px-1.5 py-0.5 text-textMuted select-none" aria-hidden="true">Esc</kbd>
            {/if}
            <button type="button" class="gp-icon-btn shrink-0" data-size="md" aria-label={closeLabel} onclick={close}>
              <X size={16} />
            </button>
          </div>
        {/if}
      </div>
    {/if}
    {#if scrollBody}
      <div data-dialog-body use:maybeScrollFade={scrollFade} class="min-h-0 flex-1 overflow-y-auto px-5 py-2 text-xs text-textPrimary {bodyClass}">
        {@render children()}
      </div>
    {:else}
      <div class="min-h-0 flex-1 overflow-hidden flex flex-col text-xs text-textPrimary {bodyClass}">
        {@render children()}
      </div>
    {/if}
    {#if footer}
      <div data-dialog-footer class="flex shrink-0 items-center justify-end gap-2 px-5 pt-3 pb-5">
        {@render footer()}
      </div>
    {/if}
  {/if}
{/snippet}
