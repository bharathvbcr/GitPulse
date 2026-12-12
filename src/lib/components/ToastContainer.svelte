<script lang="ts">
  import { toastStore, type ToastItem, type ToastKind } from "../stores/toastStore";
  import { promptState } from "../stores/modalStore";
  import { notificationRoutingStore, SEVERITY_LABELS } from "../notifications/routing";
  import { BellOff, CheckCircle2, Info, AlertTriangle, AlertCircle, X } from "@lucide/svelte";
  import { fly, fade } from "svelte/transition";
  import { LAYERS } from "../ui/layers";
  import { motionExitMs, motionMs } from "../motion/tokens";
  import { focusStayedInside, notificationPile } from "../ui/notificationPile";
  import Logo from "./Logo.svelte";

  interface Props {
    /** Hide the agent Focus / Do Not Disturb toggle in compact detached windows. */
    showDndToggle?: boolean;
  }

  let { showDndToggle = true }: Props = $props();

  const KIND_CONFIG: Record<
    ToastKind,
    { icon: typeof CheckCircle2; border: string; text: string; iconColor: string }
  > = {
    success: {
      icon: CheckCircle2,
      border: "border-ok/35",
      text: "text-ok",
      iconColor: "text-ok",
    },
    info: {
      icon: Info,
      border: "border-accent/35",
      text: "text-textPrimary",
      iconColor: "text-accent",
    },
    warning: {
      icon: AlertTriangle,
      border: "border-warn/35",
      text: "text-warn",
      iconColor: "text-warn",
    },
    error: {
      icon: AlertCircle,
      border: "border-danger/35",
      text: "text-danger",
      iconColor: "text-danger",
    },
  };

  /** What the live regions say: the message, and that an action can be reached from the pile. */
  function announcement(toast: ToastItem): string {
    return toast.action ? `${toast.message} — ${toast.action.label} available` : toast.message;
  }

  async function handleAction(toast: ToastItem) {
    if (!toast.action) return;
    // An action that reports `false` did not complete (an Undo that could not
    // restore): its offer stays until it succeeds or its clock runs out.
    let keep = false;
    try {
      keep = (await toast.action.onClick()) === false;
    } finally {
      if (!keep) toastStore.dismiss(toast.id);
    }
  }

  function dndButtonClass(active: boolean): string {
    return active
      ? "gp-btn px-2! text-micro flex items-center gap-1 border-accent bg-accent/15 text-accent"
      : "gp-btn px-2! text-micro flex items-center gap-1 text-textMuted";
  }

  function severityBadgeClass(severity: ToastItem["severity"]): string {
    if (severity === "blocking") {
      return "mb-0.5 inline-block rounded px-1 py-0.5 text-micro font-semibold bg-warn/15 text-warn";
    }
    if (severity === "error") {
      return "mb-0.5 inline-block rounded px-1 py-0.5 text-micro font-semibold bg-danger/15 text-danger";
    }
    return "mb-0.5 inline-block rounded px-1 py-0.5 text-micro font-semibold bg-surfaceHover text-textMuted";
  }

  let expanded = $state(false);
  let pile = $state<HTMLDivElement | undefined>();
  const toasts = $derived($toastStore);
  const promptOpen = $derived($promptState !== null);
  const stack = $derived(notificationPile(toasts.length, expanded));
  // slice(-0) is slice(0) and would return every toast. An empty store stays empty.
  const shown = $derived(toasts.length === 0 ? [] : toasts.slice(-stack.shown));
  const lips = $derived(Array.from({ length: stack.peeks }, (_, index) => stack.peeks - index));

  function engage() {
    expanded = true;
    toastStore.pauseAll();
  }

  function release(event: MouseEvent | FocusEvent) {
    const active = document.activeElement;
    if (event.type === "focusout" && focusStayedInside(pile, event.relatedTarget)) return;
    if (event.type === "mouseleave" && focusStayedInside(pile, active)) return;
    expanded = false;
    toastStore.resumeAll();
  }
</script>

