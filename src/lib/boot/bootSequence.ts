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

export interface RestoreWorkspaceOptions {
  /** Skip resolving, watching, and hydrating the persisted active tab (e.g. when a pending external open will replace it). */
  skipActiveHydrate?: boolean;
}

export interface BootStepDeps {
  subscribeNativeShell(handlers: NativeShellHandlers): Promise<() => void>;
  takePendingOpen(): Promise<string | null>;
  restoreWorkspace(options?: RestoreWorkspaceOptions): Promise<void>;
  /** True when a crash loop put this launch in safe mode: the saved session is left alone. */
  safeMode(): Promise<boolean>;
  /** openFromExternal — applies a pending external open intent. Returning `false` indicates the open did not activate a tab. */
  openRepo(path: string): Promise<boolean | void>;
  /** Activates/hydrates the currently active restored tab when a pending external open fails after skipped hydration. */
  activateActiveTab?(): Promise<void>;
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
 * The repo-changed listener is registered before workspace restoration
 * acquires any native watch so live events are never missed.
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

  // Pending open is captured BEFORE restore so an external open intent can
  // skip hydrating the old active tab and apply immediately after seeding.
  let pending: string | null = null;
  await guarded("pending-open", async () => {
    pending = await deps.takePendingOpen();
  });

  // Registered before workspace restoration acquires any native watch so live
  // watcher events are never missed, and still guarded independently.
  await guarded("repo-changed-listen", async () => {
    deps.track(
      await deps.listenRepoChanged((path, change) => deps.handleRepoChanged(path, change)),
    );
  });

  let restoredWithSkippedActive = false;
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
    const skipActiveHydrate = Boolean(pending);
    await deps.restoreWorkspace({ skipActiveHydrate });
    restoredWithSkippedActive = skipActiveHydrate;
  });

  let pendingOpened = false;
  await guarded("open-pending", async () => {
    if (!pending) return;
    const opened = await deps.openRepo(pending);
    pendingOpened = opened !== false;
  });

  if (restoredWithSkippedActive && !pendingOpened && deps.activateActiveTab) {
    await guarded("workspace-restore", async () => {
      await deps.activateActiveTab?.();
    });
  }

  await guarded("recent-menu", async () => {
    await deps.syncRecentMenu(recentPaths);
  });
}
