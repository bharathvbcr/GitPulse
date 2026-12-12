import type { NativeMenuHandlers } from "../desktop/nativeActions";
import type { RepoChange } from "../repos/events";

/**
 * nativeShell.ts consumes NativeMenuHandlers without re-exporting it;
 * aliasing here keeps App.svelte's boot wiring single-sourced while the
 * shapes stay structurally identical by construction.
 */
export type NativeShellHandlers = NativeMenuHandlers;

export type BootStepName =
  | "native-shell"
  | "pending-open"
  | "workspace-restore"
  | "open-pending"
  | "recent-menu"
  | "repo-changed-listen";

export interface BootStepDeps {
  subscribeNativeShell(handlers: NativeShellHandlers): Promise<() => void>;
  takePendingOpen(): Promise<string | null>;
  restoreWorkspace(): Promise<void>;
  /** True when a crash loop put this launch in safe mode: the saved session is left alone. */
  safeMode(): Promise<boolean>;
  /** openFromExternal — applies a pending external open intent. */
  openRepo(path: string): Promise<void>;
  syncRecentMenu(paths: string[]): Promise<unknown>;
  /** The effect of a repo-changed event (`routeRepoChange`). */
  handleRepoChanged(path?: string, change?: RepoChange | null): void;
  listenRepoChanged(handler: (path?: string, change?: RepoChange | null) => void): Promise<() => void>;
  track(unlisten: () => void): void;
  onError(step: BootStepName, err: unknown): void;
}

/**
 * The app's startup sequence, dependency-injected so every step can be
 * exercised against fakes.
 *
 * Every step is individually guarded: a failure is reported through
 * onError(step, err) and boot CONTINUES with the remaining steps in order.
 * This is the whole point — pre-extraction, a throw in restoreWorkspace
 * aborted everything after it including registration of the repo-changed
 * listener, silently killing watcher-driven refresh for the whole session.
 */
export async function runBootSequence(
  deps: BootStepDeps,
  recentPaths: string[],
  handlers: NativeShellHandlers,
): Promise<void> {
  const guarded = async (step: BootStepName, body: () => Promise<void>): Promise<void> => {
    try {
      await body();
    } catch (err) {
      deps.onError(step, err);
    }
  };

  // A failed native-shell subscription unwinds its own listeners before
  // rethrowing; skipping the rest of boot would lose the persisted session.
  await guarded("native-shell", async () => {
    deps.track(await deps.subscribeNativeShell(handlers));
  });

  // Pending open is captured BEFORE restore so an external open intent is
  // not clobbered by hydration, and applied AFTER restore so hydration wins
  // nothing over it.
  let pending: string | null = null;
  await guarded("pending-open", async () => {
    pending = await deps.takePendingOpen();
  });
  await guarded("workspace-restore", async () => {
    // Safe mode skips the saved tabs and terminals, which are the likeliest
    // thing to crash again. A check that fails is reported, not read as "no
    // safe mode" silently; the person's saved session is then restored, since
    // losing it on a failed check would be the worse mistake.
    let safe = false;
    try {
      safe = await deps.safeMode();
    } catch (err) {
      deps.onError("workspace-restore", err);
    }
    if (safe) return;
    await deps.restoreWorkspace();
  });
  await guarded("open-pending", async () => {
    if (pending) await deps.openRepo(pending);
  });

  await guarded("recent-menu", async () => {
    await deps.syncRecentMenu(recentPaths);
  });

  // Registered last but reached even when every earlier step threw.
  await guarded("repo-changed-listen", async () => {
    deps.track(
      await deps.listenRepoChanged((path, change) => deps.handleRepoChanged(path, change)),
    );
  });
}

export interface BootReadinessDeps {
  isTauri: boolean;
  bootPromise: Promise<unknown>;
  readyPromises: readonly Promise<unknown>[];
  isDisposed(): boolean;
  signalMainReady(): Promise<unknown>;
  clearWakeSkeletonHint(): void;
  hydrateBackgroundTabs(): Promise<void>;
  onError(step: "main-ready" | "background-hydrate", err: unknown): void;
}

/**
 * Coordinates the handoff from boot listeners and foreground workspace restore
 * to native main-window readiness and post-boot background tab hydration.
 *
 * Extracted from App.svelte so boot tests can exercise the real
 * readiness-to-hydration ordering, disposal guard, and error reporting.
 */
export async function completeBootReadiness(deps: BootReadinessDeps): Promise<void> {
  if (deps.isTauri) {
    await Promise.allSettled([deps.bootPromise, ...deps.readyPromises]);
    if (!deps.isDisposed()) {
      try {
        await deps.signalMainReady();
      } catch (error) {
        deps.onError("main-ready", error);
      } finally {
        deps.clearWakeSkeletonHint();
      }
    }
  } else {
    deps.clearWakeSkeletonHint();
    await Promise.allSettled([deps.bootPromise]);
  }
  if (deps.isDisposed()) return;
  try {
    await deps.hydrateBackgroundTabs();
  } catch (error) {
    deps.onError("background-hydrate", error);
  }
}
