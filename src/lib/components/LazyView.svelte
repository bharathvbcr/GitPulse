<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import type { Component } from "svelte";
  import { SvelteMap } from "svelte/reactivity";

  /**
   * A view's dynamic import. Must be a STABLE reference — declare it once at
   * module scope in the parent, never inline as `load={() => import(...)}`.
   * An inline arrow is a new function on every render, which misses the cache
   * below and remounts the view on every parent update.
   */
  /*
   * Props are erased at this seam, as in LazyMount: a concrete prop type would
   * have to fit every deferred view, and the strict version rejected the first
   * views with required props (Code and History). App.test.ts checks that each
   * loader is handed its props in the template.
   */
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  export type ViewLoader = () => Promise<{ default: Component<any> }>;

  /**
   * Views already fetched, keyed by loader.
   *
   * The tab chain in App.svelte destroys and recreates the pane on every
   * switch. `import()` has its own module cache, but it still resolves on a
   * later microtask — long enough for a spinner to paint — so without this a
   * deferred view would flash on *every* visit rather than only the first.
   *
   * A `SvelteMap` rather than a plain one: the entry is written from the load
   * callback, and a plain map's `get` is not something `$derived` can track,
   * so the first view would resolve and never render.
   */
  const resolved = new SvelteMap<ViewLoader, Component>();

  /** Test seam: how many distinct views have been fetched so far. */
  export function loadedViewCount(): number {
    return resolved.size;
  }
</script>

<script lang="ts">
  import { motionMs } from "../motion/tokens";
  import { describeError } from "../ui/copy/describeFailure";
  import { springEasing } from "../ui/transitions";
  import Skeleton from "./Skeleton.svelte";

  /** How far a freshly loaded view rises into place (px). */
  const VIEW_RISE_PX = 6;
  const spatial = springEasing("spatial");

  /*
   * Skeleton to content hand-off. The skeleton leaves in its own 70 ms exit
   * (Skeleton.svelte); the view then enters on the `base` token with a small
   * rise. transform and opacity only, and `motionMs` is 0 under reduced
   * motion, so the hand-off becomes a cut. Svelte's css form compiles this to a
   * keyframe animation, so it runs off the main thread.
   */
  function viewEnter(_node: Element) {
    return {
      duration: motionMs("base"),
      easing: spatial,
      css: (t: number, u: number) => `opacity: ${t}; transform: translate3d(0, ${u * VIEW_RISE_PX}px, 0)`,
    };
  }

  interface Props {
    load: ViewLoader;
    /**
     * Human name for the pending and failure states. A chunk that fails to
     * load must say which view is missing rather than leave an empty pane —
     * an empty pane is indistinguishable from a view with nothing to show.
     */
    name: string;
    /**
     * Spread onto the resolved view. The same seam LazyMount uses: a concrete
     * prop type here would be the union of every deferred pane, which no
     * single loader satisfies. Empty for every caller that has no extra inputs.
     */
    props?: Record<string, unknown>;
  }

  let { load, name, props = {} }: Props = $props();

  let view = $derived(resolved.get(load));
  /**
   * True once this instance has waited for a chunk. A view that was already
   * cached mounts plainly, with no wrapper and no entrance, so a tab revisit
   * never replays the hand-off.
   */
  let handedOff = $state(false);
  let failure = $state<string | null>(null);
  /** Bumped by Try again to re-run the load effect for the same loader. */
  let attempt = $state(0);

  $effect(() => {
    const loader = load;
    // Read so a retry re-runs this effect; the loader identity has not changed.
    void attempt;
    if (resolved.has(loader)) return;
    // Guarded rather than fire-and-forget: the pane can be switched away
    // before the chunk lands, and a late failure from an abandoned load must
    // not paint an error over whatever the user is looking at now.
    let cancelled = false;
    failure = null;
    loader().then(
      (module) => {
        // Several instances of one loader (the dock's panel per tab) all start
        // before any chunk lands. The first to land hands off; a sibling that
        // finds the view already resolved is mounted plainly, and flipping it
        // to the wrapper branch now would remount the view, which a terminal
        // panel answers by opening another shell.
        if (resolved.has(loader)) return;
        handedOff = true;
        resolved.set(loader, module.default);
      },
      (error: unknown) => {
        if (cancelled) return;
        failure = describeError(error, "lazy-view");
      },
    );
    return () => {
      cancelled = true;
    };
  });
</script>

{#if view && handedOff}
  {@const View = view}
  <div class="flex-1 flex flex-col min-h-0 min-w-0" in:viewEnter data-lazy-view-handoff>
    <View {...props} />
  </div>
{:else if view}
  {@const View = view}
  <View {...props} />
{:else if failure}
  <div
    class="flex-1 flex flex-col items-center justify-center gap-2 p-6 text-center font-sans"
    role="alert"
  >
    <span class="text-sm text-textPrimary">{name} couldn't be loaded.</span>
    <span class="text-meta text-textMuted max-w-md">{failure}</span>
    <span class="text-meta text-textMuted max-w-md">
      This view ships as its own chunk, so a failed load means the install is
      incomplete — not that the view has nothing to show.
    </span>
    <!-- A button, rather than telling the user to reopen the window: a
         transient fetch failure is the common case, and retrying in place
         keeps the rest of the session (open tabs, terminal, selection). -->
    <button type="button" class="gp-btn mt-1" onclick={() => { failure = null; attempt += 1; }}>
      Try again
    </button>
  </div>
{:else}
  <!-- A skeleton rather than a line of centred text: the pane is about to be
       filled, and a placeholder that occupies roughly the same space does not
       jump when it is. The accessible name still says what is arriving. -->
  <div
    class="flex-1 flex flex-col gap-3 p-4 font-sans"
    role="status"
    aria-busy="true"
    aria-label="Loading {name}"
  >
    <Skeleton variant="text" width="35%" height="1rem" />
    <Skeleton variant="card" />
    <Skeleton variant="text" count={4} />
  </div>
{/if}
