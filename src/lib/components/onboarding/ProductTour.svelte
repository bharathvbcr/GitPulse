<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import {
    X,
    ArrowRight,
    Download,
    FolderOpen,
    FolderSearch,
    Compass,
    Check,
    Circle,
    KeyRound,
    Plug,
    Sparkles,
    Terminal,
    Bot,
    Wrench,
  } from "@lucide/svelte";
  import { productTour, TOUR_STEPS, type ProductTourStore } from "../../tools/productTour";
  import {
    READY_REPLAY_PATH,
    TOUR_CHAPTERS,
    workspaceSurfaces,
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
  import { openManviFocus } from "../../ui/openManviFocus";
  import { claudeKey, type ClaudeCredentialStatus } from "../../workbench/claudeKey";
  import AgentConnectPanel from "../AgentConnectPanel.svelte";

  let {
    tour = productTour,
    onOpenRepository,
    onClone,
    onScan,
    onImport,
    onSettings,
    onTools,
    onView,
    onFleet,
    onAgents,
    onToggleTerminal,
    onAgentSettings,
    repositoryPath = null,
    activeView = "work",
    repositoryVisible = true,
    settingsOpen = false,
    fleetOpen = false,
    agentsOpen = false,
    terminalOpen = false,
  }: {
    tour?: ProductTourStore;
    onOpenRepository: () => void | Promise<unknown>;
    onClone?: () => void | Promise<unknown>;
    onScan?: () => void | Promise<unknown>;
    onImport?: () => void | Promise<unknown>;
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
  let workspaceVisited = $state(false);
  let claudeStatus = $state<ClaudeCredentialStatus | null>(null);
  let claudeLoading = $state(false);
  let claudeLoaded = $state(false);
  let wasSettingsOpen = false;

  const claudeReady = $derived(Boolean(claudeStatus?.account || claudeStatus?.keySaved));

  const step = $derived(TOUR_STEPS[$tour.step] ?? "repository");
  const chapter = $derived(TOUR_CHAPTERS[step]);
  const live = $derived(step !== "ready");
  // Target only top-level chrome that stays mounted whether or not a repository is open.
  const selector = $derived.by(() => {
    if (step === "repository") return "[data-tour='repository']";
    if (step === "workspace") return agentsOpen && !fleetOpen ? "[data-tour='agents']" : "[data-tour='fleet']";
    if (step === "agents-setup") return "[data-tour='agents']";
    return "[data-tour='repository']";
  });
  const achieved = $derived(
    step === "repository"
      ? !!repositoryPath
      : step === "workspace"
        ? fleetOpen || agentsOpen || terminalOpen || (!!repositoryPath && viewsVisited)
        : step === "agents-setup"
          ? agentsOpen || claudeReady
          : false,
  );

  const activeViewMeta = $derived(VIEW_REGISTRY[activeView]);
  // Only what is turned on: the tour must not walk the reader into a view
  // that Settings → Features closed.
  const tourViews = $derived(
    enabledViews($featureStore.disabled).map((id) => VIEW_REGISTRY[id]),
  );
  const activeViewSections = $derived.by(() => {
    const on = new Set(enabledSectionIds(activeView, $featureStore.disabled));
    return (activeViewMeta.sections ?? []).filter((section) => on.has(section.id));
  });
  const surfaces = $derived(workspaceSurfaces($hostPlatform.os));
  const visibleSurfaces = $derived(
    repositoryPath ? surfaces : surfaces.filter((surface) => surface.id !== "dock"),
  );

  const checklist = $derived([
    { id: "repository", label: "Repository", done: !!repositoryPath },
    {
      id: "workspace",
      label: "Workspace",
      done: workspaceVisited || fleetOpen || agentsOpen || terminalOpen || viewsVisited,
    },
    { id: "agents", label: "Agents & Claude", done: agentsOpen || claudeReady },
  ]);

  onMount(() => tour.initialize());

  async function loadClaudeStatus(force = false) {
    if (claudeLoading || (claudeLoaded && !force)) return;
    claudeLoading = true;
    try {
      claudeStatus = await claudeKey.status();
      claudeLoaded = true;
    } catch {
      claudeStatus = null;
      claudeLoaded = true;
    } finally {
      claudeLoading = false;
    }
  }

  $effect(() => {
    if (!$tour.open) {
      wasSettingsOpen = settingsOpen;
      return;
    }
    if (fleetOpen || agentsOpen || terminalOpen) workspaceVisited = true;

    const returnedFromSettings = wasSettingsOpen && !settingsOpen;
    wasSettingsOpen = settingsOpen;

    if (step === "agents-setup" || step === "ready") {
      untrack(() => {
        if (!claudeLoaded || returnedFromSettings) {
          void loadClaudeStatus(returnedFromSettings);
        }
      });
    }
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

  async function runDiscoveryAction(action: (() => void | Promise<unknown>) | undefined, fallbackMessage: string) {
    if (!action || busy) return;
    actionError = null;
    try {
      await action();
    } catch {
      actionError = fallbackMessage;
    }
  }

  async function leaveForTools() {
    if (!tour.dismiss()) return;
    await tick();
    onTools();
  }

  function openAgentSettingsPanel() {
    (onAgentSettings ?? onSettings)();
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
          <h1 id="product-tour-title" bind:this={heading} tabindex="-1" class="text-lg font-semibold text-textPrimary outline-none">
            {chapter.title}
          </h1>
        </div>

        {#if step === "repository"}
          <p>
            Open an existing folder, clone from a remote URL, scan a code folder, or import workspaces from VS Code or Cursor.
            If a repository could run its own code, review <strong>Trust and Open</strong> when asked.
          </p>
          <div class="flex flex-wrap gap-2" data-testid="tour-discovery-actions">
            <button type="button" class="gp-btn gp-btn-primary" disabled={busy} onclick={() => openRepository()}>
              <FolderOpen size={15} />
              {busy ? "Opening…" : "Choose a repository"}
            </button>
            {#if onClone}
              <button
                type="button"
                class="gp-btn"
                onclick={() => void runDiscoveryAction(onClone, "Couldn't open the clone dialog.")}
              >
                <Download size={14} /> Clone repository
              </button>
            {/if}
            {#if onScan}
              <button
                type="button"
                class="gp-btn"
                onclick={() => void runDiscoveryAction(onScan, "Couldn't start folder scan.")}
              >
                <FolderSearch size={14} /> Scan folder
              </button>
            {/if}
            {#if onImport}
              <button
                type="button"
                class="gp-btn"
                onclick={() => void runDiscoveryAction(onImport, "Couldn't open IDE import.")}
              >
                <Plug size={14} /> Import from IDE
              </button>
            {/if}
          </div>
          {#if repositoryPath}
            <p role="status" class="tour-success">
              <Check size={15} /> Repository open. Continue when you’re ready.
            </p>
          {:else}
            <p class="text-xs">
              No repository open yet. Canceling the picker keeps you here; you can try again or skip this step.
            </p>
          {/if}
        {:else if step === "workspace"}
          <p>
            Manage every repository at once in Fleet and coordinate parallel coding agents in Agents.
            {#if repositoryPath}
              Switch across your repository’s views or open the persistent Terminal Dock below.
            {/if}
          </p>
          <div class="space-y-2">
            {#each visibleSurfaces as surface (surface.id)}
              <div class="tour-tile">
                <div class="flex items-center justify-between gap-2">
                  <span class="text-xs font-semibold text-textPrimary">{surface.name}</span>
                  <kbd class="gp-keycap">{surface.shortcut}</kbd>
                </div>
                <p class="text-xs text-textMuted mt-0.5 leading-snug">{surface.summary}</p>
              </div>
            {/each}
          </div>
          <div class="flex flex-wrap gap-2">
            {#if onFleet}
              <button type="button" class="gp-btn" onclick={onFleet}>Open Fleet</button>
            {/if}
            {#if onAgents}
              <button type="button" class="gp-btn" onclick={onAgents}>Open Agents</button>
            {/if}
            {#if repositoryPath && onToggleTerminal}
              <button
                type="button"
                class="gp-btn"
                title="Toggle Terminal Dock"
                onclick={onToggleTerminal}
              >
                <Terminal size={14} /> Toggle Terminal
              </button>
            {/if}
          </div>
          {#if repositoryPath}
            <div class="space-y-2" data-testid="tour-workspace-views">
              <div class="text-xs font-medium text-textPrimary">Repository views</div>
              <div class="grid grid-cols-2 sm:grid-cols-3 gap-2" aria-label="Try workspace views">
                {#each tourViews as view (view.id)}
                  <button
                    type="button"
                    class="gp-btn justify-center"
                    aria-pressed={repositoryVisible && activeView === view.id}
                    onclick={() => selectView(view.id)}
                  >
                    {view.label}
                  </button>
                {/each}
              </div>
              {#if repositoryVisible}
                <p role="status" class="text-xs">
                  <strong class="text-textPrimary">{activeViewMeta.label}</strong> — {activeViewMeta.summary}
                </p>
                {#if activeViewSections.length > 0}
                  <div class="flex flex-wrap gap-1.5" aria-label="{activeViewMeta.label} sections">
                    {#each activeViewSections as section (section.id)}
                      <span class="gp-chip" title={section.summary}>{section.label}</span>
                    {/each}
                  </div>
                {/if}
              {/if}
            </div>
          {:else}
            <p class="text-xs">
              Fleet and Agents work anytime. Repository views and the Terminal Dock appear once a repository is open.
            </p>
          {/if}
          {#if fleetOpen || agentsOpen || terminalOpen}
            <p role="status" class="tour-success">
              <Check size={15} />
              {agentsOpen
                ? "Agents is open."
                : fleetOpen
                  ? "Fleet is open."
                  : "Terminal Dock is open."}
            </p>
          {/if}
          <p class="text-xs">
            Find commands anytime with <kbd class="gp-keycap">{shortcutTextLabel("⌘K", $hostPlatform.os)}</kbd>.
          </p>
        {:else if step === "agents-setup"}
          <p>
            Connect Claude Code, Codex, or Cursor to Waylode’s bundled MCP server and add a Claude API key for Mavi and AI helpers.
          </p>
          <AgentConnectPanel active={$tour.open && step === "agents-setup"} />
          <div class="tour-tile space-y-2" data-testid="tour-claude-readiness">
            <div class="flex items-center justify-between gap-2">
              <span class="text-xs font-semibold text-textPrimary">Claude API readiness</span>
              <span class="gp-chip" data-tone={claudeReady ? "ok" : undefined}>
                {claudeLoading && !claudeLoaded ? "Checking…" : claudeReady ? "Ready" : "Not configured"}
              </span>
            </div>
            {#if claudeStatus?.account}
              <p class="text-xs text-textMuted leading-snug">
                Using <strong class="text-textPrimary">{claudeStatus.account.name}</strong> from <code class="font-mono">~/.anthropic-accounts</code>.
              </p>
            {:else if claudeStatus?.keySaved}
              <p class="text-xs text-textMuted leading-snug">
                A Claude API key is saved in Waylode’s Keychain for Mavi and built-in AI helpers.
              </p>
            {:else}
              <p class="text-xs text-textMuted leading-snug">
                Add an Anthropic API key in Settings to use Claude in Mavi, or configure <code class="font-mono">~/.anthropic-accounts</code>.
              </p>
            {/if}
            <div class="flex flex-wrap gap-2">
              <button
                type="button"
                class="gp-btn gp-btn-primary"
                data-testid="tour-claude-key-cta"
                onclick={() => openManviFocus("model")}
              >
                <KeyRound size={14} /> {claudeReady ? "Manage Claude API key" : "Add Claude API key"}
              </button>
            </div>
          </div>
          <div class="flex flex-wrap items-center gap-2">
            <button type="button" class="gp-btn" onclick={onTools}>
              <Wrench size={14} /> Optional CLI setup…
            </button>
            <button type="button" class="gp-btn" onclick={openAgentSettingsPanel}>
              <Bot size={14} /> Open Agent Settings
            </button>
          </div>
        {:else}
          <p>
            You’ve reached the end of the walkthrough. Keep exploring, or replay it any time from {READY_REPLAY_PATH}.
          </p>
          <div class="tour-tile space-y-2" aria-label="Your Setup Checklist">
            <div class="text-xs font-semibold text-textPrimary flex items-center gap-1.5">
              <Sparkles size={13} class="text-accent shrink-0" />
              <span>Your Setup Checklist</span>
            </div>
            <ul class="grid grid-cols-1 sm:grid-cols-3 gap-1.5 text-xs">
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
            <button type="button" class="gp-btn" onclick={leaveForTools}>Optional CLI setup…</button>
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
              {achieved ? "Continue" : "Skip step"} <ArrowRight size={14} />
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
  .tour-coach { position: absolute; width: min(440px, calc(100vw - 32px)); padding: 20px; }
  .tour-spotlight { position: fixed; border: 2px solid var(--color-accent); border-radius: var(--gp-r-md); box-shadow: 0 0 0 4px color-mix(in srgb, var(--color-accent) 15%, transparent); pointer-events: none; }
  .tour-tile { border: 1px solid var(--color-edge); background: color-mix(in srgb, var(--color-surfaceHover) 45%, transparent); border-radius: var(--gp-r-md); padding: 10px 12px; }
  .tour-success { display: flex; align-items: flex-start; gap: 8px; color: var(--color-textPrimary); }
  .tour-success :global(svg) { flex-shrink: 0; margin-top: 3px; color: var(--color-accent); }
  .tour-focus { font-size: var(--text-xs); color: var(--color-accent); text-decoration: underline; text-underline-offset: 3px; }
  @media (prefers-reduced-motion: no-preference) { .tour-card { animation: tour-enter var(--gp-dur-fast) var(--gp-ease-effect); } }
  @keyframes tour-enter { from { opacity: 0; transform: translateY(4px); } to { opacity: 1; transform: translateY(0); } }
</style>
