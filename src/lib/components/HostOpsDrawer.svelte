<script lang="ts">
  import { fade } from "svelte/transition";
  import { Gauge, X } from "@lucide/svelte";
  import { closesOnKey, preferredFocus, sheetSlide } from "./Dialog.svelte";
  import HostLoadSection from "./health/HostLoadSection.svelte";
  import HostReliefSection from "./health/HostReliefSection.svelte";
  import TerminalIncidentsSection from "./health/TerminalIncidentsSection.svelte";
  import { trapFocus } from "../ui/focusTrap";
  import { LAYERS } from "../ui/layers";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";

  /**
   * Global slide-over drawer for machine-wide host operations: live host load,
   * memory-pressure relief controls, and terminal incident recovery.
   *
   * Mounted at the App.svelte shell level outside the repository surface so
   * urgent memory-pressure triage and crashed-session recovery stay reachable
   * from any surface, with no repository open, or while a repository scan is
   * loading or failed. All child polling and event listeners mount inside
   * `{#if isOpen}` and dispose cleanly when the drawer closes.
   */
  let {
    isOpen = false,
    onClose,
    returnFocusTo = null,
  }: {
    isOpen?: boolean;
    onClose?: () => void;
    /** Trigger control to restore focus to when the drawer closes. */
    returnFocusTo?: HTMLElement | null;
  } = $props();

  const uid = $props.id();
  const titleId = `host-ops-title-${uid}`;

  function close(): void {
    onClose?.();
  }

  function onKeydown(event: KeyboardEvent): void {
    if (!closesOnKey(event, true)) return;
    event.preventDefault();
    event.stopPropagation();
    close();
  }

  // A press that starts inside the drawer and ends on the scrim (e.g. a text
  // selection dragged past the edge) is not a backdrop click.
  let pressedOnScrim = false;
  function onScrimPointerDown(event: PointerEvent): void {
    pressedOnScrim = event.target === event.currentTarget;
  }
  function onScrimClick(event: MouseEvent): void {
    const hit = pressedOnScrim && event.target === event.currentTarget;
    pressedOnScrim = false;
    if (hit) close();
  }

  function drawerFocusTrap(node: HTMLElement) {
    const inner = trapFocus(node, {
      initial: () => {
        const preferred = preferredFocus(node);
        return preferred instanceof HTMLElement ? preferred : node;
      },
    });
    return {
      destroy() {
        inner.destroy();
        if (returnFocusTo?.isConnected) {
          returnFocusTo.focus();
        }
      },
    };
  }
</script>

{#if isOpen}
  <!-- svelte-ignore a11y_click_events_have_key_events, a11y_no_static_element_interactions -->
  <div
    role="presentation"
    data-dialog-scrim
    data-testid="host-ops-backdrop"
    onpointerdown={onScrimPointerDown}
    onclick={onScrimClick}
    in:fade={backdropFade()}
    out:fade={backdropFadeOut()}
    class="gp-scrim gp-gpu flex justify-end select-none bg-black/50"
    style="z-index: {LAYERS.MODAL};"
  >
    <div
      role="dialog"
      aria-modal="true"
      aria-labelledby={titleId}
      tabindex="-1"
      data-testid="host-ops-drawer"
      use:drawerFocusTrap
      onkeydown={onKeydown}
      in:sheetSlide|global={{ edge: "right" }}
      out:sheetSlide|global={{ edge: "right", outro: true }}
      class="gp-card gp-gpu flex h-full w-full max-w-2xl select-text flex-col overflow-hidden shadow-float"
      style="border-radius: var(--gp-r-xl) 0 0 var(--gp-r-xl); --gp-r-outer: var(--gp-r-xl);"
    >
      <header class="flex shrink-0 items-start justify-between gap-3 px-5 pt-5 pb-3">
        <div class="min-w-0 flex-1">
          <h2 id={titleId} class="m-0 flex items-center gap-2 text-lg font-semibold text-textPrimary">
            <Gauge size={16} class="shrink-0 text-accent" aria-hidden="true" />
            <span>Host Operations</span>
          </h2>
          <p class="mt-0.5 text-meta text-textMuted">
            Machine-wide load, memory protection, and terminal incident recovery across every repository.
          </p>
        </div>
        <button
          type="button"
          class="gp-icon-btn -mr-1.5 -mt-1 shrink-0"
          data-size="md"
          data-testid="host-ops-close"
          aria-label="Close Host Operations"
          onclick={close}
        >
          <X size={16} aria-hidden="true" />
        </button>
      </header>

      <div
        data-dialog-body
        class="@container min-h-0 flex-1 overflow-y-auto px-5 py-4 space-y-6 text-xs text-textPrimary"
      >
        <section
          id="host-ops-section-host-load"
          aria-labelledby="host-ops-heading-host-load"
          aria-describedby="host-ops-heading-host-load-desc"
          data-host-ops-section="host-load"
          class="space-y-2"
        >
          <span id="host-ops-heading-host-load-desc" class="sr-only">
            This machine's memory pressure, the agent sessions running on it, and what is using memory — for every repository.
          </span>
          <h3 id="host-ops-heading-host-load" class="gp-label">Host load</h3>
          <HostLoadSection />
          <HostReliefSection />
        </section>

        <div class="pt-2">
          <TerminalIncidentsSection />
        </div>
      </div>
    </div>
  </div>
{/if}
