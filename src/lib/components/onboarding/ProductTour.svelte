<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import X from "@lucide/svelte/icons/x";
  import ArrowRight from "@lucide/svelte/icons/arrow-right";
  import Bell from "@lucide/svelte/icons/bell";
  import Download from "@lucide/svelte/icons/download";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import Compass from "@lucide/svelte/icons/compass";
  import Check from "@lucide/svelte/icons/check";
  import Circle from "@lucide/svelte/icons/circle";
  import ShieldCheck from "@lucide/svelte/icons/shield-check";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Terminal from "@lucide/svelte/icons/terminal";
  import Bot from "@lucide/svelte/icons/bot";
  import ListChecks from "@lucide/svelte/icons/list-checks";
  import Keyboard from "@lucide/svelte/icons/keyboard";
  import Search from "@lucide/svelte/icons/search";
  import { isTauri } from "../../platform";
  import { productTour, TOUR_STEPS, type ProductTourStore } from "../../tools/productTour";
  import {
    cancelInstall,
    onboardingStore,
    refreshSuiteStatus,
    refreshToolsStatus,
    runInstall,
    runInstallStack,
  } from "../../tools/onboardingStore";
  import type { DevcouncilInAppPreset } from "../../tools/externalTools";
  import {
    AGENT_TOOL_HIGHLIGHTS,
    powerTips,
    privacyLayers,
    READY_REPLAY_PATH,
    TASKS_BOARD_COLUMNS,
    TASKS_QUICK_ADD_SAMPLE,
    TOUR_CHAPTERS,
    WELCOME_PILLARS,
    workspaceSurfaces,
  } from "../../tools/productTourContent";
  import { observeTourTarget, type TourRect } from "../../tools/productTourTarget";
  import { hostPlatform } from "../../stores/platformStore";
  import { repositoryAccessGuidance, shortcutTextLabel } from "../../ui/platformCopy";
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
  import type {
    PermissionBadge,
    SigningGuidance,
    SystemPermissionsSnapshot,
    SystemSettingsPane,
  } from "../../desktop/permissions";
  import Logo from "../Logo.svelte";
  import BrandMark from "../BrandMark.svelte";

  let {
    tour = productTour,
    onOpenRepository,
    onSettings,
    onTools,
    onTasks,
    onView,
    onFleet,
    onAgents,
    onToggleTerminal,
    onPalette,
    onShortcuts,
    onPermissions,
    onAgentSettings,
    repositoryPath = null,
    activeView = "work",
    repositoryVisible = true,
    tasksOpen = false,
    settingsOpen = false,
    fleetOpen = false,
    agentsOpen = false,
    terminalOpen = false,
  }: {
    tour?: ProductTourStore;
    onOpenRepository: () => void | Promise<unknown>;
    onSettings: () => void;
    onTools: () => void;
    onTasks: () => void;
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
  let settingsVisited = $state(false);
  let viewsVisited = $state(false);
  let workspaceVisited = $state(false);
  let tasksVisited = $state(false);
  let tipsVisited = $state(false);
  let permissionsSnapshot = $state<SystemPermissionsSnapshot | null>(null);
  let permissionsLoading = $state(false);
  let permissionsLoaded = $state(false);
  let permissionsError = $state<string | null>(null);
  let requestingNotifications = $state(false);
  let signingSummary = $state<SigningGuidance | null>(null);
  let notificationBadge = $state<PermissionBadge | null>(null);
  let wasSettingsOpen = false;
  let wasWizardOpen = false;
  let toolsLoaded = $state(false);

  const toolStatus = onboardingStore.status;
  const suiteReport = onboardingStore.suite;
  const wizardState = onboardingStore.wizard;
  const installingTool = onboardingStore.installing;
  const installProgress = onboardingStore.progressLine;
  const stackState = onboardingStore.stackInstall;

  const coreDevcouncilReady = $derived(Boolean($toolStatus?.devmap?.installed));
  const manviReady = $derived(Boolean($toolStatus?.manvi?.installed));
  const coreStackReady = $derived(coreDevcouncilReady && manviReady);
  const analysisComponents = $derived(
    $suiteReport?.suite.components.filter((c) => ["devmap", "dcstore", "dcverify", "dcgrep"].includes(c.id)) ?? [],
  );
  const analysisReadyCount = $derived(analysisComponents.filter((c) => c.installed).length);
  const analysisComplete = $derived(
    $suiteReport
      ? analysisComponents.length === 4 && analysisReadyCount === 4
      : coreDevcouncilReady,
  );
  const analysisInstallReady = $derived(Boolean($toolStatus?.devmap?.analysis_install_ready));
  const analysisInstallBlock = $derived($toolStatus?.devmap?.analysis_install_block ?? null);
  const quickInstallPreset = $derived<DevcouncilInAppPreset>(
    analysisInstallReady ? "analysis" : "devmap",
  );
  const stackReady = $derived(
    analysisInstallReady ? coreStackReady && analysisComplete : coreStackReady,
  );
  const anyInstallable = $derived(
    (!coreDevcouncilReady && ($toolStatus?.devmap?.install_ready ?? true)) ||
      (analysisInstallReady && !analysisComplete) ||
      (!manviReady && ($toolStatus?.manvi?.install_ready ?? true)),
  );

  const step = $derived(TOUR_STEPS[$tour.step] ?? "welcome");
  const chapter = $derived(TOUR_CHAPTERS[step]);
  const live = $derived(step !== "welcome" && step !== "ready");
  const selector = $derived.by(() => {
    if (step === "views" && !repositoryVisible) return "[data-tour='unavailable']";
    if (step === "workspace") return agentsOpen && !fleetOpen ? "[data-tour='agents']" : "[data-tour='fleet']";
    if (step === "agents-setup") return "[data-tour='agents']";
    if (step === "permissions") return "[data-tour='settings']";
    if (step === "tips") return "[data-tour='palette']";
    return `[data-tour='${step}']`;
  });
  const achieved = $derived(
    step === "repository"
      ? !!repositoryPath
      : step === "views"
        ? !!repositoryPath && repositoryVisible
        : step === "workspace"
          ? fleetOpen || agentsOpen || terminalOpen
          : step === "tasks"
            ? tasksOpen
            : step === "agents-setup"
              ? agentsOpen || stackReady
              : step === "permissions"
                ? settingsVisited
                : step === "tips" && tipsVisited,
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
  const surfaces = $derived(workspaceSurfaces($hostPlatform.os));
  const privacyCards = $derived(privacyLayers($hostPlatform.os));
  const tipCards = $derived(powerTips($hostPlatform.os));
  const notifEntry = $derived(
    permissionsSnapshot?.permissions.find((entry) => entry.id === "notifications") ?? null,
  );
  const isTranslocated = $derived(permissionsSnapshot?.bundle.translocated === true);
  const showAllowNotifications = $derived(
    $hostPlatform.os === "macos" && isTauri() && notifEntry?.can_request_in_app === true,
  );
  const showOpenSystemSettings = $derived(
    $hostPlatform.os === "macos" &&
      isTauri() &&
      notifEntry !== null &&
      (notifEntry.status === "denied" ||
        notifEntry.status === "stale" ||
        notifEntry.status === "not_granted"),
  );
  const targetSystemPane = $derived<SystemSettingsPane>("notifications");
  const checklist = $derived([
    { id: "repository", label: "Repository", done: !!repositoryPath },
    { id: "views", label: "Views", done: viewsVisited || (!!repositoryPath && repositoryVisible && step === "views") },
    { id: "workspace", label: "Workspace", done: workspaceVisited || fleetOpen || agentsOpen || terminalOpen },
    { id: "tasks", label: "Tasks", done: tasksVisited || tasksOpen },
    { id: "permissions", label: "Permissions", done: settingsVisited },
  ]);

  onMount(() => tour.initialize());
  // Compared by value: App hands `repositoryPath` down as a store member, and
  // a prop getter of that shape reads the whole store, so a bare read here
  // re-ran this effect (and re-added the focus listener) on every publish.
  const hasRepository = $derived(!!repositoryPath);
  $effect(() => {
    if (!$tour.open) {
      wasSettingsOpen = settingsOpen;
      return;
    }
    if (step === "views" && hasRepository && repositoryVisible) viewsVisited = true;
    if (fleetOpen || agentsOpen || terminalOpen) workspaceVisited = true;
    if (tasksOpen) tasksVisited = true;
    if (step === "permissions" && settingsOpen) settingsVisited = true;

    const returnedFromSettings = wasSettingsOpen && !settingsOpen;
    wasSettingsOpen = settingsOpen;
    const returnedFromWizard = wasWizardOpen && !$wizardState.open;
    wasWizardOpen = $wizardState.open;

    if (step === "agents-setup" || step === "ready") {
      untrack(() => {
        if (!toolsLoaded || returnedFromSettings || returnedFromWizard) {
          toolsLoaded = true;
          void refreshToolsStatus();
          void refreshSuiteStatus(repositoryPath);
        }
      });
    }

    if (step === "permissions") {
      untrack(() => {
        if (!permissionsLoaded || returnedFromSettings) {
          void loadPermissionsSnapshot(returnedFromSettings);
        }
      });
      const onFocus = () => {
        void loadPermissionsSnapshot(true);
      };
      window.addEventListener("focus", onFocus);
      return () => window.removeEventListener("focus", onFocus);
    }
  });

  async function loadPermissionsSnapshot(force = false) {
    if (permissionsLoading || (permissionsLoaded && !force)) return;
    permissionsLoading = true;
    permissionsError = null;
    try {
      const mod = await import("../../desktop/permissions");
      const snapshot = await mod.readSystemPermissions();
      permissionsSnapshot = snapshot;
      signingSummary = mod.signingGuidance(snapshot.bundle);
      const notif = snapshot.permissions.find((entry) => entry.id === "notifications");
      notificationBadge = notif ? mod.permissionBadge(notif.status, notif.required) : null;
      permissionsLoaded = true;
    } catch {
      permissionsError = "Couldn't read live system permission status.";
    } finally {
      permissionsLoading = false;
    }
  }

  async function allowNotificationsAction() {
    if (requestingNotifications) return;
    requestingNotifications = true;
    actionError = null;
    try {
      const { nativeNotificationStatus } = await import("../../workbench/client");
      await nativeNotificationStatus(true);
      await loadPermissionsSnapshot(true);
    } catch (error) {
      actionError =
        error instanceof Error ? error.message : "Couldn't request notification access.";
    } finally {
      requestingNotifications = false;
    }
  }

  async function openSystemSettingsAction() {
    actionError = null;
    try {
      const mod = await import("../../desktop/permissions");
      await mod.openSystemSettingsPane(targetSystemPane);
    } catch (error) {
      actionError =
        error instanceof Error ? error.message : "Couldn't open System Settings.";
    }
  }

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

  function leaveForTools() {
    if (!tour.dismiss()) return;
    onTools();
  }

  function openPermissionsPanel() {
    (onPermissions ?? onSettings)();
  }

  function openAgentSettingsPanel() {
    (onAgentSettings ?? onSettings)();
  }

  function openPaletteAction() {
    tipsVisited = true;
    onPalette?.();
  }

  function openShortcutsAction() {
    tipsVisited = true;
    onShortcuts?.();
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
            Take a guided tour of Waylode. Open a repository, switch across its {tourViewCount} views, explore
            Fleet and Agents, and review local-first permissions.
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
        {:else if step === "workspace"}
          <p>
            Manage every repository at once, coordinate parallel coding agents, and keep persistent shells
            underneath any view.
          </p>
          <div class="space-y-2">
            {#each surfaces as surface (surface.id)}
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
            {#if onToggleTerminal}
              <button
                type="button"
                class="gp-btn"
                disabled={!repositoryPath}
                title={repositoryPath ? "Toggle Terminal Dock" : "Open a repository first"}
                onclick={onToggleTerminal}
              >
                <Terminal size={14} /> Toggle Terminal
              </button>
            {/if}
          </div>
          {#if fleetOpen || agentsOpen || terminalOpen}
            <p role="status" class="tour-success">
              <Check size={15} />
              {agentsOpen
                ? "Agents is open."
                : fleetOpen
                  ? "Fleet is open."
                  : "Terminal Dock is open."}
            </p>
          {:else if !repositoryPath && onToggleTerminal}
            <p class="text-xs">Terminal Dock attaches to an open repository; Fleet and Agents work anytime.</p>
          {/if}
        {:else if step === "tasks"}
          <p>
            Organize work across a 5-column Kanban board ({TASKS_BOARD_COLUMNS.join(" · ")}) and hand tasks
            directly to an agent worktree with <strong>Send to agent</strong>.
          </p>
          <div class="tour-tile">
            <div class="text-xs font-medium text-textPrimary flex items-center gap-1.5">
              <ListChecks size={13} class="text-accent shrink-0" />
              <span>Quick add syntax</span>
            </div>
            <div class="mt-1.5 flex flex-wrap items-center gap-1 font-mono text-xs text-textPrimary">
              <span class="gp-chip">{TASKS_QUICK_ADD_SAMPLE}</span>
            </div>
          </div>
          <div class="flex flex-wrap gap-2">
            <button type="button" class="gp-btn" onclick={onTasks}>Open Tasks</button>
            <button type="button" class="gp-btn" onclick={onTools}>Set up optional tools</button>
          </div>
          {#if tasksOpen}
            <p role="status" class="tour-success">
              <Check size={15} /> Tasks is open. Explore the board, then continue here.
            </p>
          {/if}
          <p class="text-xs">
            The code map adds code intelligence; Manvi provides policy and agent workflows. Configure either when you need it.
          </p>
        {:else if step === "agents-setup"}
          <p>
            Waylode works out of the box and pairs with bundled MCP tools plus optional native CLIs when you want
            deeper automation.
          </p>
          <div class="tour-tile space-y-2" data-testid="tour-tools-install">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <span class="text-xs font-semibold text-textPrimary">Install DevCouncil &amp; Manvi</span>
              <div class="flex items-center gap-1.5">
                {#if $toolStatus}
                  <span class="gp-chip text-micro" data-tone={coreDevcouncilReady ? "ok" : "warn"}>
                    DevMap {coreDevcouncilReady ? "Ready" : "Missing"}
                  </span>
                {/if}
                {#if $suiteReport}
                  <span class="gp-chip text-micro" data-tone={analysisComplete ? "ok" : "neutral"}>
                    Analysis {analysisReadyCount}/4
                  </span>
                {/if}
                {#if $toolStatus}
                  <span class="gp-chip text-micro" data-tone={manviReady ? "ok" : "warn"}>
                    manvi {manviReady ? "Ready" : "Missing"}
                  </span>
                {/if}
              </div>
            </div>
            {#if $stackState.active || $installingTool !== null}
              <div class="flex items-center justify-between gap-2">
                <span class="text-xs text-textPrimary">
                  {$stackState.currentLabel ?? ($installingTool ? `Installing ${$installingTool}…` : "Installing…")}
                </span>
                <button type="button" class="gp-btn" onclick={() => void cancelInstall()}>Cancel</button>
              </div>
              {#if $installProgress}
                <p class="font-mono text-meta text-textMuted truncate">{$installProgress}</p>
              {/if}
            {:else if stackReady}
              <p role="status" class="tour-success text-xs">
                <Check size={15} /> {analysisComplete
                  ? "DevCouncil Analysis suite and Manvi are installed and ready."
                  : "DevMap and Manvi are installed and ready."}
              </p>
            {:else}
              <div class="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  class="gp-btn gp-btn-primary"
                  disabled={$stackState.active || $installingTool !== null || !anyInstallable}
                  onclick={() => void runInstallStack({ devcouncilPreset: quickInstallPreset })}
                >
                  <Download size={14} /> Install DevCouncil &amp; Manvi
                </button>
                <button type="button" class="gp-btn" onclick={leaveForTools}>Set up optional tools</button>
              </div>
            {/if}
            {#if !analysisComplete && !analysisInstallReady}
              <p class="text-micro text-textMuted leading-snug" data-testid="tour-analysis-prereq-note">
                Optional analysis suite: <span class="font-mono">dcstore</span> enables Manvi workbench runs and requires Cargo plus a local checkout until prebuilt analysis bundles ship.{#if analysisInstallBlock} ({analysisInstallBlock}){/if}
              </p>
            {/if}
            {#if $stackState.failures.length > 0}
              <div class="space-y-1">
                {#if $stackState.completed.length > 0}
                  <p role="status" class="text-xs text-ok leading-snug">
                    Installed {$stackState.completed.join(", ")}.
                  </p>
                {/if}
                {#each $stackState.failures as failure (failure.tool)}
                  <p role="alert" class="text-xs text-warn leading-snug">
                    <span class="font-mono">{failure.tool}</span>: {failure.reason}
                  </p>
                {/each}
              </div>
            {/if}
          </div>
          <div class="space-y-2">
            {#each AGENT_TOOL_HIGHLIGHTS as tool (tool.id)}
              {@const isDevcouncil = tool.id === "devmap"}
              {@const isManvi = tool.id === "manvi"}
              {@const isReady = isDevcouncil ? coreDevcouncilReady : isManvi ? manviReady : false}
              {@const statusEntry = isDevcouncil ? $toolStatus?.devmap : isManvi ? $toolStatus?.manvi : null}
              {@const canInstallSingle = isDevcouncil
                ? !coreDevcouncilReady && ($toolStatus?.devmap?.install_ready ?? true)
                : isManvi
                  ? !manviReady && ($toolStatus?.manvi?.install_ready ?? true)
                  : false}
              {@const blockedSingle =
                $toolStatus &&
                ((isDevcouncil && !coreDevcouncilReady && !$toolStatus.devmap.install_ready) ||
                  (isManvi && !manviReady && !$toolStatus.manvi.install_ready))}
              {@const missingCheckout = Boolean(blockedSingle && !statusEntry?.source_checkout)}
              <div class="tour-tile">
                <div class="flex items-center justify-between gap-2">
                  <span class="text-xs font-semibold text-textPrimary flex items-center gap-1.5">
                    {#if isManvi}
                      <BrandMark mark="manvi" size={13} class="shrink-0" />
                    {/if}
                    <span>{tool.name}</span>
                  </span>
                  <div class="flex items-center gap-1.5">
                    <span class="gp-chip" data-tone={(isDevcouncil || isManvi) && $toolStatus ? (isReady ? "ok" : "warn") : undefined}>
                      {(isDevcouncil || isManvi) && $toolStatus ? (isReady ? "Ready" : "Not installed") : tool.badge}
                    </span>
                    {#if (isDevcouncil || isManvi) && !isReady}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={$stackState.active || $installingTool !== null || !canInstallSingle}
                        onclick={() => void (isDevcouncil ? runInstall("devmap", null, "devmap") : runInstall("manvi"))}
                      >
                        {isDevcouncil ? "Install DevMap" : "Install"}
                      </button>
                    {/if}
                    {#if isDevcouncil && !analysisComplete}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={$stackState.active || $installingTool !== null || !analysisInstallReady}
                        title={!analysisInstallReady
                          ? (analysisInstallBlock ?? "Requires Cargo and a local DevCouncil checkout")
                          : undefined}
                        onclick={() => void runInstall("devmap", null, "analysis")}
                      >
                        Install suite
                      </button>
                    {/if}
                  </div>
                </div>
                <p class="text-xs text-textMuted mt-0.5 leading-snug">{tool.summary}</p>
                {#if blockedSingle}
                  <p class="text-meta text-warn mt-1">
                    {#if missingCheckout}
                      No local checkout detected — open Set up optional tools and clone in the Source step.
                    {:else}
                      {isDevcouncil ? "Needs Rust/Cargo — open Set up optional tools to review prerequisites." : "Needs Go — open Set up optional tools to review prerequisites."}
                    {/if}
                  </p>
                {:else if isDevcouncil && !analysisComplete && !analysisInstallReady}
                  <p class="text-meta text-textMuted mt-1">
                    <span class="font-mono">dcstore</span> enables Manvi workbench runs and requires Cargo plus a local checkout until prebuilt analysis bundles ship.
                  </p>
                {/if}
              </div>
            {/each}
          </div>
          <div class="flex flex-wrap gap-2">
            <button type="button" class="gp-btn" onclick={leaveForTools}>Advanced setup…</button>
            <button type="button" class="gp-btn" onclick={openAgentSettingsPanel}>
              <Bot size={14} /> Open Agent Settings
            </button>
          </div>
        {:else if step === "permissions"}
          <p>{repositoryAccessGuidance($hostPlatform.os)}</p>
          <div class="tour-tile space-y-2" data-testid="tour-live-permissions">
            {#if permissionsLoading && !permissionsSnapshot}
              <p class="text-xs text-textMuted">Checking live bundle signing and notification status…</p>
            {:else if permissionsSnapshot}
              <div class="flex items-center justify-between gap-2">
                <span class="text-xs font-semibold text-textPrimary">App signing &amp; location</span>
                {#if signingSummary}
                  <span class="gp-chip" data-tone={isTranslocated ? "warn" : signingSummary.tone === "muted" ? undefined : signingSummary.tone}>
                    {isTranslocated ? "Translocated" : signingSummary.label}
                  </span>
                {/if}
              </div>
              {#if isTranslocated}
                <p class="text-xs text-warn leading-snug">
                  Running from a translocated DMG path — move Waylode.app to /Applications so system permissions persist.
                </p>
              {:else if permissionsSnapshot.bundle.signing_kind === "adhoc" || permissionsSnapshot.bundle.signing_kind === "unsigned"}
                <p class="text-xs text-textMuted leading-snug">{signingSummary?.persistenceNote}</p>
              {:else if permissionsSnapshot.bundle.is_bundled}
                <p class="text-xs text-textMuted leading-snug">{signingSummary?.locationNote}</p>
              {:else}
                <p class="text-xs text-textMuted leading-snug">{permissionsSnapshot.bundle.signing_detail}</p>
              {/if}
              {#if notifEntry}
                <div class="flex items-center justify-between gap-2 pt-1">
                  <span class="text-xs font-semibold text-textPrimary">Notifications</span>
                  {#if notificationBadge}
                    <span class="gp-chip" data-tone={notificationBadge.tone === "muted" ? undefined : notificationBadge.tone}>
                      {notificationBadge.label}
                    </span>
                  {/if}
                </div>
                <p class="text-xs text-textMuted leading-snug">{notifEntry.summary}</p>
              {/if}
            {:else if permissionsError}
              <p class="text-xs text-textMuted">{permissionsError}</p>
            {/if}
          </div>
          <div class="space-y-2">
            {#each privacyCards as layer (layer.id)}
              <div class="tour-tile">
                <div class="text-xs font-semibold text-textPrimary">{layer.title}</div>
                <p class="text-xs text-textMuted mt-0.5 leading-snug">{layer.summary}</p>
              </div>
            {/each}
          </div>
          <p class="text-xs">
            Repository trust is a separate Waylode decision; it does not override denied folder access. Opening Waylode at login is optional in Settings.
          </p>
          <div class="flex flex-wrap gap-2">
            <button type="button" class="gp-btn" onclick={onSettings}>Open Settings</button>
            <button type="button" class="gp-btn" onclick={openPermissionsPanel}>Open Privacy &amp; Permissions</button>
            {#if showAllowNotifications}
              <button type="button" class="gp-btn" disabled={requestingNotifications} onclick={() => void allowNotificationsAction()}>
                <Bell size={14} /> {requestingNotifications ? "Requesting…" : "Allow Notifications"}
              </button>
            {/if}
            {#if showOpenSystemSettings}
              <button type="button" class="gp-btn" onclick={() => void openSystemSettingsAction()}>Open System Settings</button>
            {/if}
          </div>
          {#if settingsVisited}
            <p role="status" class="tour-success">
              <Check size={15} /> Settings opened. No permission grant is required to finish.
            </p>
          {:else}
            <p class="text-xs">
              Explore Settings, then close it to return to this step. The tour does not change permissions or credentials.
            </p>
          {/if}
        {:else if step === "tips"}
          <p>
            Speed through repositories, code lenses, recovery points, and visual presets with a few core shortcuts.
          </p>
          <div class="space-y-2">
            {#each tipCards as tip (tip.id)}
              <div class="tour-tile">
                <div class="flex items-center justify-between gap-2">
                  <span class="text-xs font-semibold text-textPrimary">{tip.title}</span>
                  <kbd class="gp-keycap">{tip.keys}</kbd>
                </div>
                <p class="text-xs text-textMuted mt-0.5 leading-snug">{tip.detail}</p>
              </div>
            {/each}
          </div>
          <div class="flex flex-wrap gap-2">
            {#if onPalette}
              <button type="button" class="gp-btn" onclick={openPaletteAction}>
                <Search size={14} /> Open Command Palette
              </button>
            {/if}
            {#if onShortcuts}
              <button type="button" class="gp-btn" onclick={openShortcutsAction}>
                <Keyboard size={14} /> Keyboard Shortcuts
              </button>
            {/if}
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
            <ul class="grid grid-cols-2 sm:grid-cols-3 gap-1.5 text-xs">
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
