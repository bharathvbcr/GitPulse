<script lang="ts">
  /**
   * Row 2 of the header: the lenses on the selected repository
   * (HEADER_SPEC section 3).
   *
   * Row 1 says which repository or workspace surface you are on; this row says
   * how you are looking at it, and what state it is in. Left to right: the view
   * switcher, the view's own toolbar when the row is wide enough to hold it
   * (`ViewContextBar` hands its node to the slot below), the page search, a
   * drag zone, the glance (`ViewBarGlance`), then the trailing cluster: this
   * repository's Agents pill, the Terminal pill, the uncommitted chip and
   * Refresh. The two "come here" controls sit nearest the
   * content; the passive state sits at the edge.
   *
   * Under Fleet, Agents or Tasks the row stays mounted at the same height with
   * the repository-only controls `inert` and hidden, and the surface's name in
   * their place, so the workspace below never jumps. The search field stays,
   * as the repository palette for the repository whose tab was last active
   * (`PageSearch`). Widths are container queries on this
   * element, not the window, so a narrow stage behaves like a narrow window.
   */
  import { onMount, untrack } from "svelte";
  import { fade } from "svelte/transition";
  import { Bot, ChevronDown, FileDiff, Focus, RefreshCw } from "@lucide/svelte";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { focusModeStore } from "../stores/focusModeStore";
  import { notificationRoutingStore } from "../notifications/routing";
  import { isCaseInsensitiveFs } from "../repos/paths";
  import { headerAgentPlane } from "../agents/headerPlane";
  import { plural } from "../agents/plane";
  import { setAgentsRepositoryScope } from "../agents/scope";
  import { ensurePlaneRead, repoAgentPill } from "../agents/repoAttention";
  import { agentPlaneStore, sweepTargets } from "../agents/store";
  import { LAYERS } from "../ui/layers";
  import { backdropFade, backdropFadeOut } from "../ui/transitions";
  import { swapRow } from "../ui/headerMotion";
  import { registerContextSlot, reportViewBarWidth } from "../ui/headerSlots";
  import ScrollCue from "./ScrollCue.svelte";
  import PageSearch from "./PageSearch.svelte";
  import TerminalPill from "./TerminalPill.svelte";
  import ViewTabBar from "./ViewTabBar.svelte";
  import { diagnostics } from "../diagnostics/diagnostics";

  let { conflictedCount = 0 }: { conflictedCount?: number } = $props();

  const SURFACE_LABEL = { fleet: "Fleet", agents: "All Agents", tasks: "All Tasks" } as const;
  const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };

  let bar: HTMLElement | undefined = $state();
  let scroller: HTMLDivElement | undefined = $state();
  let slot: HTMLDivElement | undefined = $state();
  let focusTrigger: HTMLButtonElement | undefined = $state();
  let focusMenuOpen = $state(false);

  const anyFocusActive = $derived(
    $focusModeStore.active || $interfaceStore.zenMode || $notificationRoutingStore.focusDnd,
  );
  const activeFocusCount = $derived(
    Number($focusModeStore.active) + Number($interfaceStore.zenMode) + Number($notificationRoutingStore.focusDnd),
  );

  let FocusMenuComponent = $state<(typeof import("./FocusMenu.svelte"))["default"] | null>(null);
  let focusMenuRequested = false;
  function toggleFocusMenu() {
    focusMenuOpen = !focusMenuOpen;
    if (focusMenuOpen && !focusMenuRequested) {
      focusMenuRequested = true;
      import("./FocusMenu.svelte").then(
        (module) => {
          FocusMenuComponent = module.default;
        },
        (error: unknown) => {
          focusMenuRequested = false;
          diagnostics.error("viewbar:focus-menu", error);
        },
      );
    }
  }

  const surface = $derived($interfaceStore.globalSurface);
  const onRepository = $derived(surface === "repository");
  const surfaceLabel = $derived(surface === "repository" ? "" : SURFACE_LABEL[surface]);

  const repoPath = $derived($repoStore.currentPath ?? "");
  const agents = $derived(
    repoAgentPill({
      plane: $headerAgentPlane.plane,
      probes: $headerAgentPlane.probes,
      repoPath,
      paths: pathOpts,
      scanning: $agentPlaneStore.scanning,
    }),
  );

  // Row 2 mounting on a repository the Agents read has not covered asks the
  // shared sweep for it (once per repository). Nothing here polls: after this
  // the plane is read when the Agents surface asks, as before.
  const readTargets = $derived(sweepTargets($repoStore.openTabs));
  $effect(() => {
    const path = repoPath;
    const state = $agentPlaneStore;
    if (!path || !onRepository) return;
    const targets = untrack(() => readTargets);
    untrack(() => {
      ensurePlaneRead({ store: agentPlaneStore, state, repoPath: path, targets, paths: pathOpts });
    });
  });
  const agentsLabel = $derived.by(() => {
    if (agents.state === "unknown") return `Agents, ${agents.phrase.toLowerCase()}. ${agents.why} Open Agents for this repository`;
    const live = agents.live > 0 ? `, ${plural(agents.live, "agent running", "agents running")}` : "";
    return agents.state === "attention"
      ? `Agents, ${agents.phrase.toLowerCase()}${live}`
      : `Agents${live}`;
  });

  // The repository-only controls (switcher, context slot, glance, pills,
  // Refresh) fade (opacity only) when a global surface takes over and when the
  // repository comes back; `concealed` is the final `hidden`, set after the
  // fade out and before the fade in, so they are never half-hidden. The search
  // field is not one of them: it stays, as the repository palette.
  let switcher: HTMLDivElement | undefined = $state();
  let trailing: HTMLDivElement | undefined = $state();
  let concealed = $state(!untrack(() => onRepository));
  let swapped: boolean | null = null;
  let swapping: Animation[] = [];
  $effect(() => {
    const show = onRepository;
    const ready = switcher;
    if (!ready || swapped === show) return;
    const first = swapped === null;
    swapped = show;
    if (first) return;
    // A swap interrupted by the next one settles first, so the last word is the newest.
    for (const animation of swapping) animation.cancel();
    if (show) concealed = false;
    // The trailing cluster is `display: contents`, so its children fade, not it.
    const targets = [ready, slot, ...(trailing ? Array.from(trailing.children) : [])];
    swapping = targets.flatMap((el) => {
      if (!(el instanceof HTMLElement)) return [];
      const animation = swapRow(el, show, () => {
        if (swapped === show) concealed = !show;
      });
      return animation ? [animation] : [];
    });
    // Nothing animated (reduced motion): the state is final now.
    if (swapping.length === 0) concealed = !show;
  });

  const dirty = $derived($repoStore.statuses.length);

  function openAgents() {
    setAgentsRepositoryScope(repoPath || null);
    interfaceStore.setAgentsOpen(true);
  }

  // The glance is its own chunk, loaded once the row is up: everything it
  // shows arrives after the first paint anyway, and the entry chunk has no
  // room for it (vite.config.ts MAX_PRODUCTION_CHUNK_BYTES).
  let Glance = $state<(typeof import("./ViewBarGlance.svelte"))["default"] | null>(null);
  onMount(() => {
    import("./ViewBarGlance.svelte").then(
      (module) => {
        Glance = module.default;
      },
      (error: unknown) => {
        // Only the glance is missing; every fact it shows has its own home.
        diagnostics.error("viewbar:glance", error);
      },
    );
  });

  onMount(() => {
    const dispose = slot ? registerContextSlot(slot) : () => {};
    let observer: ResizeObserver | undefined;
    if (bar && typeof ResizeObserver === "function") {
      observer = new ResizeObserver((entries) => {
        const width = entries[0]?.contentRect.width;
        if (typeof width === "number") reportViewBarWidth(width);
      });
      observer.observe(bar);
    }
    return () => {
      observer?.disconnect();
      dispose();
    };
  });
