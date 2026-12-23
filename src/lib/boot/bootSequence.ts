// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { NativeMenuHandlers } from "../desktop/nativeActions";
import type { RepoChange } from "../repos/events";
import type { BootSnapshot } from "./bootSnapshot";

/**
 * nativeShell.ts consumes NativeMenuHandlers without re-exporting it;
 * aliasing here keeps App.svelte's boot wiring single-sourced while the
 * shapes stay structurally identical by construction.
 */
export type NativeShellHandlers = NativeMenuHandlers;

export type BootStepName =
  | "native-shell"
  | "boot-snapshot"
  | "pending-open"
  | "workspace-restore"
  | "open-pending"
  | "recent-menu"
  | "repo-changed-listen";

export interface BootStepDeps {
  subscribeNativeShell(handlers: NativeShellHandlers): Promise<() => void>;
  /** Coalesced static boot snapshot (`cmd_boot_snapshot`). Optional for legacy callers/tests. */
  bootSnapshot?: () => Promise<BootSnapshot>;
  /** Seeds shell stores (features, tool config, window state, user config) from a boot snapshot. */
  applyBootSnapshot?: (snapshot: BootSnapshot) => void;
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

  // Run native-shell listener registration, repo-changed listener registration,
  // and the coalesced boot snapshot concurrently so independent IPCs never
  // serialize before `cmd_main_ready`.
  // A failed native-shell subscription unwinds its own listeners before
  // rethrowing; skipping the rest of boot would lose the persisted session.
  let snapshot: BootSnapshot | null = null;
  const nativeShellTask = guarded("native-shell", async () => {
    deps.track(await deps.subscribeNativeShell(handlers));
  });
  const repoChangedListenTask = guarded("repo-changed-listen", async () => {
    deps.track(
      await deps.listenRepoChanged((path, change) => deps.handleRepoChanged(path, change)),
    );
  });
  const bootSnapshotTask = deps.bootSnapshot
    ? guarded("boot-snapshot", async () => {
        snapshot = await deps.bootSnapshot!();
        const sections: ReadonlyArray<[string, { ok: boolean; error: string | null }]> = [
          ["safeMode", snapshot.safeMode],
          ["pendingOpen", snapshot.pendingOpen],
          ["toolConfig", snapshot.toolConfig],
          ["features", snapshot.features],
          ["windowState", snapshot.windowState],
          ["userConfig", snapshot.userConfig],
        ];
        for (const [name, section] of sections) {
          if (!section.ok) {
            deps.onError(
              "boot-snapshot",
              new Error(`boot snapshot section "${name}" failed: ${section.error ?? "unknown error"}`),
            );
          }
        }
        deps.applyBootSnapshot?.(snapshot);
      })
    : Promise.resolve();
  await Promise.all([nativeShellTask, repoChangedListenTask, bootSnapshotTask]);

  // Pending open is captured BEFORE restore so an external open intent is
  // not clobbered by hydration, and applied AFTER restore so hydration wins
  // nothing over it.
  let pending: string | null = null;
  if (snapshot && (snapshot as BootSnapshot).pendingOpen.ok) {
    pending = (snapshot as BootSnapshot).pendingOpen.data;
  } else {
    await guarded("pending-open", async () => {
      pending = await deps.takePendingOpen();
    });
  }
  await guarded("workspace-restore", async () => {
    // Safe mode skips the saved tabs and terminals, which are the likeliest
    // thing to crash again. A check that fails is reported, not read as "no
    // safe mode" silently; the person's saved session is then restored, since
    // losing it on a failed check would be the worse mistake.
    let safe = false;
    if (snapshot && (snapshot as BootSnapshot).safeMode.ok && (snapshot as BootSnapshot).safeMode.data) {
      safe = (snapshot as BootSnapshot).safeMode.data!.active;
    } else {
      try {
        safe = await deps.safeMode();
      } catch (err) {
        deps.onError("workspace-restore", err);
      }
    }
    if (safe) return;
    await deps.restoreWorkspace();
  });
  await guarded("open-pending", async () => {
    if (pending) await deps.openRepo(pending);
  });

  // Menu synchronization is non-critical for window interactivity: launch it
  // asynchronously so it never blocks `bootPromise` or `cmd_main_ready`, while
  // still routing any failure through `onError("recent-menu", err)`.
  void (async () => {
    try {
      await deps.syncRecentMenu(recentPaths);
    } catch (err) {
      deps.onError("recent-menu", err);
    }
  })();
}
