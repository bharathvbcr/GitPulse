<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import { hostPlatform } from "../stores/platformStore";
  import { maviStore } from "../mavi/store.svelte";
  import { STATUS_LABEL, STATUS_PRIORITY } from "../mavi/threads";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { accessibleName } from "../ui/accessibleName";
  import { BellRing, PanelBottom } from "@lucide/svelte";
  import { onDestroy, untrack } from "svelte";
  import { agentAlertStore } from "../agents/alertStore.svelte";
  import { hostLoadPulse, type LeaseWaiter } from "../stores/hostLoadStore";
  import type { TerminalContext } from "../terminal/sessionContext";
  import { panelTabCounts } from "../terminal/panelTabCounts";
  import { activityAttentionLabel, classifyAttentionUrgency, sessionActivity } from "../terminal/sessionActivity";
  import { terminalSessions } from "../terminal/sessionRegistry";
  import { terminalPillView, type PillAttentionTone, type PillSession } from "../terminal/statusPill";
  import { isGenericLauncherTitle } from "../terminal/tabs";
  import { requestTerminalDockFocus } from "../terminal/dockFocus";
  import { diagnostics } from "../diagnostics/diagnostics";
  import LauncherIcon from "./LauncherIcon.svelte";

  /**
   * How long the pointer may spend between the pill and its portaled menu
   * before the menu closes. The menu is not a child of the pill once portaled,
   * so the leave event fires while the pointer is still on its way.
   */
  const MENU_CLOSE_GRACE_MS = 220;

  let menuOpen = $state(false);
  let menuLaunching = $state(false);
  let focusSearchOnOpen = $state(false);
  let pillEl = $state<HTMLButtonElement | null>(null);
  let activity = $state<Record<string, TerminalContext | null>>({});
  /** Builds waiting for a slot, read with the host contexts; empty when it could not be read. */
  let buildQueue = $state<LeaseWaiter[]>([]);
  /** CLI/MCP agent launches waiting for a launch lease slot; empty when it could not be read. */
  let leaseLaunchQueue = $state<LeaseWaiter[]>([]);
  let closeTimer: ReturnType<typeof setTimeout> | undefined;

  // The hover menu (search, quick-launch, host-context polling) loads as its
  // own chunk on first hover or keyboard open, keeping the entry chunk lean.
  let Menu = $state<(typeof import("./TerminalPillMenu.svelte"))["default"] | null>(null);
  let menuRequested = false;

  function ensureMenuLoaded() {
    if (Menu || menuRequested) return;
    menuRequested = true;
    import("./TerminalPillMenu.svelte").then(
      (module) => {
        Menu = module.default;
      },
      (error: unknown) => {
        menuRequested = false;
        diagnostics.error("terminal-pill:menu", error);
      },
    );
  }

  let maviUrgentSessions = $derived(
    maviStore.records
      .filter((record) => {
        const phase = maviStore.summaryOf(record)?.phase;
        return !!phase && phase !== "ended";
      })
      .map((record) => ({ record, status: maviStore.status(record) }))
      .filter((entry) => entry.status === "needs_you" || entry.status === "failed")
      .sort((a, b) => STATUS_PRIORITY.indexOf(a.status) - STATUS_PRIORITY.indexOf(b.status))
      .map(({ record, status }): PillSession => ({
        key: `mavi:${record.key}`,
        repoPath: record.target.kind === "local" ? record.target.root : record.target.dir,
        label: "Mavi",
        launcher: "manvi",
        status: status === "failed" ? "error" : "running",
        title: record.title,
        canReveal: true,
        attention: STATUS_LABEL[status],
        attentionTone: status === "failed" ? "danger" : "warn",
      })),
  );

  let pillSessions = $derived<PillSession[]>([
    ...$terminalSessions.map((session): PillSession => {
      const launcher = session.launcher ?? "shell";
      const liveAct = session.sessionId ? $sessionActivity.get(session.sessionId) : undefined;
      const registryTitle =
        session.title && !isGenericLauncherTitle(session.title, launcher)
          ? session.title
          : undefined;
      const liveTitle =
        liveAct?.title && !isGenericLauncherTitle(liveAct.title, launcher)
          ? liveAct.title
          : undefined;
      const attention = session.attention ?? activityAttentionLabel(liveAct);
      const liveUrgency = classifyAttentionUrgency(liveAct?.attention);
      const attentionTone: PillAttentionTone | null = attention
        ? session.status === "error" || liveUrgency === "error" || /fail|error/i.test(attention)
          ? "danger"
          : "warn"
        : null;
      return {
        key: session.key,
        repoPath: session.repoPath,
        label: session.label,
        launcher,
        status: session.status,
        title: registryTitle ?? liveTitle,
        checkout: session.checkout,
        sessionId: session.sessionId,
        canReveal: typeof session.reveal === "function",
        isActive: session.isActive,
        splitSlot: session.splitSlot,
        attention,
        attentionTone,
        parentSessionId: session.parentSessionId ?? null,
        childAlias: session.childAlias ?? null,
      };
    }),
    ...maviUrgentSessions,
  ]);
  let openDockTabs = $derived(panelTabCounts.countFor($panelTabCounts, $repoStore.currentPath));
  let alertSnapshot = $derived(agentAlertStore.snapshot);
  let hasQueuedLaunch = $derived(($hostLoadPulse?.launch_queue?.length ?? 0) > 0);
  let terminalPill = $derived(
    terminalPillView(pillSessions, {
      open: $repoStore.terminalOpen,
      repoPath: $repoStore.currentPath,
      activity,
      openTabs: openDockTabs,
      checkouts: $repoStore.openTabs ?? [],
      buildQueue,
      alerts: {
        total: alertSnapshot.total,
        failed: alertSnapshot.failedCount,
        waiting: alertSnapshot.waitingCount,
        highestSeverity: alertSnapshot.highestSeverity,
      },
      launchQueue: $hostLoadPulse?.launch_queue ?? [],
      leaseLaunchQueue,
    }),
  );
  // Label in name (WCAG 2.5.3): the visible tokens lead, in the order the pill
  // renders them; the alert view shows only the bell and its summary.
  let pillLabel = $derived(
    terminalPill.alertSummary
      ? accessibleName(terminalPill.alertSummary, "Dock")
      : accessibleName(
          [
            "Dock",
            terminalPill.summary,
            terminalPill.attentionLabel,
            terminalPill.alive > 0 ? terminalPill.alive : null,
          ],
          terminalPill.alive > 0
            ? `${terminalPill.alive} ${terminalPill.alive === 1 ? "session" : "sessions"}`
            : undefined,
        ),
  );
  /** Unified alerts (agentAlertStore) tone the pill first; otherwise the highlighted session's attention does. */
  let pillTone = $derived(terminalPill.alertTone ?? terminalPill.attentionTone);
  let pillChrome = $derived.by(() => {
    if (pillTone === "danger") {
      return "border-danger/65 bg-danger/15 text-danger hover:border-danger hover:bg-danger/20";
    }
    if (pillTone === "warn") {
      return "border-warn/65 bg-warn/15 text-warn hover:border-warn hover:bg-warn/20";
    }
    if (hasQueuedLaunch) {
      return "border-warn/35 bg-warn/10 text-warn";
    }
    if ($repoStore.terminalOpen) {
      return "border-accent bg-accent/10 text-accent";
    }
    return "border-edge bg-surfaceHover text-textPrimary hover:border-edgeStrong hover:bg-accent/10";
  });

  /**
   * Keep the hover menu pinned while focus is inside the menu (e.g. typing in
   * the search box or navigating results) or while a launch is in flight, so
   * pointer drift never dismisses an active search mid-keystroke.
   */
  function isMenuPinnedByInteraction(): boolean {
    if (menuLaunching || focusSearchOnOpen) return true;
    const active = typeof document !== "undefined" ? document.activeElement : null;
    return active instanceof Element && Boolean(active.closest("[data-terminal-pill-menu]"));
  }

  function showMenu() {
    clearTimeout(closeTimer);
    closeTimer = undefined;
    menuOpen = true;
    ensureMenuLoaded();
  }

  function scheduleHide() {
    clearTimeout(closeTimer);
    closeTimer = setTimeout(() => {
      closeTimer = undefined;
      if (isMenuPinnedByInteraction()) return;
      menuOpen = false;
      focusSearchOnOpen = false;
    }, MENU_CLOSE_GRACE_MS);
  }

  function onPointerLeaveMenu() {
    if (isMenuPinnedByInteraction()) return;
    scheduleHide();
  }

  function closeMenu() {
    clearTimeout(closeTimer);
    closeTimer = undefined;
    menuOpen = false;
    focusSearchOnOpen = false;
  }

  function onPillFocusOut(event: FocusEvent) {
    const next = event.relatedTarget;
    if (
      next instanceof Element &&
      (next.closest("[data-terminal-pill]") || next.closest("[data-terminal-pill-menu]"))
    ) {
      return;
    }
    scheduleHide();
  }

  function onPillKeydown(event: KeyboardEvent) {
    if (event.key === "Escape" && menuOpen) {
      event.preventDefault();
      event.stopPropagation();
      closeMenu();
      return;
    }
    if (event.key !== "ArrowDown") return;
    event.preventDefault();
    focusSearchOnOpen = true;
    showMenu();
  }

  function toggleDock() {
    const opening = !$repoStore.terminalOpen;
    repoStore.toggleTerminal();
    if (opening) requestTerminalDockFocus();
  }

  function trackPill(node: HTMLButtonElement) {
    pillEl = node;
    return () => {
      if (pillEl === node) pillEl = null;
    };
  }

  function onWindowKeydown(event: KeyboardEvent) {
    if (event.key !== "Escape" || !menuOpen) return;
    event.preventDefault();
    event.stopPropagation();
    closeMenu();
  }

  onDestroy(() => clearTimeout(closeTimer));