</script>

<!-- Justified: the bare drag-region attribute starts a window drag only on a
     direct hit, so the controls inside keep their own clicks. -->
<nav
  bind:this={bar}
  aria-label="Views"
  data-viewbar
  data-waylode-moddable="true"
  data-waylode-region="viewbar"
  data-tauri-drag-region
  class="@container gp-glass gp-repo-tabs relative flex h-9 shrink-0 items-center text-xs select-none"
  style:z-index={LAYERS.STICKY}
>
  {#if !onRepository}
    <span
      class="absolute left-3 top-1/2 -translate-y-1/2 text-sm font-medium text-textPrimary"
      data-viewbar-surface={surface}
      in:fade={backdropFade()}
      out:fade={backdropFadeOut()}
    >{surfaceLabel}</span>
  {/if}

  <!-- Under a global surface the repository-only groups below leave the
       layout (after their fade) and the row pads past the surface's name, so
       the search field takes their room; the row's height never changes. -->
  <div
    class="flex h-full min-w-0 flex-1 items-center gap-2 px-2"
    style:padding-left={concealed ? "6.5rem" : undefined}
    data-viewbar-controls
  >
    <div bind:this={switcher} class="relative h-full min-w-0 shrink" hidden={concealed} inert={!onRepository} data-viewbar-repo-only>
      <div bind:this={scroller} class="gp-header-scroll h-full min-w-0">
        <!-- Everything in this row is measured as overflow, so nothing may sit
             after the last control: the drag spacer is outside the scroller,
             or the overflow cue would land over empty space. -->
        <div class="flex h-full w-max min-w-full items-center gap-1.5" data-tauri-drag-region>
          <ViewTabBar {conflictedCount} />
        </div>
      </div>
      <ScrollCue target={scroller} axis="x" diffuse />
    </div>

    <!-- The view's own toolbar lands here from 1600px (ViewContextBar):
         History's list segment, Work's conflict count. -->
    <div
      bind:this={slot}
      class="flex min-w-0 items-center gap-3 empty:hidden"
      data-viewbar-context
      data-viewbar-repo-only
      data-tauri-drag-region
      hidden={concealed}
      inert={!onRepository}
    ></div>

    <!-- The one search field, for whatever page is on screen
         (search/pageSearch.svelte.ts). It takes three shares of the free
         width to the drag spacer's one; the spacer keeps a 48px floor so the
         window can always be grabbed. Its own floor is 160px from a 1400px
         row and 96px below that: at the default 1280px window Work's switcher
         needs the difference, and the switcher wins it. -->
    <PageSearch />

    <div class="h-full min-w-12 flex-1" data-tauri-drag-region></div>

    <!-- The trailing cluster is one group so a global surface can hide it
         whole; it takes no box of its own (`contents`), so its children stay
         flex items of the row. -->
    <div bind:this={trailing} class="contents" hidden={concealed} inert={!onRepository} data-viewbar-repo-only>
    <!-- The glance: overlap with other worktrees, the branch's pull request,
         the last fetch, the stash. Absent when there is nothing to say. -->
    {#if Glance}<Glance onOpenAgents={openAgents} />{/if}

    {#if agents.state !== "none"}
      <button
        type="button"
        class="gp-chip shrink-0 cursor-pointer"
        data-tone={agents.tone ?? (agents.state === "unknown" ? "unknown" : "accent")}
        data-testid="viewbar-agents"
        data-agents-state={agents.state}
        aria-label={agentsLabel}
        title={agentsLabel}
        onclick={openAgents}
      >
        <Bot size={12} aria-hidden="true" />
        <span class="hidden @min-[1100px]:inline">{agents.state === "attention" || agents.state === "unknown" ? agents.phrase : "Agents"}</span>
        {#if agents.state === "unknown"}
          <!-- Narrow rows keep the icon: the "?" stands for the word, and the
               tooltip carries the cause. -->
          <span class="@min-[1100px]:hidden" aria-hidden="true">?</span>
        {:else if agents.live > 0}
          <span class="font-mono tabular-nums" aria-hidden="true">{agents.live}</span>
        {/if}
      </button>
    {/if}

    <button
      bind:this={focusTrigger}
      type="button"
      class="gp-chip shrink-0 cursor-pointer"
      data-tone={anyFocusActive ? "accent" : "neutral"}
      data-testid="agent-focus-toggle"
      data-focus-menu-trigger
      aria-label={activeFocusCount > 0 ? `Focus (${activeFocusCount} active)` : "Focus"}
      aria-haspopup="menu"
      aria-expanded={focusMenuOpen}
      title="Focus options: Workspace focus, Zen layout, and Mute notifications"
      onclick={toggleFocusMenu}
    >
      <Focus size={12} aria-hidden="true" />
      <span>Focus</span>
      {#if activeFocusCount > 0}
        <span class="font-mono tabular-nums" aria-hidden="true">{activeFocusCount}</span>
      {/if}
      <ChevronDown size={11} aria-hidden="true" />
    </button>

    <TerminalPill />

    {#if dirty > 0}
      <button
        type="button"
        class="gp-chip shrink-0 cursor-pointer"
        data-tone="warn"
        data-testid="viewbar-uncommitted"
        title="Preview uncommitted files and modifications"
        aria-label="Preview {dirty} uncommitted changes"
        onclick={() => void repoStore.previewUncommitted()}
      >
        <FileDiff size={12} aria-hidden="true" />
        <span class="font-mono tabular-nums" aria-hidden="true">{dirty}</span>
        <span class="hidden @min-[1100px]:inline" aria-hidden="true">uncommitted</span>
      </button>
    {/if}

    <button
      type="button"
      class="gp-icon-btn shrink-0"
      data-testid="viewbar-refresh"
      title="Refresh status"
      aria-label="Refresh status"
      onclick={() => repoStore.refresh()}
    >
      <RefreshCw size={14} class={$repoStore.isLoading ? "animate-spin motion-reduce:animate-none" : ""} aria-hidden="true" />
    </button>
    </div>
  </div>
</nav>

{#if FocusMenuComponent && focusMenuOpen && focusTrigger}
  <FocusMenuComponent anchor={focusTrigger} open={focusMenuOpen} onClose={() => (focusMenuOpen = false)} />
{/if}
