<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick } from "svelte";
  import { get } from "svelte/store";
  import { hostPlatform } from "../stores/platformStore";
  import { repoStore } from "../stores/repoStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { featureStore } from "../features/featureStore";
  import {
    anchorControlsPopup,
    anchorOwnsOpenPopup,
    remigrateTitle,
    TIP_WARM_WINDOW_MS,
    tipGuideOf,
    tipPullRequestOf,
    tipShowDelay,
    tipTextOf,
    TOOLTIP_ANCHOR_SELECTOR,
    tooltipAnchorFromTarget,
  } from "../dom/tipText";
  import { placeTooltipBubble, preferredTipSide } from "../dom/tipPlace";
  import { destinationGuide, type DestinationGuide, type GuideContext } from "../views/viewGuide";
  import { LAYERS } from "../ui/layers";
  import ViewGuideCard from "./ViewGuideCard.svelte";
  import PullRequestHoverCard from "./github/PullRequestHoverCard.svelte";
  import { isCaseInsensitiveFs } from "../repos/paths";
  import {
    lookupPullRequest,
    pullRequestReads,
    readForCheckout,
    type PullRequestLookup,
  } from "../github/pullRequestReads";

  /**
   * Global styled tooltip — mounted once, upgrades every `title=` in the app
   * and every `data-tip-guide` destination card.
   *
   * Rather than migrating dozens of call sites to a custom attribute, this
   * intercepts hovers/focuses on anything carrying a `title`, moves the text
   * into a `data-tip-text` attribute (which suppresses the OS-native bubble)
   * and renders it as a themed pill instead. Migration mirrors the title
   * into `aria-label` for icon-only controls, so stripping `title` never
   * erases an accessible name (see dom/tipText.ts). Svelte re-applying
   * `title` on a re-render is harmless: the next hover migrates it again.
   *
   * View and section tabs skip `title` entirely and carry `data-tip-guide`
   * instead: a one-line "Work (F10)" does not tell a new user what the pane
   * is. Those resolve through the view catalog into ViewGuideCard.
   *
   * A pull-request anchor carries `data-tip-pr` and `data-tip-pr-repo`, and
   * shows PullRequestHoverCard from the last pull-request read. Showing it
   * never calls `gh`. A number that read does not list falls back to the
   * anchor's own text.
   *
   * Shows after a short delay, follows neither mouse nor scroll (scroll hides),
   * flips above the anchor near the viewport bottom, and clamps horizontally.
 * Text wraps anywhere, not only at spaces: a file path is one unbroken word
 * and would otherwise run past the bubble's max width.
   * Canvas targets do not inherit a titled ancestor — the commit graph owns
   * GraphNodeTooltip, and a gutter layout hint must not replace it.
   * The entrance reuses the shared gp-pop keyframe (disabled under
   * prefers-reduced-motion).
   */

  const FOCUS_DELAY_MS = 120;

  let visible = $state(false);
  let placed = $state(false);
  let text = $state("");
  let guide = $state<DestinationGuide | null>(null);
  let pullRequest = $state.raw<Extract<PullRequestLookup, { kind: "found" }> | null>(null);
  let left = $state(0);
  let top = $state(0);
  let bubble: HTMLDivElement | undefined = $state();

  let activeEl: HTMLElement | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  /** Until when a hovered anchor's tip follows the pointer (`tipShowDelay`). */
  let warmUntil = 0;

  /** The app as the header shows it, so a guide card matches the bar it is on. */
  function guideContext(): GuideContext {
    const repo = get(repoStore);
    return {
      activeView: repo.activeTab,
      disabled: get(featureStore).disabled,
      hiddenSections: get(interfaceStore).hiddenSections,
      viewSections: repo.viewSections,
      conflictedCount: repo.conflictedCount,
    };
  }

  /** The tooltip text for an element, migrating a native `title` if present. */
  function anchorOf(target: EventTarget | null): HTMLElement | null {
    const el = tooltipAnchorFromTarget(target);
    return el instanceof HTMLElement ? el : null;
  }

  function cancelPending() {
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
  }

  function hide() {
    cancelPending();
    activeEl = null;
    visible = false;
    placed = false;
    guide = null;
    pullRequest = null;
    text = "";
  }

  /** The pull request an anchor names, as the last read of its repository has it. */
  function pullRequestFor(el: HTMLElement): typeof pullRequest {
    const named = tipPullRequestOf(el);
    if (!named) return null;
    const tabs = get(repoStore).openTabs;
    const read = readForCheckout(get(pullRequestReads), named.repoPath, tabs, {
      caseInsensitive: isCaseInsensitiveFs(),
    });
    const found = lookupPullRequest(read, named.number);
    return found.kind === "found" ? found : null;
  }

  function reveal() {
    if (!activeEl || !bubble) return;
    if (!activeEl.isConnected) {
      hide();
      return;
    }
    const rect = activeEl.getBoundingClientRect();
    const box = bubble.getBoundingClientRect();
    const band = activeEl.closest("[data-tip-place]");
    const side = preferredTipSide(band?.getAttribute("data-tip-place"));
    // Beside a menu, the bubble clears the whole menu, not only the row: a row
    // is inset in its panel, and clearing the row alone puts the card over
    // the panel's edge. It stays level with the row the reader is on.
    const across = side === "beside" && band ? band.getBoundingClientRect() : rect;
    const next = placeTooltipBubble(
      { left: across.left, top: rect.top, width: across.width, height: rect.height },
      { width: box.width, height: box.height },
      { width: window.innerWidth, height: window.innerHeight },
      side,
    );
    left = next.left;
    top = next.top;
    placed = true;
  }

  function scheduleShow(el: HTMLElement, delayMs: number) {
    hide();
    activeEl = el;
    const key = tipGuideOf(el);
    guide = key ? destinationGuide(key, get(hostPlatform).os, guideContext()) : null;
    pullRequest = guide ? null : pullRequestFor(el);
    text = guide ? "" : tipTextOf(el);
    if (!guide && !pullRequest && !text.trim()) return;
    timer = setTimeout(() => {
      // Decided when the delay ends, not when the pointer arrived: a pill that
      // opens its menu on pointer-enter is expanded by now. An anchor removed
      // meanwhile (a flyout row when its flyout closes) fires no mouseout, and
      // would place the bubble at (0, 0) beside nothing.
      if (!el.isConnected || anchorOwnsOpenPopup(el)) { hide(); return; }
      visible = true;
      placed = false;
      void tick().then(reveal);
    }, delayMs);
  }

  // Re-measure whenever visibility flips: covers the case where the bubble
  // ref wasn't bound yet when the timer fired.
  $effect(() => {
    if (visible) void tick().then(reveal);
  });

  function onMouseOver(event: MouseEvent) {
    const el = anchorOf(event.target);
    if (!el || el === activeEl) return;
    scheduleShow(el, tipShowDelay(performance.now(), warmUntil, anchorControlsPopup(el)));
  }

  /** Hides a tip the pointer left; if one was showing, the next one follows quickly. */
  function cool() {
    if (visible) warmUntil = performance.now() + TIP_WARM_WINDOW_MS;
    hide();
  }

  function onMouseOut(event: MouseEvent) {
    if (!activeEl) return;
    const related = event.relatedTarget;
    if (related instanceof Element && related.closest(TOOLTIP_ANCHOR_SELECTOR) === activeEl) {
      return;
    }
    cool();
  }

  function onFocusIn(event: FocusEvent) {
    const el = anchorOf(event.target);
    if (!el || el === activeEl) return;
    scheduleShow(el, FOCUS_DELAY_MS);
  }

  function onFocusOut() {
    hide();
  }

  function onDismiss() {
    warmUntil = 0;
    hide();
  }

  function onScrollCapture() {
    warmUntil = 0;
    // Any scroll anywhere (including nested lists) invalidates the anchor.
    if (visible || timer !== undefined) hide();
  }

  // A renderer writes `title` back whenever the text it binds changes, onto
  // anchors this component has already taken over. Take it straight back off:
  // left there, the OS bubble returns after its own delay — over the styled
  // one on the anchor under the pointer, and lingering as the pointer moves
  // to the next row. The open bubble follows the new text in place.
  $effect(() => {
    const observer = new MutationObserver((records) => {
      for (const record of records) {
        const el = record.target;
        if (!(el instanceof HTMLElement)) continue;
        if (record.attributeName === "aria-expanded") {
          // The anchor opened its own popup after its tip showed (a quick tip
          // beats a pill that opens its menu on pointer-enter): the popup wins.
          if (el === activeEl && anchorOwnsOpenPopup(el)) hide();
          continue;
        }
        const next = remigrateTitle(el);
        if (next === null || el !== activeEl || guide || pullRequest) continue;
        if (!next.trim()) {
          hide();
          continue;
        }
        text = next;
        if (visible) void tick().then(reveal);
      }
    });
    observer.observe(document.documentElement, { subtree: true, attributes: true, attributeFilter: ["title", "aria-expanded"] });
    return () => observer.disconnect();
  });

  // A showing bubble whose anchor leaves the document goes with it. Removal
  // fires no mouseout or focusout: a view switch from the keyboard closes the
  // header flyout under a resting pointer, and its card stayed over the pane
  // until some other anchor was hovered. Watched only while a bubble shows.
  $effect(() => {
    if (!visible) return;
    const observer = new MutationObserver(() => {
      if (activeEl && !activeEl.isConnected) hide();
    });
    observer.observe(document.body, { childList: true, subtree: true });
    return () => observer.disconnect();
  });

  // Capture-phase scroll listener: scrolling inside any container moves the
  // anchor without firing pointer events.
  $effect(() => {
    window.addEventListener("scroll", onScrollCapture, true);
    return () => {
      window.removeEventListener("scroll", onScrollCapture, true);
      cancelPending();
    };
  });
</script>

<svelte:window
  onmouseover={onMouseOver}
  onmouseout={onMouseOut}
  onfocusin={onFocusIn}
  onfocusout={onFocusOut}
  onmousedown={onDismiss}
/>

{#if visible}
  <div
    bind:this={bubble}
    role="tooltip"
    class="gp-pop pointer-events-none fixed border border-edgeStrong bg-surface text-meta leading-snug text-textPrimary shadow-pop {guide || pullRequest
      ? 'w-72 overflow-hidden rounded-xl p-0'
      : 'max-w-xs whitespace-pre-line [overflow-wrap:anywhere] rounded-lg px-2.5 py-1.5'} {placed
      ? 'opacity-100'
      : 'opacity-0'}"
    style="left: {left}px; top: {top}px; z-index: {LAYERS.TOOLTIP}"
  >
    {#if guide}
      <ViewGuideCard {guide} />
    {:else if pullRequest}
      <PullRequestHoverCard pr={pullRequest.pr} readAt={pullRequest.read.at} />
    {:else}
      {text}
    {/if}
  </div>
{/if}
