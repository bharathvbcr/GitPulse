// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Unified, phase-gated startup coordinator (`BootCoordinator`).
 *
 * Centralizes cold-start orchestration into four explicit phases:
 *   - `pre-paint`: before mount / ready gate begins
 *   - `ready-gate`: runs `subscribeNativeShell()` and `cmd_boot_snapshot`
 *     concurrently, distributes typed section payloads to shell stores,
 *     restores the active workspace tab, and registers core listeners before
 *     `cmd_main_ready`
 *   - `post-ready-idle`: runs post-ready fallbacks only for snapshot sections
 *     that failed or were unavailable, and serves cached notification config to
 *     `MaviBridge` with zero duplicate IPCs
 *   - `on-demand`: deferred surfaces hydrated only on user interaction (e.g.
 *     Mavi pane timeline replay)
 *
 * Also owns and disposes the `installTransparencyPreference()` cleanup handle
 * so teardown never leaks window/event listeners.
 */
import { createListenerTracker } from "../dom/listenerTracker";
import { featureStore, type FeaturesView } from "../features/featureStore";
import { isTauri } from "../platform";
import {
  loadIdleMemoryMode,
  seedIdleMemoryMode,
} from "../runtime/idleShedderWiring";
import { loadHostPlatform, seedHostPlatform } from "../stores/platformStore";
import {
  loadSessionAlerts,
  seedSessionAlertSettings,
  type SessionAlertSettings,
} from "../stores/sessionAlertsStore";
import type { ToolConfigView } from "../tools/externalTools";
import { refreshToolConfig, seedToolConfig } from "../tools/onboardingStore";
import {
  installTransparencyPreference,
  type AccessibilityDisplay,
} from "../ui/transparencyPreference";
import { getNotificationSettings } from "../workbench/client";
import {
  runBootSequence,
  type BootStepDeps,
  type NativeShellHandlers,
} from "./bootSequence";
import { fetchBootSnapshot, type BootSnapshot } from "./bootSnapshot";

export type BootPhase = "pre-paint" | "ready-gate" | "post-ready-idle" | "on-demand";

export type BootSeededSection =
  | "features"
  | "toolConfig"
  | "hostPlatform"
  | "accessibilityDisplay"
  | "idleMemory"
  | "userConfig";

export interface BootCoordinatorDeps {
  fetchBootSnapshot?: () => Promise<BootSnapshot>;
  isTauri?: () => boolean;
  hydrateFeatures?: (view: FeaturesView) => void;
  recordFeaturesError?: (error: string) => void;
  loadFeaturesFallback?: () => Promise<unknown>;
  seedToolConfig?: (view: ToolConfigView) => void;
  refreshToolConfigFallback?: () => Promise<unknown>;
  seedHostPlatform?: (raw: unknown) => void;
  loadHostPlatformFallback?: () => Promise<unknown>;
  installTransparency?: (initialDisplay?: AccessibilityDisplay | null) => Promise<() => void>;
  seedIdleMemoryMode?: (mode: unknown) => void;
  loadIdleMemoryModeFallback?: () => Promise<unknown>;
  seedSessionAlertSettings?: (settings: SessionAlertSettings) => void;
  loadSessionAlertsFallback?: () => Promise<unknown>;
  loadNotificationSettingsFallback?: () => Promise<{ muted_repository_ids: string[] }>;
  onError?: (step: string, err: unknown) => void;
}

export interface BootCoordinator {
  readonly phase: BootPhase;
  readonly disposed: boolean;
  getSnapshot(): BootSnapshot | null;
  getMutedRepositoryIds(): string[];
  hasSeeded(section: BootSeededSection): boolean;
  track(cleanup: () => void): void;
  fetchSnapshot(): Promise<BootSnapshot>;
  applyBootSnapshot(snapshot: BootSnapshot): void;
  runReadyGate(
    deps: BootStepDeps,
    recentPaths: string[],
    handlers: NativeShellHandlers,
  ): Promise<void>;
  enterPostReadyIdle(): void;
  ensureNotificationConfig(): Promise<{ mutedRepositoryIds: string[] }>;
  enterOnDemand(): void;
  dispose(): void;
  resetForTests(): void;
}

