// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Post-first-paint boot wiring, loaded dynamically from `App.svelte`
 * (matching `src/lib/mods/boot.ts`) so idle shedding, resource-budget
 * binding, release checks, GitHub alert polling, and window geometry
 * persistence stay out of the startup entry chunk.
 */
import { get } from "svelte/store";
import { diagnostics } from "../diagnostics/diagnostics";
import { openExternal } from "../desktop/openExternal";
import { installWindowStatePersistence } from "../desktop/windowState";
import { sectionDisabled } from "../features/clamp";
import { featureStore } from "../features/featureStore";
import { loadGithubAlerts, maybeNotifyGithubAlerts } from "../health/githubAlerts";
import { isTauri } from "../platform";
import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
import { warmFiles } from "../palette/files";
import { preparePalette } from "../palette/prepare";
import { trackRecentFiles } from "../palette/recentFiles";
import { readBackgroundDocument } from "../runtime/foreground";
import { startIdleShedder, stopIdleShedder } from "../runtime/idleShedderWiring";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { startResourceBudgets } from "../stores/resourceBudgetWiring";
import { toastStore } from "../stores/toastStore";
import { formatError } from "../ui/formatError";
import { carryBetaPreference } from "../updates/betaCarryOver";
import {
  checkForAppUpdate,
  createRecheckGate,
  describeUpdateCheck,
  maybeNotifyUpdate,
} from "../updates/updateCheck";
import {
  canUpdateInPlace,
  getUpdaterChannelStatus,
  onUpdaterStatusChanged,
  resolveActiveUpdateChannel,
  updaterChannelStatus,
  type UpdaterChannelStatus,
} from "../updates/updaterClient";
import { parsePopoutQuery } from "../windowing/popout";

export interface PostMountBootOptions {
  track: (dispose: () => void) => void;
  isDisposed: () => boolean;
  hasOpenModal: () => boolean;
  onFlushBeforeHibernate: () => void;
}

