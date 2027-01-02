<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Scrolls a list from the page on macOS and draws its scrollbar, so a loaded
   * machine cannot scroll it past its painted rows (see `ownedScroll.ts`).
   * Renders nothing elsewhere: the box keeps its native scrolling.
   *
   * Like `ScrollCue`, it sits beside the scroller in a `relative` parent of the
   * same size, and after it. A box that scrolls both ways has one per axis.
   */
  import { claimWheel, observeOverflow, type OverflowAxis } from "../dom/overflowHint";
  import { ownScroll, scrollForThumb, thumbFor } from "../dom/ownedScroll";
  import { isMacOS } from "../platform";
  import { LAYERS } from "../ui/layers";

  let {
    target,
    axis = "y",
    revision,
  }: {
    target: HTMLElement | undefined;
    axis?: OverflowAxis;
    /** Change it when the content's size changes in a way no child's box shows. */
    revision?: unknown;
  } = $props();

  const mac = isMacOS();
  let track: HTMLDivElement | undefined = $state();
  let thumb: HTMLDivElement | undefined = $state();
  let dragging = $state(false);
  let grab = 0;

  let taken = $derived(axis === "y" ? "data-gp-thumb" : "data-gp-thumb-x");
  const viewOf = (el: HTMLElement) => (axis === "y" ? el.clientHeight : el.clientWidth);
  const contentOf = (el: HTMLElement) => (axis === "y" ? el.scrollHeight : el.scrollWidth);
  const thumbOf = (el: HTMLElement) => thumbFor(axis === "y" ? el.scrollTop : el.scrollLeft, viewOf(el), contentOf(el));
  function scrollTo(el: HTMLElement, to: number) {
    if (axis === "y") el.scrollTop = to;
    else el.scrollLeft = to;
  }
  /** How far along the bar the pointer is. */
  function along(event: PointerEvent, bar: HTMLElement): number {
    const box = bar.getBoundingClientRect();
    return axis === "y" ? event.clientY - box.top : event.clientX - box.left;
  }

  function place() {
    const el = target;
    if (!el || !track || !thumb) return;
    const at = thumbOf(el);
    // The bar takes its room from the content, as the native one does.
    el.toggleAttribute(taken, at !== null);
    track.hidden = at === null;
    if (!at) return;
    thumb.style[axis === "y" ? "height" : "width"] = `${at.length}px`;
    thumb.style.transform = axis === "y" ? `translateY(${at.start}px)` : `translateX(${at.start}px)`;
  }

  $effect(() => {
    if (mac && target) return ownScroll(target, axis, mac);
  });

  $effect(() => {
    const el = target;
    if (!mac || !el || !track || !thumb) return;
    const attribute = taken;
    const stop = observeOverflow(el, axis, place);
    return () => {
      stop();
      el.removeAttribute(attribute);
    };
  });

  $effect(() => {
    void revision;
    place();
  });

  function press(event: PointerEvent) {
    const el = target;
    if (!el || !track || event.button !== 0) return;
    event.preventDefault();
    const at = thumbOf(el);
    if (!at) return;
    const pointer = along(event, track);
    if (pointer < at.start || pointer > at.start + at.length) {
      const page = viewOf(el) * 0.875 * (pointer < at.start ? -1 : 1);
      scrollTo(el, (axis === "y" ? el.scrollTop : el.scrollLeft) + page);
      return;
    }
    grab = pointer - at.start;
    dragging = true;
    track.setPointerCapture(event.pointerId);
  }

  function move(event: PointerEvent) {
    const el = target;
    if (!dragging || !el || !track) return;
    scrollTo(el, scrollForThumb(along(event, track) - grab, viewOf(el), contentOf(el)));
  }

  /** The bar lies over the box's edge, so a wheel on it belongs to the box. */
  function wheel(event: WheelEvent) {
    if (!target || event.ctrlKey || event.metaKey) return;
    target.dispatchEvent(new WheelEvent("wheel", event));
    claimWheel(event);
  }
</script>

{#if mac}
  <div
    bind:this={track}
    class="gp-scroll-thumb-track absolute {axis === "y" ? "inset-y-0 right-0" : "inset-x-0 bottom-0"}"
    style:z-index={LAYERS.STICKY}
    data-axis={axis}
    data-dragging={dragging ? "" : undefined}
    aria-hidden="true"
    hidden
    onpointerdown={press}
    onpointermove={move}
    onpointerup={() => (dragging = false)}
    onpointercancel={() => (dragging = false)}
    onlostpointercapture={() => (dragging = false)}
    onwheel={wheel}
  >
    <div bind:this={thumb} class="gp-scroll-thumb"></div>
  </div>
{/if}
