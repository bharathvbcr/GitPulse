<script lang="ts">
  import { onMount, tick } from "svelte";
  import {
    X,
    ArrowRight,
    FolderOpen,
    Compass,
    Check,
    Circle,
    ShieldCheck,
    Sparkles,
  } from "@lucide/svelte";
  import { productTour, TOUR_STEPS, type ProductTourStore } from "../../tools/productTour";
  import {
    READY_REPLAY_PATH,
    TOUR_CHAPTERS,
    WELCOME_PILLARS,
  } from "../../tools/productTourContent";
  import { observeTourTarget, type TourRect } from "../../tools/productTourTarget";
  import { hostPlatform } from "../../stores/platformStore";
  import { shortcutTextLabel } from "../../ui/platformCopy";
  import { fade } from "svelte/transition";
  import { backdropFadeOut } from "../../ui/transitions";
  import { trapFocus } from "../../ui/focusTrap";
  import { LAYERS } from "../../ui/layers";
  import { scrollEdgeFade } from "../../ui/scrollEdgeFade";
  import { VIEW_REGISTRY } from "../../views/viewRegistry";
  import { featureStore } from "../../features/featureStore";
  import { enabledSectionIds, enabledViews } from "../../features/clamp";
  import type { ViewTab } from "../../repos/persist";
  import { isImeComposition } from "../../keyboard/imeGuard";
  import Logo from "../Logo.svelte";

  let {
    tour = productTour,
    onOpenRepository,
    onSettings,
    onTools,
    onView,
    onPermissions,
    repositoryPath = null,
    activeView = "work",
    repositoryVisible = true,
    settingsOpen = false,
  }: {
    tour?: ProductTourStore;
    onOpenRepository: () => void | Promise<unknown>;
    onSettings: () => void;
    onTools: () => void;
    onTasks?: () => void;
    onView: (view: ViewTab) => void;
    onFleet?: () => void;
    onAgents?: () => void;
    onToggleTerminal?: () => void;
    onPalette?: () => void;
    onShortcuts?: () => void;
    onPermissions?: () => void;
    onAgentSettings?: () => void;
    repositoryPath?: string | null;
    activeView?: ViewTab;
    repositoryVisible?: boolean;
    tasksOpen?: boolean;
    settingsOpen?: boolean;
    fleetOpen?: boolean;
    agentsOpen?: boolean;
    terminalOpen?: boolean;
  } = $props();

  let heading = $state<HTMLHeadingElement | null>(null);
  let target = $state<TourRect | null>(null);
  let position = $state({ left: 16, top: 80 });
  let busy = $state(false);
  let actionError = $state<string | null>(null);
  let viewsVisited = $state(false);

  const step = $derived(TOUR_STEPS[$tour.step] ?? "welcome");
  const chapter = $derived(TOUR_CHAPTERS[step]);
  const live = $derived(step !== "welcome" && step !== "ready");
  const selector = $derived.by(() => {
    if (step === "views" && !repositoryVisible) return "[data-tour='unavailable']";
    return `[data-tour='${step}']`;
  });
  const achieved = $derived(
    step === "repository"
      ? !!repositoryPath
      : step === "views" && !!repositoryPath && repositoryVisible,
  );
  const activeViewMeta = $derived(VIEW_REGISTRY[activeView]);
  // Only what is turned on: the tour must not walk the reader into a view
  // that Settings → Features closed.
  const tourViews = $derived(
    enabledViews($featureStore.disabled).map((id) => VIEW_REGISTRY[id]),
  );
  const tourViewCount = $derived(
    ["no", "one", "two", "three", "four", "five"][tourViews.length] ?? String(tourViews.length),
  );
  const activeViewSections = $derived.by(() => {
    const on = new Set(enabledSectionIds(activeView, $featureStore.disabled));
    return (activeViewMeta.sections ?? []).filter((section) => on.has(section.id));
  });
  const checklist = $derived([
    { id: "repository", label: "Repository", done: !!repositoryPath },
    { id: "views", label: "Views", done: viewsVisited || (!!repositoryPath && repositoryVisible && step === "views") },
  ]);

  onMount(() => tour.initialize());
  $effect(() => {
    if (!$tour.open) return;
    if (step === "views" && repositoryPath && repositoryVisible) viewsVisited = true;
  });

  function guide(node: HTMLElement) {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    heading?.focus();
    $effect(() => {
      if (live) return observeTourTarget(selector, node, (rect, next) => { target = rect; position = next; });
      target = null;
      const trap = trapFocus(node, { autofocus: false });
      return () => trap.destroy();
    });
    return {
      destroy() {
        // Do not steal focus from a picker, trust prompt, or other app surface.
        if (node.contains(document.activeElement) || document.activeElement === document.body) {
          const replay = document.querySelector<HTMLElement>("[data-tour='replay']");
          if (replay) replay.focus();
          else if (previous?.isConnected) previous.focus();
        }
      },
    };
  }

  async function move(forward: boolean) {
    actionError = null;
    if (forward) tour.next();
    else tour.back();
    await tick();
    heading?.focus();
  }

  async function jumpTo(index: number) {
    actionError = null;
    tour.goTo(index);
    await tick();
    heading?.focus();
  }

  async function openRepository(complete = false) {
    if (busy || (complete && !tour.finish())) return;
    busy = true;
    actionError = null;
    try {
      await onOpenRepository();
    } catch {
      actionError = "The repository couldn't be opened. Try again or skip this step.";
    } finally {
      busy = false;
    }
  }

  async function leaveForTools() {
    if (!tour.dismiss()) return;
    await tick();
    onTools();
  }

  function openPermissionsPanel() {
    (onPermissions ?? onSettings)();
  }

  function selectView(id: ViewTab) {
    viewsVisited = true;
    onView(id);
  }

  function focusTarget() {
    const element = Array.from(document.querySelectorAll<HTMLElement>(selector)).find(
      (el) => el.getClientRects().length > 0,
    );
    const control = element?.matches("button")
      ? element
      : element?.querySelector<HTMLElement>("[aria-selected='true'], button");
    control?.focus();
  }

  function keydown(event: KeyboardEvent) {
    event.stopPropagation();
    if (event.key === "Escape" && !isImeComposition(event)) {
      event.preventDefault();
      tour.dismiss();
    }
  }
