<script lang="ts" module>
  import type { TransitionConfig } from "svelte/transition";
  import { motionDuration, type MediaMatch } from "../motion/easing";
  import { cardScale, cardScaleOut, CARD_IN_MS, CARD_OUT_MS } from "../ui/transitions";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { enumerateFocusables, type FocusableProbe } from "../ui/focusTrap";

  export type DialogSize = "md" | "lg" | "sheet";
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
  export function preferredFocus<E extends FocusableProbe, C extends { querySelector(selectors: string): Region<E> | null }>(
    card: C,
  ): E | C {
    for (const part of ["[data-dialog-body]", "[data-dialog-footer]"]) {
      const region = card.querySelector(part);
      const first = region ? enumerateFocusables(region)[0] : undefined;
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
  import { portal as portalAction, type PortalTarget } from "../dom/portal";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import { modalShell } from "../ui/modalShell";
  import { LAYERS } from "../ui/layers";

  /**
   * The one dialog and sheet shell (design language section 9): a scrim, a
   * card, a title, a body and an optional footer. Callers supply content; the
   * shell owns the stacking, the focus trap, Escape, the scrim click, the
   * enter and exit transitions and the reduced-motion handling, so a dialog
   * can no longer ship without an outro.
   *
   * `size`: `md` is 480 wide, `lg` 720, and `sheet` is a full-height panel
   * anchored to `edge` that slides in with a transform. Focus moves into the
   * card on open and returns to the element that held it when the dialog
   * closes (the focus trap records it on mount). In WebKit a mouse click does
   * not focus a button, so a dialog opened by click returns focus to nothing
   * in particular; it is exact for keyboard opens.
   *
   * `open` is bindable and `onclose` fires after the shell sets it false. Set
   * `dismissable={false}` to disable Escape, the scrim click and the close
   * button while the dialog guards work in flight.
   */
  let {
    open = $bindable(false),
    title,
    children,
    footer,
    size = "md",
    edge = "right",
    dismissable = true,
    onclose,
    beforeClose,
    containKeys = false,
    initialFocus,
    layer = LAYERS.MODAL,
    portal = false,
  }: {
    open?: boolean;
    /** Plain text, or a snippet for a title with an icon. */
    title: string | Snippet;
    /** The body. */
    children: Snippet;
    /** Buttons row; omitted when the dialog has no actions of its own. */
    footer?: Snippet;
    size?: DialogSize;
    /** Which edge a `sheet` is anchored to. Ignored for `md` and `lg`. */
    edge?: SheetEdge;
    dismissable?: boolean;
    onclose?: () => void;
    /**
     * Optional synchronous or async guard evaluated before Escape, scrim click,
     * or the header Close button dismisses the dialog. Return `false` (or
     * resolve to `false`) to keep the dialog open.
     */
    beforeClose?: () => boolean | Promise<boolean>;
    /** Stop keydown events from bubbling past the dialog card to window shortcuts. */
    containKeys?: boolean;
    /** Preferred element to focus on open; the first focusable otherwise. */
    initialFocus?: () => HTMLElement | null;
    /** Canonical z-index tier from `LAYERS` (defaults to `LAYERS.MODAL`). */
    layer?: number;
    /** Relocate the scrim into a portal target (`true` portals to `"body"`). */
    portal?: boolean | PortalTarget;
  } = $props();

  const uid = $props.id();
  const titleId = `dialog-title-${uid}`;
  const sheet = $derived(size === "sheet");
  let closing = false;

  function close() {
    if (!dismissable) return;
    open = false;
    onclose?.();
  }

  async function requestButtonClose() {
    if (!dismissable || closing) return;
    if (!beforeClose) {
      close();
      return;
    }
    closing = true;
    try {
      const allowed = await beforeClose();
      if (allowed && dismissable) close();
    } finally {
      closing = false;
    }
  }

  function maybePortal(node: HTMLElement, target: boolean | PortalTarget) {
    let active = target
      ? portalAction(node, target === true ? "body" : target)
      : null;
    return {
      update(next: boolean | PortalTarget) {
        if (next) {
          const resolved = next === true ? "body" : next;
          if (active) active.update(resolved);
          else active = portalAction(node, resolved);
        } else if (active) {
          active.destroy();
          active = null;
        }
      },
      destroy() {
        active?.destroy();
        active = null;
      },
    };
  }

  function shellAction(card: HTMLElement, isDismissable: boolean) {
    const resolveInitial = () => {
      const requested = initialFocus ? initialFocus() : null;
      if (requested) return requested;
      const preferred = preferredFocus(card);
      return preferred instanceof HTMLElement ? preferred : card;
    };
    const guard = () => (beforeClose ? beforeClose() : true);
    const instance = modalShell(card, {
      onClose: close,
      dismissable: isDismissable,
      beforeClose: guard,
      containKeys,
      initial: resolveInitial,
    });
    return {
      update(nextDismissable: boolean) {
        instance.update({
          onClose: close,
          dismissable: nextDismissable,
          beforeClose: guard,
          containKeys,
          initial: resolveInitial,
        });
      },
      destroy() {
        instance.destroy();
      },
    };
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
  <div
    role="presentation"
    data-dialog-scrim
    use:maybePortal={portal}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim gp-scrim-modal gp-gpu flex select-none {sheet
      ? edge === 'left'
        ? 'justify-start'
        : 'justify-end'
      : 'items-center justify-center p-4'}"
    style="z-index: {layer};"
  >
    {#if sheet}
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-label={typeof title === "string" ? title : undefined}
        tabindex="-1"
        data-dialog-size={size}
        use:shellAction={dismissable}
        in:sheetSlide|global={{ edge }}
        out:sheetSlide|global={{ edge, outro: true }}
        class="gp-card gp-gpu flex h-full w-full max-w-120 select-text flex-col overflow-hidden shadow-float"
        style="border-radius: {sheetRadius}; --gp-r-outer: var(--gp-r-xl);"
      >
        {@render shell()}
      </div>
    {:else}
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-label={typeof title === "string" ? title : undefined}
        tabindex="-1"
        data-dialog-size={size}
        use:shellAction={dismissable}
        in:scale|global={cardScale()}
        out:scale|global={cardScaleOut()}
        class="gp-card gp-gpu flex max-h-[85vh] w-full select-text flex-col overflow-hidden shadow-float {size === 'lg'
          ? 'max-w-180'
          : 'max-w-120'}"
        style="border-radius: var(--gp-r-xl); --gp-r-outer: var(--gp-r-xl);"
      >
        {@render shell()}
      </div>
    {/if}
  </div>
{/if}

{#snippet shell()}
  <div class="flex shrink-0 items-start gap-3 px-5 pt-5 pb-3">
    <h2 id={titleId} class="m-0 min-w-0 flex-1 text-lg font-semibold text-textPrimary">
      {#if typeof title === "string"}{title}{:else}{@render title()}{/if}
    </h2>
    {#if dismissable}
      <button type="button" class="gp-icon-btn -mr-1.5 -mt-1 shrink-0" data-size="md" aria-label="Close" onclick={() => { void requestButtonClose(); }}>
        <X size={16} />
      </button>
    {/if}
  </div>
  <div data-dialog-body class="min-h-0 flex-1 overflow-y-auto px-5 py-2 text-xs text-textPrimary">
    {@render children()}
  </div>
  {#if footer}
    <div data-dialog-footer class="flex shrink-0 items-center justify-end gap-2 px-5 pt-3 pb-5">
      {@render footer()}
    </div>
  {/if}
{/snippet}
