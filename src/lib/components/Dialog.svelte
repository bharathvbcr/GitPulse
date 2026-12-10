<script lang="ts" module>
  import type { TransitionConfig } from "svelte/transition";
  import { motionDuration, type MediaMatch } from "../motion/easing";
  import { cardScale, cardScaleOut, CARD_IN_MS, CARD_OUT_MS } from "../ui/transitions";
  import { isDialogEscape } from "../keyboard/dialogEscape";
  import { enumerateFocusables, type FocusableProbe } from "../ui/focusTrap";

  export type DialogRole = "dialog" | "alertdialog";
  export type DialogSize = "sm" | "md" | "lg" | "xl" | "sheet";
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
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { portal, type PortalTarget } from "../dom/portal";

  /**
   * The one dialog and sheet shell (design language section 9): a scrim, a
   * card, a title, a body and an optional footer. Callers supply content; the
   * shell owns the stacking, the focus trap, Escape, the scrim click, the
   * enter and exit transitions and the reduced-motion handling, so a dialog
   * can no longer ship without an outro.
   *
   * `size`: `sm` is 400 wide, `md` is 480, `lg` is 720, `xl` is 1024, and
   * `sheet` is a full-height panel anchored to `edge` that slides in with a
   * transform. Focus moves into the card on open and returns to the element
   * that held it when the dialog closes (the focus trap records it on mount).
   * In WebKit a mouse click does not focus a button, so a dialog opened by
   * click returns focus to nothing in particular; it is exact for keyboard opens.
   *
   * `open` is bindable and `onclose` fires after the shell sets it false. Set
   * `dismissable={false}` to disable Escape, the scrim click and the close
   * button while the dialog guards work in flight.
   *
   * Sets `aria-modal="true"` on viewport dialogs; pass `contained={true}` for
   * an overlay scoped inside a parent pane (no portal, `absolute inset-0`, and
   * no app-wide `aria-modal`).
   */
  let {
    open = $bindable(false),
    role = "dialog",
    title,
    titleId,
    description,
    headerActions,
    children,
    footer,
    size = "md",
    edge = "right",
    dismissable = true,
    onclose,
    initialFocus,
    portalTarget,
    contained = false,
    testId,
    layer = LAYERS.MODAL,
    closeLabel = "Close",
    ariaBusy,
    onkeydown: onCardKeydown,
    scrimClass = "",
    cardClass = "",
    bodyClass = "",
    unwrappedBody = false,
  }: {
    open?: boolean;
    /** `"dialog"` for standard modals, `"alertdialog"` for urgent confirmations. */
    role?: DialogRole;
    /** Plain text, or a snippet for a title with an icon. */
    title: string | Snippet;
    /** Optional deterministic id for the title heading (`aria-labelledby`). */
    titleId?: string;
    /** Optional subtitle / summary wired to `aria-describedby`. */
    description?: string | Snippet;
    /** Optional controls placed in the header row beside the close button. */
    headerActions?: Snippet;
    /** The body. */
    children: Snippet;
    /** Buttons row; omitted when the dialog has no actions of its own. */
    footer?: Snippet;
    size?: DialogSize;
    /** Which edge a `sheet` is anchored to. Ignored for centered sizes. */
    edge?: SheetEdge;
    dismissable?: boolean;
    onclose?: () => void;
    /** Preferred element to focus on open; the first focusable otherwise. */
    initialFocus?: () => HTMLElement | null;
    /** Optional portal destination (e.g. `"body"`); ignored when `contained` is true. */
    portalTarget?: PortalTarget | null;
    /** When true, positions the scrim inside its parent container instead of the viewport. */
    contained?: boolean;
    /** Optional `data-testid` applied to the dialog card. */
    testId?: string;
    /** Stacking layer from `LAYERS`; defaults to `LAYERS.MODAL`. */
    layer?: number;
    /** Accessible label for the header close button. */
    closeLabel?: string;
    /** Optional `aria-busy` state on the dialog card. */
    ariaBusy?: boolean;
    /** Optional extra keydown handler invoked on the card before Escape dismissal. */
    onkeydown?: (event: KeyboardEvent) => void;
    /** Optional extra classes for the scrim container. */
    scrimClass?: string;
    /** Optional extra classes for the dialog card. */
    cardClass?: string;
    /** Optional extra classes for the dialog body container. */
    bodyClass?: string;
    /** When true, renders children directly in the card flex column without the default `data-dialog-body` wrapper. */
    unwrappedBody?: boolean;
  } = $props();

  const uid = $props.id();
  const resolvedTitleId = $derived(titleId ?? `dialog-title-${uid}`);
  const descriptionId = `dialog-desc-${uid}`;
  const sheet = $derived(size === "sheet");

  const SIZE_CLASSES: Record<Exclude<DialogSize, "sheet">, string> = {
    sm: "max-w-100",
    md: "max-w-120",
    lg: "max-w-180",
    xl: "max-w-5xl",
  };
  const cardWidthClass = $derived(size === "sheet" ? "max-w-120" : SIZE_CLASSES[size]);

  function close() {
    if (!dismissable) return;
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
    if (hit) close();
  }

  function trapped(card: HTMLElement) {
    return trapFocus(card, {
      initial: () => {
        const requested = initialFocus ? initialFocus() : null;
        if (requested) return requested;
        const preferred = preferredFocus(card);
        return preferred instanceof HTMLElement ? preferred : card;
      },
    });
  }

  function maybePortal(node: HTMLElement, target: PortalTarget | null | undefined) {
    let active = target ? portal(node, target) : null;
    return {
      update(next: PortalTarget | null | undefined) {
        if (next && active) {
          active.update(next);
        } else if (next && !active) {
          active = portal(node, next);
        } else if (!next && active) {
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
    use:maybePortal={contained ? null : portalTarget}
    role="presentation"
    data-dialog-scrim
    data-dialog-contained={contained ? "true" : undefined}
    onpointerdown={onScrimPointerDown}
    onclick={onScrimClick}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="{contained ? 'absolute inset-0' : 'gp-scrim'} gp-gpu flex select-none bg-black/50 {sheet
      ? edge === 'left'
        ? 'justify-start'
        : 'justify-end'
      : 'items-center justify-center p-4'} {scrimClass}"
    style="z-index: {layer};"
  >
    {#if sheet}
      <div
        {role}
        aria-modal={contained ? undefined : "true"}
        aria-labelledby={resolvedTitleId}
        aria-describedby={description ? descriptionId : undefined}
        aria-busy={ariaBusy}
        tabindex="-1"
        data-dialog-size={size}
        data-testid={testId}
        use:trapped
        onkeydown={onKeydown}
        in:sheetSlide|global={{ edge }}
        out:sheetSlide|global={{ edge, outro: true }}
        class="gp-card gp-gpu flex h-full w-full max-w-120 select-text flex-col overflow-hidden shadow-float {cardClass}"
        style="border-radius: {sheetRadius}; --gp-r-outer: var(--gp-r-xl);"
      >
        {@render shell()}
      </div>
    {:else}
      <div
        {role}
        aria-modal={contained ? undefined : "true"}
        aria-labelledby={resolvedTitleId}
        aria-describedby={description ? descriptionId : undefined}
        aria-busy={ariaBusy}
        tabindex="-1"
        data-dialog-size={size}
        data-testid={testId}
        use:trapped
        onkeydown={onKeydown}
        in:scale|global={cardScale()}
        out:scale|global={cardScaleOut()}
        class="gp-card gp-gpu flex max-h-[85vh] w-full select-text flex-col overflow-hidden shadow-float {cardWidthClass} {cardClass}"
        style="border-radius: var(--gp-r-xl); --gp-r-outer: var(--gp-r-xl);"
      >
        {@render shell()}
      </div>
    {/if}
  </div>
{/if}

{#snippet shell()}
  <div class="flex shrink-0 items-start gap-3 px-5 pt-5 pb-3">
    <div class="min-w-0 flex-1">
      <h2 id={resolvedTitleId} class="m-0 text-lg font-semibold text-textPrimary">
        {#if typeof title === "string"}{title}{:else}{@render title()}{/if}
      </h2>
      {#if description}
        <p id={descriptionId} class="m-0 mt-1 text-meta text-textMuted leading-relaxed">
          {#if typeof description === "string"}{description}{:else}{@render description()}{/if}
        </p>
      {/if}
    </div>
    {#if headerActions}
      <div class="flex shrink-0 items-center gap-2">
        {@render headerActions()}
      </div>
    {/if}
    {#if dismissable}
      <button type="button" class="gp-icon-btn -mr-1.5 -mt-1 shrink-0" data-size="md" aria-label={closeLabel} onclick={close}>
        <X size={16} />
      </button>
    {/if}
  </div>
  {#if unwrappedBody}
    {@render children()}
  {:else}
    <div data-dialog-body class="min-h-0 flex-1 overflow-y-auto px-5 py-2 text-xs text-textPrimary {bodyClass}">
      {@render children()}
    </div>
  {/if}
  {#if footer}
    <div data-dialog-footer class="flex shrink-0 items-center justify-end gap-2 px-5 pt-3 pb-5">
      {@render footer()}
    </div>
  {/if}
{/snippet}