</script>

{#if $tour.open}
  {#if live && target && !settingsOpen}
    <div
      class="tour-spotlight"
      aria-hidden="true"
      out:fade={backdropFadeOut()}
      style:z-index={LAYERS.TOUR}
      style:left={`${target.left - 4}px`}
      style:top={`${target.top - 4}px`}
      style:width={`${target.width + 8}px`}
      style:height={`${target.height + 8}px`}
    ></div>
  {/if}
  <div
    class:tour-modal={!live}
    class:tour-live={live}
    out:fade={backdropFadeOut()}
    style:z-index={live ? LAYERS.TOUR : LAYERS.MODAL}
  >
    <div
      class="gp-card shadow-float rounded-2xl tour-card"
      class:tour-coach={live}
      style:left={live ? `${position.left}px` : undefined}
      style:top={live ? `${position.top}px` : undefined}
      role="dialog"
      aria-modal={!live}
      aria-labelledby="product-tour-title"
      tabindex="-1"
      onkeydown={keydown}
      use:guide
    >
      <header class="flex items-center justify-between gap-3 shrink-0">
        <span class="text-xs text-textMuted flex items-center gap-2">
          <Compass size={16} class="text-accent shrink-0" />
          <span>Walkthrough · {$tour.step + 1} of {TOUR_STEPS.length}</span>
          <span class="text-faint hidden sm:inline">· {chapter.shortLabel}</span>
        </span>
        <button
          type="button"
          class="gp-icon-btn"
          aria-label="Close walkthrough and resume later"
          onclick={() => tour.dismiss()}
        >
          <X size={16} />
        </button>
      </header>

      <nav class="flex items-center gap-1.5 shrink-0" aria-label="Walkthrough steps">
        {#each TOUR_STEPS as stepId, index (stepId)}
          {@const meta = TOUR_CHAPTERS[stepId]}
          <button
            type="button"
            class="h-1.5 flex-1 rounded-full cursor-pointer transition-colors {index === $tour.step
              ? 'bg-accent'
              : index < $tour.step
                ? 'bg-accent/60 hover:bg-accent/80'
                : 'bg-border hover:bg-textMuted/40'}"
            aria-label={`Step ${index + 1} of ${TOUR_STEPS.length}: ${meta.title}`}
            aria-current={index === $tour.step ? "step" : undefined}
            title={`${index + 1}. ${meta.shortLabel}`}
            onclick={() => void jumpTo(index)}
          ></button>
        {/each}
      </nav>

      <div class="space-y-3 text-sm text-textMuted leading-relaxed min-h-0 overflow-y-auto scroll-py-8" data-dialog-body use:scrollEdgeFade>
        <div class="flex items-center gap-2.5">
          {#if step === "welcome"}
            <Logo size={28} variant="badge" />
          {/if}
          <h1 id="product-tour-title" bind:this={heading} tabindex="-1" class="text-lg font-semibold text-textPrimary outline-none">
            {chapter.title}
          </h1>
        </div>

        {#if step === "welcome"}
          <p>
            Take a quick 4-step tour of Waylode. Open a repository, switch across its {tourViewCount} views,
            and jump right into your workspace.
          </p>
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
            {#each WELCOME_PILLARS as pillar (pillar.id)}
              <div class="tour-tile">
                <div class="text-xs font-semibold text-textPrimary">{pillar.title}</div>
                <p class="text-xs text-textMuted mt-0.5 leading-snug">{pillar.detail}</p>
              </div>
            {/each}
          </div>
          <p class="text-xs">
            Every step is optional. Replay anytime from {READY_REPLAY_PATH}.
          </p>
        {:else if step === "repository"}
          <p>
            {target
              ? "Try the highlighted Open button to choose a repository, or clone one from the menu beside it. You can also drop a folder onto the window or use the button below."
              : "Use the button below to choose a repository, or drop a folder onto the window."} If a repository could run its own code, review
            <strong>Trust and Open</strong> when asked.
          </p>
          <button type="button" class="gp-btn" disabled={busy} onclick={() => openRepository()}>
            <FolderOpen size={15} />
            {busy ? "Opening…" : "Choose a repository"}
          </button>
          {#if repositoryPath}
            <p role="status" class="tour-success">
              <Check size={15} /> Repository open. Continue when you’re ready.
            </p>
          {:else}
            <p class="text-xs">
              No repository open yet. Canceling the picker keeps you here; you can try again or skip.
            </p>
          {/if}
        {:else if step === "views"}
          <p>Try a view below or use the highlighted tabs. Each opens a different lens on the same repository.</p>
          <div class="grid grid-cols-2 sm:grid-cols-3 gap-2" aria-label="Try workspace views">
            {#each tourViews as view (view.id)}
              <button
                type="button"
                class="gp-btn justify-center"
                disabled={!repositoryPath}
                aria-pressed={!!repositoryPath && repositoryVisible && activeView === view.id}
                onclick={() => selectView(view.id)}
              >
                {view.label}
              </button>
            {/each}
          </div>
          {#if repositoryPath && repositoryVisible}
            <p role="status">
              <strong class="text-textPrimary">{activeViewMeta.label}</strong> — {activeViewMeta.summary}
            </p>
            {#if activeViewSections.length > 0}
              <div class="space-y-1.5" aria-label="{activeViewMeta.label} sections">
                <div class="text-xs font-medium text-textPrimary">{activeViewMeta.label} lenses</div>
                <div class="flex flex-wrap gap-1.5">
                  {#each activeViewSections as section (section.id)}
                    <span class="gp-chip" title={section.summary}>{section.label}</span>
                  {/each}
                </div>
              </div>
            {/if}
          {:else if !repositoryPath}
            <p>Open a repository to try these views, or skip for now.</p>
            <button type="button" class="gp-btn" disabled={busy} onclick={() => openRepository()}>
              Choose a repository
            </button>
          {:else}
            <p>Select a view to return to your repository.</p>
          {/if}
          <p class="text-xs">
            Find commands with <kbd class="gp-keycap">{shortcutTextLabel("⌘K", $hostPlatform.os)}</kbd>.
          </p>
        {:else}
          <p>
            You’ve reached the end of the walkthrough. Keep exploring, or replay it any time from {READY_REPLAY_PATH}.
          </p>
          <div class="tour-tile space-y-2" aria-label="Your Setup Checklist">
            <div class="text-xs font-semibold text-textPrimary flex items-center gap-1.5">
              <Sparkles size={13} class="text-accent shrink-0" />
              <span>Your Setup Checklist</span>
            </div>
            <ul class="grid grid-cols-2 gap-1.5 text-xs">
              {#each checklist as item (item.id)}
                <li class="flex items-center gap-1.5 {item.done ? 'text-textPrimary font-medium' : 'text-textMuted'}">
                  {#if item.done}
                    <Check size={13} class="text-accent shrink-0" />
                  {:else}
                    <Circle size={13} class="text-faint shrink-0" />
                  {/if}
                  <span>{item.label}</span>
                </li>
              {/each}
            </ul>
          </div>
          <p class="text-xs">
            Skipped steps stay optional. Finishing records the tour as complete; it does not grant access or confirm a repository operation.
          </p>
          <div class="flex flex-wrap gap-2">
            <button type="button" class="gp-btn" onclick={() => openRepository(true)}>
              <FolderOpen size={15} /> Finish and open a repository
            </button>
            <button type="button" class="gp-btn" onclick={openPermissionsPanel}>
              <ShieldCheck size={14} /> Privacy &amp; Permissions
            </button>
            <button type="button" class="gp-btn" onclick={leaveForTools}>Set up optional tools</button>
          </div>
        {/if}

        {#if live && target}
          <button type="button" class="tour-focus" onclick={focusTarget}>Focus highlighted control</button>
        {/if}
      </div>

      {#if $tour.error || actionError}
        <div role="alert" class="text-xs text-textMuted space-y-2 shrink-0">
          <p>{$tour.error ?? actionError}</p>
          {#if $tour.error}
            <button type="button" class="gp-btn" onclick={() => tour.closeForSession()}>Close without saving</button>
          {/if}
        </div>
      {/if}

      <footer class="flex items-center justify-between gap-3 pt-3 shrink-0">
        <button type="button" class="gp-btn" onclick={() => tour.dismiss()}>Later</button>
        <div class="flex gap-2">
          <button type="button" class="gp-btn" disabled={$tour.step === 0} onclick={() => move(false)}>Back</button>
          {#if step === "ready"}
            <button type="button" class="gp-btn-primary" onclick={() => tour.finish()}>Finish</button>
          {:else}
            <button type="button" class="gp-btn-primary" onclick={() => move(true)}>
              {step === "welcome" ? "Start tour" : achieved ? "Continue" : "Skip step"} <ArrowRight size={14} />
            </button>
          {/if}
        </div>
      </footer>
    </div>
  </div>
{/if}

<style>
  .tour-modal { position: fixed; inset: 0; display: flex; align-items: center; justify-content: center; padding: 16px; background: color-mix(in srgb, black 40%, transparent); }
  .tour-live { position: fixed; inset: 0; pointer-events: none; }
  .tour-card { width: min(560px, calc(100vw - 32px)); max-height: calc(100dvh - 32px); overflow: hidden; padding: 24px; display: flex; flex-direction: column; gap: 14px; pointer-events: auto; }
  .tour-coach { position: absolute; width: min(400px, calc(100vw - 32px)); padding: 20px; }
  .tour-spotlight { position: fixed; border: 2px solid var(--color-accent); border-radius: var(--gp-r-md); box-shadow: 0 0 0 4px color-mix(in srgb, var(--color-accent) 15%, transparent); pointer-events: none; }
  .tour-tile { border: 1px solid var(--color-edge); background: color-mix(in srgb, var(--color-surfaceHover) 45%, transparent); border-radius: var(--gp-r-md); padding: 10px 12px; }
  .tour-success { display: flex; align-items: flex-start; gap: 8px; color: var(--color-textPrimary); }
  .tour-success :global(svg) { flex-shrink: 0; margin-top: 3px; color: var(--color-accent); }
  .tour-focus { font-size: var(--text-xs); color: var(--color-accent); text-decoration: underline; text-underline-offset: 3px; }
  @media (prefers-reduced-motion: no-preference) { .tour-card { animation: tour-enter var(--gp-dur-fast) var(--gp-ease-effect); } }
  @keyframes tour-enter { from { opacity: 0; transform: translateY(4px); } to { opacity: 1; transform: translateY(0); } }
</style>