export function createBootCoordinator(deps: BootCoordinatorDeps = {}): BootCoordinator {
  const fetchSnapshotFn = deps.fetchBootSnapshot ?? fetchBootSnapshot;
  const isTauriFn = deps.isTauri ?? isTauri;
  const hydrateFeatures = deps.hydrateFeatures ?? ((view) => featureStore.hydrate(view));
  const recordFeaturesError =
    deps.recordFeaturesError ?? ((error) => featureStore.recordError(error));
  const loadFeaturesFallback = deps.loadFeaturesFallback ?? (() => featureStore.load());
  const seedToolConfigFn = deps.seedToolConfig ?? seedToolConfig;
  const refreshToolConfigFallback = deps.refreshToolConfigFallback ?? refreshToolConfig;
  const seedHostPlatformFn = deps.seedHostPlatform ?? seedHostPlatform;
  const loadHostPlatformFallback = deps.loadHostPlatformFallback ?? loadHostPlatform;
  const installTransparencyFn =
    deps.installTransparency ??
    ((initialDisplay?: AccessibilityDisplay | null) =>
      installTransparencyPreference(undefined, { initialDisplay }));
  const seedIdleMemoryModeFn = deps.seedIdleMemoryMode ?? seedIdleMemoryMode;
  const loadIdleMemoryModeFallback = deps.loadIdleMemoryModeFallback ?? (() => loadIdleMemoryMode());
  const seedSessionAlertSettingsFn = deps.seedSessionAlertSettings ?? seedSessionAlertSettings;
  const loadSessionAlertsFallback = deps.loadSessionAlertsFallback ?? loadSessionAlerts;
  const loadNotificationSettingsFallback =
    deps.loadNotificationSettingsFallback ?? getNotificationSettings;
  const onError = deps.onError ?? (() => {});

  let phase: BootPhase = "pre-paint";
  let listeners = createListenerTracker();
  let snapshotPromise: Promise<BootSnapshot> | null = null;
  let snapshot: BootSnapshot | null = null;
  let mutedRepositoryIds: string[] = [];
  let transparencyInstalled = false;
  let postReadyFallbacksRun = false;
  const seeded = new Set<BootSeededSection>();

  function startTransparency(initialDisplay?: AccessibilityDisplay | null): void {
    if (transparencyInstalled || listeners.disposed) return;
    transparencyInstalled = true;
    void installTransparencyFn(initialDisplay).then(
      (stop) => listeners.track(stop),
      (err) => onError("boot:transparency", err),
    );
  }

  function applyBootSnapshot(next: BootSnapshot): void {
    if (snapshot === next) return;
    snapshot = next;

    if (next.features.ok && next.features.data) {
      hydrateFeatures(next.features.data);
      seeded.add("features");
    } else if (next.features.error) {
      recordFeaturesError(next.features.error);
    }

    if (next.toolConfig.ok && next.toolConfig.data) {
      seedToolConfigFn(next.toolConfig.data);
      seeded.add("toolConfig");
    }

    if (next.windowState.ok && next.windowState.data) {
      seedHostPlatformFn(next.windowState.data.hostPlatform);
      seeded.add("hostPlatform");

      startTransparency(next.windowState.data.accessibilityDisplay);
      seeded.add("accessibilityDisplay");

      seedIdleMemoryModeFn(next.windowState.data.idleMemory.mode);
      seeded.add("idleMemory");
    }

    if (next.userConfig.ok && next.userConfig.data) {
      seedSessionAlertSettingsFn(next.userConfig.data.sessionAlerts);
      mutedRepositoryIds = Array.isArray(next.userConfig.data.mutedRepositoryIds)
        ? [...next.userConfig.data.mutedRepositoryIds]
        : [];
      seeded.add("userConfig");
    }
  }

  function fetchSnapshot(): Promise<BootSnapshot> {
    if (phase === "pre-paint") phase = "ready-gate";
    if (!snapshotPromise) {
      snapshotPromise = fetchSnapshotFn().catch((err) => {
        snapshotPromise = null;
        throw err;
      });
    }
    return snapshotPromise;
  }

  async function runReadyGate(
    stepDeps: BootStepDeps,
    recentPaths: string[],
    handlers: NativeShellHandlers,
  ): Promise<void> {
    if (phase === "pre-paint") phase = "ready-gate";
    const useSnapshot = stepDeps.bootSnapshot ?? (isTauriFn() ? fetchSnapshot : undefined);
    await runBootSequence(
      {
        ...stepDeps,
        bootSnapshot: useSnapshot,
        applyBootSnapshot: (snap) => {
          applyBootSnapshot(snap);
          stepDeps.applyBootSnapshot?.(snap);
        },
        track: (unlisten) => {
          listeners.track(unlisten);
          stepDeps.track(unlisten);
        },
      },
      recentPaths,
      handlers,
    );
  }

  function enterPostReadyIdle(): void {
    if (listeners.disposed) return;
    if (phase === "pre-paint" || phase === "ready-gate") {
      phase = "post-ready-idle";
    }
    if (postReadyFallbacksRun) return;
    postReadyFallbacksRun = true;

    if (!seeded.has("accessibilityDisplay")) {
      startTransparency(null);
    }
    if (!seeded.has("hostPlatform")) {
      void loadHostPlatformFallback().catch((err) => onError("boot:host-platform", err));
    }
    if (!seeded.has("toolConfig")) {
      void refreshToolConfigFallback().catch((err) => onError("boot:tool-config", err));
    }
    if (!seeded.has("features")) {
      void loadFeaturesFallback().catch((err) => onError("boot:features", err));
    }
    if (!seeded.has("idleMemory")) {
      void loadIdleMemoryModeFallback().catch((err) => onError("boot:idle-memory", err));
    }
  }

  async function ensureNotificationConfig(): Promise<{ mutedRepositoryIds: string[] }> {
    if (seeded.has("userConfig")) {
      return { mutedRepositoryIds: [...mutedRepositoryIds] };
    }
    const [, notifSettings] = await Promise.all([
      loadSessionAlertsFallback().catch(() => undefined),
      loadNotificationSettingsFallback().catch(() => null),
    ]);
    if (notifSettings && Array.isArray(notifSettings.muted_repository_ids)) {
      mutedRepositoryIds = [...notifSettings.muted_repository_ids];
    }
    return { mutedRepositoryIds: [...mutedRepositoryIds] };
  }

  function enterOnDemand(): void {
    phase = "on-demand";
  }

  function dispose(): void {
    listeners.dispose();
  }

  function resetForTests(): void {
    listeners.dispose();
    listeners = createListenerTracker();
    phase = "pre-paint";
    snapshotPromise = null;
    snapshot = null;
    mutedRepositoryIds = [];
    transparencyInstalled = false;
    postReadyFallbacksRun = false;
    seeded.clear();
  }

  return {
    get phase() {
      return phase;
    },
    get disposed() {
      return listeners.disposed;
    },
    getSnapshot: () => snapshot,
    getMutedRepositoryIds: () => [...mutedRepositoryIds],
    hasSeeded: (section) => seeded.has(section),
    track: (cleanup) => listeners.track(cleanup),
    fetchSnapshot,
    applyBootSnapshot,
    runReadyGate,
    enterPostReadyIdle,
    ensureNotificationConfig,
    enterOnDemand,
    dispose,
    resetForTests,
  };
}

export const bootCoordinator: BootCoordinator = createBootCoordinator();