export function startPostMountBoot(options: PostMountBootOptions): void {
  const { track, isDisposed, hasOpenModal, onFlushBeforeHibernate } = options;
  if (isDisposed()) return;

  startResourceBudgets();

  startIdleShedder({
    skipInitialLoad: true,
    hasOpenModal,
    onFlushBeforeHibernate,
  });
  track(() => stopIdleShedder());

  // ⌘K answers at once: its code is loaded and the open repository's files are
  // indexed before it is pressed. A detached diff or terminal has no palette.
  if (typeof window === "undefined" || !parsePopoutQuery(window.location?.search ?? "")) {
    track(trackRecentFiles(repoStore));
    track(preparePalette(repoStore, {
      warm: warmFiles,
      loadPalette: () => import("../components/CommandPalette.svelte"),
      onScreen: () => !readBackgroundDocument(),
    }));
  }

  // Window geometry is remembered like everything else about a session.
  // Detached from runBootSequence: a slow monitor enumeration must not delay
  // the workspace restoring, and a refusal here is never fatal.
  // A popout keeps its own geometry, apart from the main window's.
  const popout = parsePopoutQuery(typeof window === "undefined" ? "" : (window.location?.search ?? ""));
  void installWindowStatePersistence(isTauri(), undefined, undefined, popout?.kind ?? "main").then(
    (dispose) => track(dispose),
    (error) => diagnostics.warn("boot:window-state", error),
  );

  // Settings kept in step through a folder, off until one is chosen. The main
  // window alone does it: a popout shares its settings and would race it.
  if (isTauri() && !popout) {
    void import("../settings/folderSyncLive").then(
      ({ startFolderSync }) => {
        if (!isDisposed()) track(startFolderSync());
      },
      (error) => diagnostics.warn("boot:folder-sync", error),
    );
  }

  // Opt-in GitHub security alert scan. Preference off means no request at all.
  // The scan belongs to Insights -> Health, so it also needs that section on
  // (Settings -> Features). Feature flags are seeded from `cmd_boot_snapshot`
  // (or loaded via fallback) by `BootCoordinator`.
  const githubScanWanted = () => {
    const features = get(featureStore);
    return (
      get(interfaceStore).autoScanGithubAlerts &&
      (features.loaded || features.error !== null) &&
      !sectionDisabled("insights", "health", features.disabled)
    );
  };
  let githubScanPath = "";
  const notifiedGithub = new Map<string, string>();
  const scanGithubAlerts = (path: string) => {
    void maybeNotifyGithubAlerts({
      repoPath: path,
      enabled: githubScanWanted(),
      load: loadGithubAlerts,
      notified: notifiedGithub,
      notify: (_snapshot, message) => {
        toastStore.warning(
          message,
          {
            label: "Open Health",
            onClick: () => repoStore.setActiveTab("insights", "health"),
          },
          12_000,
        );
      },
      onError: (message) => diagnostics.warn("github-alerts:check", message),
    });
  };
  track(
    repoStore.subscribe((state) => {
      const path = state.currentPath;
      if (!path || path === githubScanPath) return;
      githubScanPath = path;
      scanGithubAlerts(path);
    }),
  );
  let githubAlertsEnabled = githubScanWanted();
  const reconsiderGithubScan = () => {
    const enabled = githubScanWanted();
    const turnedOn = enabled && !githubAlertsEnabled;
    githubAlertsEnabled = enabled;
    if (!turnedOn) return;
    const path = get(repoStore).currentPath;
    if (path) scanGithubAlerts(path);
  };
  track(interfaceStore.subscribe(reconsiderGithubScan));
  track(featureStore.subscribe(reconsiderGithubScan));

  let prevCheckForUpdates = get(interfaceStore).checkForUpdates;
  let prevIncludeBetaUpdates = get(interfaceStore).includeBetaUpdates;
  /** Null when the channel was not read, or the old preference not yet carried to it. */
  const readChannelStatus = (): Promise<UpdaterChannelStatus | null> =>
    Promise.resolve(getUpdaterChannelStatus())
      .catch(() => null)
      .then((status) => (status ? carryBetaPreference(status) : null))
      .catch((error) => {
        diagnostics.warn("update:carry-beta", error);
        return null;
      });
  const syncChannelFromStatus = (
    status: UpdaterChannelStatus | null | undefined,
    silent = false,
  ) => {
    if (!status || isDisposed()) return;
    updaterChannelStatus.set(status);
    if (status.channel) {
      const isBeta = status.channel.endsWith("beta");
      if (get(interfaceStore).includeBetaUpdates !== isBeta) {
        if (silent) {
          prevIncludeBetaUpdates = isBeta;
        }
        interfaceStore.setIncludeBetaUpdates(isBeta);
      }
    }
  };

  // Opt-in release check. `maybeNotifyUpdate` makes no request at all while
  // the preference is off, so the default build never contacts the network
  // about itself.
  const runBackgroundUpdateCheck = (bypassThrottle = false) => {
    if (isDisposed()) return;
    const prefs = get(interfaceStore);
    const expectedChannel = resolveActiveUpdateChannel(
      get(updaterChannelStatus),
      prefs.includeBetaUpdates,
    );
    const stillValid = () => {
      if (isDisposed()) return false;
      const current = get(interfaceStore);
      const currentChannel = resolveActiveUpdateChannel(
        get(updaterChannelStatus),
        current.includeBetaUpdates,
      );
      return current.checkForUpdates && currentChannel === expectedChannel;
    };
    void maybeNotifyUpdate({
      prefs: {
        checkForUpdates: prefs.checkForUpdates,
        lastUpdateCheckAt: bypassThrottle ? 0 : prefs.lastUpdateCheckAt,
        dismissedUpdateVersion: prefs.dismissedUpdateVersion,
      },
      now: Date.now(),
      check: () => checkForAppUpdate(),
      markChecked: (at) => {
        if (stillValid()) interfaceStore.markUpdateChecked(at);
      },
      notify: (result) => {
        if (!stillValid()) return;
        void readChannelStatus()
          .then((channelStatus) => {
            syncChannelFromStatus(channelStatus, true);
            if (!stillValid()) return;
            if (canUpdateInPlace(channelStatus)) {
              toastStore.action(
                describeUpdateCheck(result).message,
                "Open Updates",
                () => {
                  const target = typeof window !== "undefined" ? window : globalThis;
                  target.dispatchEvent?.(
                    new CustomEvent("waylode:open-settings", { detail: { section: "updates" } }),
                  );
                },
                12000,
              );
              return;
            }
            toastStore.action(
              describeUpdateCheck(result).message,
              "View release",
              async () => {
                try {
                  await openExternal(result.releaseUrl);
                  if (!isDisposed()) {
                    interfaceStore.dismissUpdateVersion(result.latestVersion);
                  }
                } catch (err) {
                  diagnostics.warn("update:open", err);
                  toastStore.error(`Couldn't open release page. ${formatError(err)}`);
                  return false;
                }
              },
              12000,
            );
          });
      },
      onError: (message) => {
        if (!isDisposed()) diagnostics.warn("update:check", message);
      },
    });
  };

  void readChannelStatus()
    .then((channelStatus) => {
      if (isDisposed()) return;
      syncChannelFromStatus(channelStatus, true);
      runBackgroundUpdateCheck();
    });

  void onUpdaterStatusChanged((ev) => {
    if (isDisposed()) return;
    if (ev.phase === "staged" && ev.stagedVersion && ev.readyToRestart) {
      const stagedVersion = ev.stagedVersion;
      void readChannelStatus()
        .then((channelStatus) => {
          syncChannelFromStatus(channelStatus, true);
          // Elsewhere an update is never applied from here, so nothing is ready.
          if (isDisposed() || !canUpdateInPlace(channelStatus)) return;
          toastStore.action(
            `Waylode ${stagedVersion} is staged and ready to restart.`,
            "Open Updates",
            () => {
              window.dispatchEvent(
                new CustomEvent("waylode:open-settings", { detail: { section: "updates" } }),
              );
            },
            12000,
          );
        });
    }
  }).then((unlisten) => {
    if (isDisposed()) unlisten();
    else track(unlisten);
  });

  track(
    interfaceStore.subscribe((prefs) => {
      const turnedOn = prefs.checkForUpdates && !prevCheckForUpdates;
      const channelChanged =
        prefs.checkForUpdates && prefs.includeBetaUpdates !== prevIncludeBetaUpdates;
      prevCheckForUpdates = prefs.checkForUpdates;
      prevIncludeBetaUpdates = prefs.includeBetaUpdates;
      if (turnedOn || channelChanged) {
        runBackgroundUpdateCheck(channelChanged);
      }
    }),
  );

  const updateRecheckDue = createRecheckGate(Date.now);
  track(
    createAdaptiveTimer(() => {
      if (isDisposed() || !updateRecheckDue()) return;
      runBackgroundUpdateCheck();
    }, 60_000),
  );
}
