<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** A 3D model to turn and zoom. Give it a new key for a new model. */
  import Minus from "@lucide/svelte/icons/minus";
  import Plus from "@lucide/svelte/icons/plus";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import { untrack } from "svelte";
  import type { DecodedModel } from "../../files/assets";
  import { watchDevicePixelRatio } from "../../dom/devicePixelRatio";
  import { createModelView, type ModelView } from "../../files/modelView";

  let { model, label, onfail }: { model: DecodedModel; label: string; onfail: () => void } =
    $props();

  const TURN_PER_PIXEL = 0.01;
  const TURN_PER_KEY = 0.15;
  const ZOOM_STEP = 1.25;
  const MAX_PIXEL_RATIO = 2;

  let view: ModelView | undefined;
  /** Where each finger or button on the canvas last was. */
  const held = new Map<number, { x: number; y: number }>();

  function start(canvas: HTMLCanvasElement) {
    return untrack(() => {
      try {
        view = createModelView(canvas, model);
      } catch {
        // After this mount: the parent answers by removing this component.
        queueMicrotask(onfail);
        return;
      }
      const fit = () => {
        const ratio = Math.min(devicePixelRatio, MAX_PIXEL_RATIO);
        view?.resize(
          Math.round(canvas.clientWidth * ratio),
          Math.round(canvas.clientHeight * ratio),
        );
      };
      const observer = new ResizeObserver(fit);
      observer.observe(canvas);
      // A move to another display changes the ratio, not the element's size.
      const stopWatching = watchDevicePixelRatio(fit);
      fit();
      // A plain wheel scrolls the page; a pinch arrives as one with Ctrl held.
      // Not passive, so the pinch does not zoom the whole window as well.
      const wheel = (event: WheelEvent) => {
        if (!event.ctrlKey && !event.metaKey) return;
        event.preventDefault();
        view?.zoom(Math.exp(-event.deltaY * 0.01));
      };
      canvas.addEventListener("wheel", wheel, { passive: false });
      return () => {
        observer.disconnect();
        stopWatching();
        held.clear();
        canvas.removeEventListener("wheel", wheel);
        view?.dispose();
        view = undefined;
      };
    });
  }

  function down(event: PointerEvent) {
    if (event.button !== 0) return;
    (event.currentTarget as HTMLCanvasElement).setPointerCapture(event.pointerId);
    held.set(event.pointerId, { x: event.clientX, y: event.clientY });
  }

  function drag(event: PointerEvent) {
    const last = held.get(event.pointerId);
    if (!last) return;
    const now = { x: event.clientX, y: event.clientY };
    const other = [...held].find(([id]) => id !== event.pointerId)?.[1];
    if (other) {
      // Two fingers: how far apart they are is the zoom.
      const gap = (at: { x: number; y: number }) => Math.hypot(at.x - other.x, at.y - other.y);
      if (gap(last) > 0 && gap(now) > 0) view?.zoom(gap(now) / gap(last));
    } else {
      view?.rotate((now.x - last.x) * TURN_PER_PIXEL, (now.y - last.y) * TURN_PER_PIXEL);
    }
    held.set(event.pointerId, now);
  }

  function release(event: PointerEvent) {
    held.delete(event.pointerId);
  }

  function key(event: KeyboardEvent) {
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    const act: Record<string, () => void> = {
      ArrowLeft: () => view?.rotate(-TURN_PER_KEY, 0),
      ArrowRight: () => view?.rotate(TURN_PER_KEY, 0),
      ArrowUp: () => view?.rotate(0, -TURN_PER_KEY),
      ArrowDown: () => view?.rotate(0, TURN_PER_KEY),
      "+": () => view?.zoom(ZOOM_STEP),
      "=": () => view?.zoom(ZOOM_STEP),
      "-": () => view?.zoom(1 / ZOOM_STEP),
      "0": () => view?.reset(),
    };
    if (!act[event.key]) return;
    event.preventDefault();
    act[event.key]();
  }
</script>

<div class="space-y-2">
  <!-- Justified: application is the role for a widget that takes its own keys,
       and the canvas is what receives them. -->
  <!-- svelte-ignore a11y_no_interactive_element_to_noninteractive_role -->
  <canvas
    tabindex="0"
    role="application"
    aria-label="3D model {label}. Arrow keys turn it, plus and minus zoom, zero resets."
    class="block w-full max-w-3xl h-[50vh] rounded-xl border border-edgeStrong shadow-card bg-surface touch-pan-y cursor-grab active:cursor-grabbing"
    data-testid="asset-model"
    onpointerdown={down}
    onpointermove={drag}
    onpointerup={release}
    onpointercancel={release}
    onkeydown={key}
    {@attach start}
  ></canvas>
  <div class="flex items-center gap-2">
    <button type="button" class="gp-btn text-meta" data-size="sm" aria-label="Zoom out" onclick={() => view?.zoom(1 / ZOOM_STEP)}>
      <Minus size={12} />
    </button>
    <button type="button" class="gp-btn text-meta" data-size="sm" aria-label="Zoom in" onclick={() => view?.zoom(ZOOM_STEP)}>
      <Plus size={12} />
    </button>
    <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => view?.reset()}>
      <RotateCcw size={12} />
      <span>Reset view</span>
    </button>
    <span class="text-textMuted">Drag to turn. Textures and animation are not shown.</span>
  </div>
</div>
