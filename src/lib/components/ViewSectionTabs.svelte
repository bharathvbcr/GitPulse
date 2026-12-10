<script lang="ts">
  import { repoStore } from "../stores/repoStore";
  import type { ViewTab } from "../repos/persist";
  import { activeSectionFor, sectionsFor, VIEW_REGISTRY } from "../views/viewRegistry";
  import { visibleSectionsFor } from "../views/viewVisibility";
  import { interfaceStore } from "../stores/interfaceStore";
  import { destinationGuide, tipGuideDescId, tipGuideKey } from "../views/viewGuide";
  import { focusTabAt, handleTablistKeydown, tabProps } from "../dom/tablist";
  import { sectionIcon } from "../views/viewIcons";
  import { sectionAttention, type AttentionContext } from "../views/viewAttention";
  import { tick } from "svelte";
  import { ChevronDown } from "@lucide/svelte";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../platform";
  import { liquidSelection } from "../ui/transitions";
  import { featureStore } from "../features/featureStore";
  import { SECTION_OVERFLOW_MIN_WIDTH, viewBarWidth } from "../ui/headerSlots";
  import { portal } from "../dom/portal";
  import { popover, popoverExit } from "../ui/popover";
  import { LAYERS } from "../ui/layers";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  /**
   * The active view's sections, drawn in the header beside the view itself.
   *
   * They used to be a second, full-width row under the header. Now the header
   * reads as one switcher: each view a pill, the active one expanded into its
   * sections, so a lens change and a view change are the same gesture in the
   * same place and the pane gets the row back.
   *
   * Only the ACTIVE view's sections render here, and they are real tabs: each
   * points at the `ViewSectionPanel` that exists for it, and the panel points
   * back. A hovered view's sections are in the header's flyout as plain
   * buttons, because their panels do not exist until that view opens; they
   * carry the same destination guides these tabs do.
   *
   * Icons with the active section's label: the label says where the reader
   * is, the icons say what else is here, and each icon's destination guide
   * says what it is on hover.
   *
   * No track of its own: this sits inside the header group's segmented
   * track, which carries `gp-liquid-tabs` on the Mac, so the tabs take the
   * liquid styling from there. A second track here drew a box inside the box
   * and made the active view's pill taller than the collapsed ones.
   */

  let {
    view,
    attention,
    /** Arrow-up from a section hands focus back to the view's own button. */
    onExitUp,
  }: {
    view: ViewTab;
    attention: AttentionContext;
    onExitUp?: () => void;
  } = $props();

  // Sections turned off in Settings → Features are not drawn; ones hidden in
  // Settings → Views are drawn only while pinned (active, or holding conflicts).
  const sections = $derived.by(() => {
    const listed = new Set(
      visibleSectionsFor(
        view,
        $interfaceStore.hiddenSections,
        {
          activeSection: $repoStore.viewSections[view] ?? null,
          conflictedCount: $repoStore.conflictedCount,
        },
        $featureStore.disabled,
      ).map((section) => section.id),
    );
    return sectionsFor(view).filter((section) => listed.has(section.id));
  });
  const active = $derived(activeSectionFor(view, $repoStore.viewSections));
  const compactOverflow = $derived(
    $viewBarWidth !== null && $viewBarWidth < SECTION_OVERFLOW_MIN_WIDTH && sections.length > 1,
  );
  const visibleSections = $derived(
    compactOverflow
      ? sections.filter((section) => section.id === active)
      : sections,
  );
  const overflowSections = $derived(
    compactOverflow
      ? sections.filter((section) => section.id !== active)
      : [],
  );
  const activeIndex = $derived(Math.max(0, visibleSections.findIndex((s) => s.id === active)));
  const groupLabel = $derived(VIEW_REGISTRY[view].label);

  let list: HTMLDivElement | undefined = $state();
  let moreButton: HTMLButtonElement | undefined = $state();
  let moreMenu: HTMLDivElement | undefined = $state();
  let moreOpen = $state(false);

  const morePlacement = $derived({
    anchor: { kind: "element" as const, element: moreButton ?? null, gap: 6 },
    estimate: { width: 200, height: 160 },
    dismiss: {
      inside: "[data-section-more-trigger], [data-section-more-menu]",
      pointer: "pointerdown" as const,
      scroll: true,
      resize: true,
      escape: "none" as const,
    },
    onDismiss: () => closeMore(false),
    revision: moreOpen ? active : null,
  });

  function closeMore(restoreFocus = false) {
    moreOpen = false;
    if (restoreFocus) moreButton?.focus();
  }

  async function toggleMore(focusFirst = false) {
    if (moreOpen) {
      closeMore(false);
      return;
    }
    moreOpen = true;
    if (focusFirst) {
      await tick();
      moreMenu?.querySelector<HTMLElement>("[data-section-more-item]")?.focus();
    }
  }

  function selectOverflowSection(sectionId: string) {
    closeMore(false);
    repoStore.setViewSection(view, sectionId);
  }

  function onMoreTriggerKeydown(event: KeyboardEvent) {
    if (event.key === "ArrowDown" || event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      void toggleMore(true);
    } else if (event.key === "Escape" && moreOpen) {
      event.preventDefault();
      closeMore(true);
    }
  }

  function onMoreMenuKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      closeMore(true);
      return;
    }
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const items = [...(moreMenu?.querySelectorAll<HTMLElement>("[data-section-more-item]") ?? [])];
    if (items.length === 0) return;
    const at = items.indexOf(document.activeElement as HTMLElement);
    const next = event.key === "ArrowDown" ? (at + 1) % items.length : (at - 1 + items.length) % items.length;
    event.preventDefault();
    items[next]?.focus();
  }

  $effect(() => {
    if (!compactOverflow && moreOpen) moreOpen = false;
  });

  /** Focus the selected section; the header's ArrowDown lands here. */
  export function focusActive() {
    focusTabAt(list, activeIndex);
  }

  function onKeydown(event: KeyboardEvent) {
    if (event.key === "ArrowUp" && onExitUp) {
      event.preventDefault();
      onExitUp();
      return;
    }
    const move = handleTablistKeydown(event.key, activeIndex, visibleSections.length);
    if (!move) return;
    event.preventDefault();
    const target = visibleSections[move.index];
    if (!target) return;
    repoStore.setViewSection(view, target.id);
    // Selection follows focus, and focus has to be moved explicitly: roving
    // tabindex changes which tab is tabbable, not where focus sits.
    focusTabAt(list, move.index);
  }

  $effect(() => {
    active;
    const el = list?.querySelector("[data-active='true']");
    if (el instanceof HTMLElement) {
      el.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  });
</script>

{#if sections.length > 1}
  <div class="sr-only">
    {#each sections as section (section.id)}
      {@const guide = destinationGuide(tipGuideKey(view, section.id))}
      {#if guide}
        <span id={tipGuideDescId(tipGuideKey(view, section.id))}>{guide.summary}</span>
      {/if}
    {/each}
  </div>
  <div
    bind:this={list}
    class="flex items-center gap-0.5"
    role="tablist"
    aria-label="{groupLabel} sections"
    tabindex="-1"
    onkeydown={onKeydown}
  >
    {#each visibleSections as section (section.id)}
      {@const isActive = active === section.id}
      {@const props = tabProps(view, section.id, isActive)}
      {@const guideKey = tipGuideKey(view, section.id)}
      {@const guide = destinationGuide(guideKey)}
      {@const Icon = sectionIcon(view, section.id)}
      {@const flag = sectionAttention(view, section.id, attention)}
      <button
        type="button"
        role={props.role}
        id={props.id}
        aria-selected={props["aria-selected"]}
        aria-controls={props["aria-controls"]}
        aria-describedby={guide ? tipGuideDescId(guideKey) : undefined}
        aria-label={flag ? `${section.label} — ${flag.reason}` : section.label}
        tabindex={props.tabindex}
        data-active={isActive ? "true" : "false"}
        data-section={section.id}
        data-tip-guide={guideKey}
        onclick={() => repoStore.setViewSection(view, section.id)}
        class="gp-seg-btn relative inline-flex h-[26px] items-center gap-1 px-2! text-meta!"
      >
        {#if macos && isActive}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: `active-section-${view}` }}
            out:sendSelection={{ key: `active-section-${view}` }}
          ></span>
        {/if}
        <!-- `relative`: on the Mac the selection pill is absolutely placed and
             would otherwise paint over a static icon. -->
        <Icon size={13} aria-hidden="true" class="relative shrink-0" />
        <span data-section-label>{section.label}</span>
        {#if flag}
          <!-- A <b>, not a <span>: the Mac liquid tabs make every span in a
               tab position:relative, which would pull the badge into the row. -->
          <b
            class="gp-attention-badge {flag.tone === 'rose' ? 'bg-danger' : 'bg-warn'} {flag.count === null ? 'gp-attention-dot' : ''}"
            aria-hidden="true">{flag.count ?? ""}</b
          >
        {/if}
      </button>
    {/each}
    {#if overflowSections.length > 0}
      <button
        bind:this={moreButton}
        type="button"
        data-section-more-trigger
        data-testid="view-section-more"
        aria-haspopup="menu"
        aria-expanded={moreOpen}
        aria-label="More {groupLabel} sections"
        onclick={() => void toggleMore(false)}
        onkeydown={onMoreTriggerKeydown}
        class="gp-seg-btn relative inline-flex h-[26px] items-center gap-1 px-2! text-meta!"
      >
        <span>More</span>
        <ChevronDown size={12} aria-hidden="true" class="shrink-0" />
      </button>
    {/if}
  </div>
  {#if moreOpen && overflowSections.length > 0 && moreButton}
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      bind:this={moreMenu}
      use:portal={"body"}
      use:popover={morePlacement}
      out:popoverExit
      data-section-more-menu
      data-testid="view-section-more-menu"
      role="menu"
      tabindex="-1"
      aria-label="More {groupLabel} sections"
      onkeydown={onMoreMenuKeydown}
      class="fixed min-w-44 gp-menu gp-pop p-1.5 text-xs text-textPrimary"
      style="z-index: {LAYERS.MENU}"
    >
      {#each overflowSections as section (section.id)}
        {@const SectionIcon = sectionIcon(view, section.id)}
        {@const flag = sectionAttention(view, section.id, attention)}
        <button
          type="button"
          role="menuitem"
          data-section-more-item={section.id}
          class="gp-view-flyout-item"
          onclick={() => selectOverflowSection(section.id)}
        >
          <SectionIcon size={13} class="shrink-0 text-textMuted" aria-hidden="true" />
          <span class="flex-1 min-w-0 truncate">{section.label}</span>
          {#if flag}
            <span class="shrink-0 rounded-full px-1.5 text-micro font-semibold text-white {flag.tone === 'rose' ? 'bg-danger' : 'bg-warn'}" title={flag.reason}
              >{flag.count ?? "!"}</span
            >
          {/if}
        </button>
      {/each}
    </div>
  {/if}
{/if}
