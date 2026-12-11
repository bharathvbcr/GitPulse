<script module lang="ts">
  import type { Component } from "svelte";
  import { SvelteMap } from "svelte/reactivity";

  /**
   * A deferred component's dynamic import. Must be a STABLE reference —
   * declared once at module scope, never inline as `load={() => import(...)}`,
   * for the same reason LazyView says so: an inline arrow is a new function
   * every render, misses the cache and remounts the component.
   */
  /*
   * Props are erased at this seam and checked at each call site instead. A
   * concrete prop type here would have to be the UNION of every deferred
   * component's props, which no single loader satisfies — the strict version
   * of this type rejected the first caller that had required props.
   */
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  export type MountLoader = () => Promise<{ default: Component<any> }>;

  /** Components already fetched, keyed by loader. Shared across instances. */
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  const resolved = new SvelteMap<MountLoader, Component<any>>();

  /** Test seam: how many distinct deferred components have been fetched. */
  export function mountedComponentCount(): number {
    return resolved.size;
  }

  /**
   * Test seam: fetch a deferred component into the cache now, so a server
   * render (`svelte/server`, where `$effect` never runs and so the load below
   * never starts) draws it in place, as the app does once the chunk has landed.
   * Takes the same loader the call site uses: the cache is keyed by identity.
   */
  export async function preloadMountForTests(loader: MountLoader): Promise<void> {
    if (!resolved.has(loader)) resolved.set(loader, (await loader()).default);
  }
</script>

<script lang="ts">
  import { onDestroy } from "svelte";
  import { diagnostics } from "../diagnostics/diagnostics";
  import { reportLazyMountFailure } from "./lazyMountRetry";

  /**
   * Mounts a deferred component with props, rendering NOTHING until it lands.
   *
   * The difference from `LazyView` is what the pending and failed states owe
   * the user. A view fills the pane, so it says "Loading Coverage…" and shows
   * its failure in place. An overlay has no pane: a modal that has not arrived
   * yet must draw nothing rather than paint a placeholder over the app, and a
   * modal that fails to arrive has to say so somewhere the user is looking —
   * a toast — because the surface it would have owned does not exist.
   *
   * Callers keep the component mounted once opened (rather than unmounting on
   * close) so exit transitions still play and the second open is instant; this
   * component only decides WHEN the code arrives, not how long it stays.
   */
  interface Props {
    load: MountLoader;
    /** Human name, used only when the load fails. */
    name: string;
    /** Spread onto the component once it resolves. */
    props?: Record<string, unknown>;
    /** Called when the chunk import rejects so latched callers can reset. */
    onError?: (error: unknown) => void;
    /** Called after a toast retry succeeds so unmounted overlays can reopen. */
    onRetry?: () => void;
  }

  let { load, name, props = {}, onError, onRetry }: Props = $props();

  let view = $derived(resolved.get(load));
  /** Bumped by Try again to re-run the load effect for the same loader. */
  let attempt = $state(0);
  let mounted = true;
  let retryResolve: ((succeeded: boolean) => void) | null = null;

  function settleRetry(succeeded: boolean) {
    if (!retryResolve) return;
    const resolve = retryResolve;
    retryResolve = null;
    resolve(succeeded);
  }

  /**
   * Triggers a fresh `$effect` load pass from the toast's async "Try again"
   * click handler. Kept outside `$effect` so the static effect-loop contract
   * does not see `attempt += 1` inside the same effect body that reads it.
   */
  function retryMounted(): Promise<boolean> {
    return new Promise<boolean>((resolve) => {
      retryResolve = resolve;
      attempt += 1;
    });
  }

  onDestroy(() => {
    mounted = false;
    settleRetry(true);
  });

  $effect(() => {
    const loader = load;
    // Read so a retry re-runs this effect; the loader identity has not changed.
    void attempt;
    if (resolved.has(loader)) {
      settleRetry(true);
      return;
    }
    // Guarded like LazyView's: the caller can close and unmount before the
    // chunk lands, and a late failure from an abandoned load must not raise a
    // toast about something the user is no longer waiting for.
    let cancelled = false;
    loader().then(
      (module) => {
        resolved.set(loader, module.default);
        const wasRetry = retryResolve !== null;
        settleRetry(true);
        if (wasRetry) onRetry?.();
      },
      (error: unknown) => {
        if (cancelled) return;
        if (retryResolve) {
          diagnostics.error(`lazy-mount:${name}`, error);
          onError?.(error);
          settleRetry(false);
          return;
        }
        reportLazyMountFailure(error, {
          name,
          load: loader,
          isResolved: () => resolved.has(loader),
          setResolved: (component) => resolved.set(loader, component),
          isMounted: () => mounted,
          retryMounted,
          onError,
          onRetry,
        });
      },
    );
    return () => {
      cancelled = true;
    };
  });
</script>

{#if view}
  {@const Mounted = view}
  <Mounted {...props} />
{/if}
