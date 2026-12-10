import type { Component } from "svelte";
import { diagnostics } from "../diagnostics/diagnostics";
import { toastStore, type ToastAction } from "../stores/toastStore";

/**
 * Plain-language copy for a failed deferred component load.
 *
 * Avoids internal chunk jargon and window-restart instructions: transient load
 * failures are recovered in place via the toast's `Try again` action or by
 * re-triggering the overlay.
 */
export function lazyMountFailureMessage(name: string): string {
  return `${name} couldn't be loaded.`;
}

export interface LazyMountRetryOptions {
  /** Human-readable name used in diagnostics and the toast message. */
  name: string;
  /** The dynamic import function to retry. */
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  load: () => Promise<{ default: Component<any> }>;
  /** Returns whether the component is already cached in LazyMount's map. */
  isResolved: () => boolean;
  /** Stores a freshly resolved component in LazyMount's shared cache. */
  // eslint-disable-next-line @typescript-eslint/no-explicit-any
  setResolved: (component: Component<any>) => void;
  /** Returns whether the originating LazyMount instance is still mounted. */
  isMounted: () => boolean;
  /**
   * Triggers a retry through the mounted LazyMount instance's `$effect` by
   * bumping its `attempt` counter, resolving `true` on success or `false` on
   * failure.
   */
  retryMounted: () => Promise<boolean>;
  /** Optional caller hook invoked after a retry succeeds so unmounted overlays can reopen. */
  onRetry?: () => void;
}

/**
 * Builds the `Try again` toast action handler for a failed `LazyMount` load.
 *
 * Returns `false` when the retry also rejects so `ToastContainer` keeps the
 * sticky error toast visible without emitting a duplicate toast. Returns `true`
 * once the chunk resolves so `ToastContainer` dismisses the toast.
 */
export function createLazyMountRetryAction(options: LazyMountRetryOptions): ToastAction {
  let inFlight: Promise<boolean> | null = null;

  const runRetry = async (): Promise<boolean> => {
    if (options.isResolved()) {
      options.onRetry?.();
      return true;
    }

    if (options.isMounted()) {
      return options.retryMounted();
    }

    try {
      const module = await options.load();
      options.setResolved(module.default);
      options.onRetry?.();
      return true;
    } catch (retryError: unknown) {
      diagnostics.error(`lazy-mount:${options.name}`, retryError);
      return false;
    }
  };

  return {
    label: "Try again",
    onClick: () => {
      if (!inFlight) {
        inFlight = runRetry().finally(() => {
          inFlight = null;
        });
      }
      return inFlight;
    },
  };
}

/**
 * Reports a `LazyMount` load failure to diagnostics, notifies the caller's
 * `onError` hook (so latched overlays can reset their mount latch and open
 * state), and displays a sticky error toast (`duration: 0`) with a `Try again`
 * action.
 */
export function reportLazyMountFailure(
  error: unknown,
  options: LazyMountRetryOptions & { onError?: (error: unknown) => void },
): string {
  diagnostics.error(`lazy-mount:${options.name}`, error);
  options.onError?.(error);
  return toastStore.error(
    lazyMountFailureMessage(options.name),
    createLazyMountRetryAction(options),
    0,
  );
}