</script>

<svelte:window onkeydown={onWindowKeydown} />

<!-- The terminal left the header when it stopped being a view. The pill
     still toggles the dock; its menu only calls actions the dock already
     has (focus, new session, switch). -->
{#if $repoStore.currentPath}
  <!-- Justified: pointer enter/leave and focus only open the menu. The
       button inside toggles the dock; menu buttons are the other actions. -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="relative"
    data-terminal-pill
    onpointerenter={showMenu}
    onpointerleave={onPointerLeaveMenu}
    onfocusin={showMenu}
    onfocusout={onPillFocusOut}
  >
    <button
      type="button"
      {@attach trackPill}
      data-testid="terminal-pill"
      data-alert-tone={terminalPill.alertTone ?? undefined}
      data-alert-count={terminalPill.alertCount > 0 ? terminalPill.alertCount : undefined}
      aria-pressed={$repoStore.terminalOpen}
      aria-expanded={menuOpen}
      aria-controls={menuOpen && Menu ? "terminal-pill-menu" : undefined}
      aria-label={pillLabel}
      onclick={toggleDock}
      onkeydown={onPillKeydown}
      data-attention-tone={pillTone ?? undefined}
      title={terminalPill.alertSummary
        ? `${terminalPill.alertSummary} — hover or press ↓ to triage urgent alerts; click to toggle the dock (${shortcutTextLabel('⌃`', $hostPlatform.os)})`
        : `Toggle the dock (${shortcutTextLabel('⌃`', $hostPlatform.os)})`}
      class="inline-flex h-6 {hasQueuedLaunch ? 'max-w-[20rem]' : 'max-w-[16rem]'} shrink-0 items-center gap-1 whitespace-nowrap rounded-full border px-2 text-meta font-medium leading-none transition-colors {pillChrome}"
    >
      {#if terminalPill.alertSummary}
        <BellRing size={12} class="shrink-0" aria-hidden="true" />
        <span class="font-semibold tabular-nums" data-testid="terminal-pill-alert-summary">{terminalPill.alertSummary}</span>
      {:else}
        <PanelBottom size={12} class="shrink-0" />
        <span>Dock</span>
        {#if terminalPill.summary}
          {#if terminalPill.highlightedLauncher}
            <LauncherIcon kind={terminalPill.highlightedLauncher} size={11} class="shrink-0" />
          {/if}
          <span class="min-w-0 {hasQueuedLaunch ? 'max-w-[14rem]' : 'max-w-[8rem]'} truncate font-mono opacity-80" data-testid="terminal-pill-summary">{terminalPill.summary}</span>
        {/if}
        {#if terminalPill.attentionLabel}
          <span
            class="inline-flex h-4 shrink-0 items-center rounded-full px-1.5 text-micro font-medium leading-none {terminalPill.attentionTone === 'danger'
              ? 'bg-danger/20 text-danger'
              : 'bg-warn/20 text-warn'}"
            data-testid="terminal-pill-attention"
            data-tone={terminalPill.attentionTone ?? "warn"}
          >{terminalPill.attentionLabel}</span>
        {/if}
        {#if terminalPill.alive > 0}
          <span
            class="inline-flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded-full px-1 font-mono leading-none {terminalPill.attentionTone === 'danger'
              ? 'bg-danger/25 text-danger'
              : terminalPill.attentionTone === 'warn'
                ? 'bg-warn/25 text-warn'
                : 'bg-accent/25 text-accent'}"
            data-testid="terminal-pill-count"
          >{terminalPill.alive}</span>
        {/if}
      {/if}
    </button>
  </div>
  {#if menuOpen && Menu}
    <Menu
      {pillEl}
      {terminalPill}
      focusSearchOnMount={focusSearchOnOpen}
      onSearchFocused={() => { focusSearchOnOpen = false; }}
      onPointerEnter={showMenu}
      onPointerLeave={onPointerLeaveMenu}
      onFocusIn={showMenu}
      onFocusOut={onPillFocusOut}
      onClose={closeMenu}
      onToggleDock={toggleDock}
      onActivity={(patch) => { activity = { ...untrack(() => activity), ...patch }; }}
      onBuildQueue={(queue) => { buildQueue = queue; }}
      onLaunchQueue={(queue) => { leaseLaunchQueue = queue; }}
      onLaunchingChange={(busy) => { menuLaunching = busy; }}
    />
  {/if}
{/if}