<!--
  The live region is the CONTAINER, not each toast.

  Every toast carried its own `aria-live` and was inserted with it, so the
  region and its content arrived together — which most screen readers do not
  announce, because a live region has to exist before content lands in it to be
  watched. This wrapper is in the DOM from first paint.

  Two regions rather than one: errors are assertive (they interrupt, because
  they are the ones that stop the user's work) and everything else is polite.
  A single region cannot be both, and switching the politeness of a live region
  at runtime is unreliable.
-->
<div
  class="fixed bottom-4 right-4 flex flex-col gap-2 max-w-sm w-full pointer-events-none select-none"
  style="z-index: {LAYERS.TOAST};"
  role="region"
  aria-label="Notifications"
>
  <div class="sr-only" role="alert" aria-live="assertive" aria-atomic="false">
    {#each $toastStore.filter((t) => t.kind === "error") as toast (toast.id)}
      <p>{announcement(toast)}</p>
    {/each}
  </div>
  <div class="sr-only" role="status" aria-live="polite" aria-atomic="false">
    {#each $toastStore.filter((t) => t.kind !== "error") as toast (toast.id)}
      <p>{announcement(toast)}</p>
    {/each}
  </div>

  {#if toasts.length > 0}
    {#if showDndToggle}
      <div
        class="{promptOpen ? 'pointer-events-none' : 'pointer-events-auto'} flex items-center justify-end"
        inert={promptOpen}
      >
        <button
          type="button"
          class={dndButtonClass($notificationRoutingStore.focusDnd)}
          data-size="sm"
          aria-pressed={$notificationRoutingStore.focusDnd}
          data-testid="toast-dnd-toggle"
          title="Toggle Focus / Do Not Disturb mode for agent notifications"
          onclick={() => notificationRoutingStore.toggleFocusDnd()}
        >
          <BellOff size={11} />
          <span>{$notificationRoutingStore.focusDnd ? "Focus DND on" : "Focus / DND"}</span>
        </button>
      </div>
    {/if}
    <!-- Newest toast in front. Lips above it are only edges. Hover or focus
         opens every toast so dismiss and actions stay reachable, and freezes
         the countdown while the pointer or focus is here. The container is
         pointer-events-none, so this pile is what can see that. The pile and
         its buttons stay exposed — a focusable control inside aria-hidden is
         a trap with no name, and Undo would exist only for the mouse. Only the
         message text and icon are hidden, because the live regions above
         already announced them. -->
    <div
      class="pile {promptOpen ? 'pointer-events-none' : 'pointer-events-auto'}"
      class:open={stack.peeks === 0}
      role="group"
      aria-label="Notification actions"
      data-testid="toast-pile"
      inert={promptOpen}
      bind:this={pile}
      onmouseenter={engage}
      onmouseleave={release}
      onfocusin={engage}
      onfocusout={release}
    >
      {#each lips as depth (depth)}
        <div class="peek gp-card" style:--depth={depth} aria-hidden="true"></div>
      {/each}
      {#each shown as toast (toast.id)}
        {@const config = KIND_CONFIG[toast.kind]}
        {@const Icon = config.icon}
        <div
          role="presentation"
          in:fly={{ y: 12, duration: motionMs("fast") }}
          out:fade={{ duration: motionExitMs("fast") }}
          class="toast {promptOpen ? 'pointer-events-none' : 'pointer-events-auto'} gp-pop gp-card rounded-2xl p-3 border shadow-float flex items-start gap-2.5 bg-surface {config.border}"
        >
          <div class="shrink-0 mt-0.5 flex items-center gap-1.5" aria-hidden="true">
            <Logo size={18} variant="badge" />
            <Icon size={15} class={config.iconColor} />
          </div>

          <div class="flex-1 min-w-0">
            {#if toast.severity}
              <span
                class={severityBadgeClass(toast.severity)}
                aria-hidden="true"
                data-toast-severity={toast.severity}
              >
                {SEVERITY_LABELS[toast.severity]}
              </span>
            {/if}
            <p class="text-xs font-medium leading-snug {config.text} wrap-break-word" aria-hidden="true">
              {toast.message}
            </p>

            {#if toast.action}
              <div class="mt-2">
                <button
                  type="button"
                  onclick={() => handleAction(toast)}
                  aria-label="{toast.action.label}: {toast.message}"
                  class="gp-btn px-2.5! text-meta font-semibold hover:border-accent/65" data-size="sm"
                >
                  {toast.action.label}
                </button>
              </div>
            {/if}
          </div>

          <button
            type="button"
            onclick={() => toastStore.dismiss(toast.id)}
            aria-label="Dismiss: {toast.message}"
            class="shrink-0 p-1 rounded-full text-textMuted hover:text-textPrimary hover:bg-surfaceHover transition-colors"
          >
            <X size={13} />
          </button>
        </div>
      {/each}
    </div>
  {/if}
</div>

<style>
  /* Lips sit above the card and tuck under it by about its padding, so the message stays clear. */
  .pile{position:relative;display:flex;flex-direction:column;gap:8px}
  .pile:not(.open){padding-top:16px}
  .toast{position:relative}
  .peek{position:absolute;z-index:0;height:16px;pointer-events:none;left:calc(var(--depth) * 10px);right:calc(var(--depth) * 10px);top:calc((2 - var(--depth)) * 8px)}
</style>
