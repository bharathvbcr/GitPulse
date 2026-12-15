/**
 * Opt-in release check for Waylode itself.
 *
 * The comparison lives in Rust (`src-tauri/src/updates`), which owns the tag
 * listing and the version ordering; this module owns the *policy* around it:
 * when an automatic check is allowed to run, and how each outcome reads.
 *
 * Nothing here fires on its own. `shouldAutoCheck` is the single gate, and it
 * returns false unless the user has explicitly enabled the preference.
 */
import { get, writable } from "svelte/store";
import { APP_VERSION } from "../diagnostics/diagnostics";
import { invoke } from "../ipc/invoke";
import { interfaceStore } from "../stores/interfaceStore";
import { describeError } from "../ui/copy/describeFailure";

/** Upstream repository URL shared by update links and Help menu links. */
export const REPOSITORY_URL = "https://github.com/bharathvbcr/GitPulse";

/** Generic GitHub Releases page offered even when a check fails. */
export const RELEASES_URL = `${REPOSITORY_URL}/releases`;

/** Canonical release channel schema shared across Rust, CI, and UI. */
export type ReleaseChannel = "stable" | "labs";

/** Mirrors `crate::desktop::updater::UpdaterChannelStatus`. */
export interface UpdaterChannelStatus {
  current_version: string;
  channel: ReleaseChannel;
  config_path: string;
  ptyd_preserves_terminals: boolean;
  policy_locked: boolean;
  updates_disabled: boolean;
}

/** Mirrors `crate::desktop::updater::UpdaterCheckResponse`. */
export interface UpdaterCheckResponse {
  current_version: string;
  channel: ReleaseChannel;
  checked: boolean;
  update_available: boolean;
  latest_version?: string;
  notes?: string;
  notes_url?: string;
  critical: boolean;
  halted: boolean;
  rollout_deferred: boolean;
  install_method: string;
  in_app_supported: boolean;
  error?: string;
}

/** Mirrors `crate::desktop::updater::UpdaterInstallResponse`. */
export interface UpdaterInstallResponse {
  installed: boolean;
  status: string;
  target_version?: string;
  used_delta: boolean;
  ready_to_restart: boolean;
  defer_reasons: string[];
  terminals_preserved_by_ptyd: boolean;
  error?: string;
}

/** Mirrors `crate::desktop::updater::RollbackNotice`. */
export interface RollbackNotice {
  failed_version: string;
  restored_version: string;
  failed_launches: number;
  rolled_back_at_epoch_secs: number;
  reason: string;
}

/** Mirrors `crate::desktop::updater::UpdaterRollbackStatus`. */
export interface UpdaterRollbackStatus {
  last_healthy_version?: string;
  has_pending_update: boolean;
  pending_version?: string;
  skipped_versions: string[];
  last_rollback?: RollbackNotice;
}

export type UpdaterProgressPhase =
  | "idle"
  | "checking"
  | "available"
  | "downloading"
  | "staged_deferred"
  | "ready_to_restart"
  | "error";

export interface UpdaterProgressState {
  phase: UpdaterProgressPhase;
  targetVersion: string | null;
  usedDelta: boolean;
  deferReasons: string[];
  terminalsPreservedByPtyd: boolean;
  error: string | null;
}

/** Mirrors `crate::updates::UpdateCheck` (serde `camelCase`). */
export interface UpdateCheck {
  currentVersion: string;
  latestVersion: string;
  updateAvailable: boolean;
  releaseUrl: string;
  /** False means the check did not complete — the rest is unknown. */
  checked: boolean;
  error: string | null;
  channel: string;
  arch: string;
  installMethod: string;
  recommendedAsset: string | null;
  checksumsUrl: string | null;
}

/** How the check reads to a user. Never collapses "failed" into "current". */
export type UpdateStatusKind = "available" | "current" | "failed";

export interface UpdateStatus {
  kind: UpdateStatusKind;
  message: string;
}

export interface InstallGuidance {
  title: string;
  steps: string;
  warning?: string;
}

/** Minimum gap between two *automatic* checks. Manual checks ignore it. */
export const AUTO_CHECK_INTERVAL_MS = 24 * 60 * 60 * 1000;

/** How often a background tick may actually run the automatic update check. */
export const UPDATE_RECHECK_MS = 60 * 60 * 1000;

/**
 * A gate for a ticking timer whose cadence is shorter than the period wanted:
 * returns true (and restarts the period) only once `minMs` has passed since the
 * last pass, counted from creation. A failed check does not burn the 24 h
 * throttle in `shouldAutoCheck`, so without this an offline machine would
 * retry on every tick.
 */
export function createRecheckGate(now: () => number, minMs: number = UPDATE_RECHECK_MS): () => boolean {
  let last = now();
  return () => {
    const t = now();
    // A clock moved backwards is not evidence of recency: restart the period
    // from here rather than wait out the old one. (shouldAutoCheck differs: it
    // allows a check at once when the stored time is in the future.)
    if (t < last) last = t;
    if (t - last < minMs) return false;
    last = t;
    return true;
  };
}

const BETA_VERSION_RE = /^\d+\.\d+\.\d+-beta\.[1-9]\d*$/;

/** Whether `version` is a `-beta.N` prerelease string. */
export function isBetaVersion(version: string): boolean {
  return BETA_VERSION_RE.test(version.trim());
}

/**
 * Whether an automatic check may run now.
 *
 * Fails closed on opt-in: the preference must be on. A `lastCheckedAt` in the
 * future (clock moved backwards or restored profile from another clock) is not
 * evidence of recency and allows one check so the user is never locked out of
 * updates indefinitely (matching Rust `updates::evaluate_with_backoff_mode`).
 */
export function shouldAutoCheck(
  prefs: { checkForUpdates: boolean; lastUpdateCheckAt: number },
  now: number,
): boolean {
  if (!prefs.checkForUpdates) return false;
  const last = prefs.lastUpdateCheckAt;
  if (!Number.isFinite(last) || last <= 0) return true;
  if (last > now) return true;
  return now - last >= AUTO_CHECK_INTERVAL_MS;
}

/**
 * Whether this specific version has already been dismissed by the user.
 *
 * Scoped to the version string, so dismissing 1.2.3 stays quiet for 1.2.3 and
 * speaks up again for 1.3.0. An unchecked or unavailable result is never
 * "dismissed" — there is nothing to dismiss.
 */
export function isDismissed(result: UpdateCheck, dismissedVersion: string): boolean {
  if (!result.checked || !result.updateAvailable) return false;
  return dismissedVersion !== "" && dismissedVersion === result.latestVersion;
}

/** Renders one outcome as a status kind plus a human sentence. */
export function describeUpdateCheck(result: UpdateCheck): UpdateStatus {
  if (!result.checked) {
    const reason = result.error?.trim();
    return {
      kind: "failed",
      message: reason
        ? `Couldn't check for updates. ${reason}`
        : "Couldn't check for updates.",
    };
  }
  if (result.updateAvailable) {
    return {
      kind: "available",
      message: `Waylode ${result.latestVersion} is available (you have ${result.currentVersion}).`,
    };
  }
  if (
    result.channel === "stable" &&
    isBetaVersion(result.currentVersion) &&
    result.latestVersion === result.currentVersion
  ) {
    return {
      kind: "current",
      message: `Waylode ${result.currentVersion} is a beta build and no newer stable release is published yet. Enable Include beta releases to check for newer betas.`,
    };
  }
  if (result.latestVersion && result.latestVersion !== result.currentVersion) {
    const channelLabel = result.channel || "stable";
    return {
      kind: "current",
      message: `Waylode ${result.currentVersion} is ahead of the latest published ${channelLabel} release (${result.latestVersion}).`,
    };
  }
  return {
    kind: "current",
    message: `Waylode ${result.currentVersion} is the latest release.`,
  };
}

/**
 * Copyable SHA-256 verification command for the recommended installer asset,
 * tailored to the host OS, or null when no asset applies.
 */
export function formatChecksumsCommand(result: UpdateCheck, os: string): string | null {
  if (!result.checked || !result.updateAvailable || !result.recommendedAsset) return null;
  const asset = result.recommendedAsset;
  const manifest = `Waylode_${result.latestVersion}_SHA256SUMS.txt`;
  if (os === "macos") {
    return `grep "${asset}" "${manifest}" | shasum -a 256 -c -`;
  }
  if (os === "linux") {
    return `grep "${asset}" "${manifest}" | sha256sum -c -`;
  }
  if (os === "windows") {
    return `Get-FileHash ".\\${asset}" -Algorithm SHA256`;
  }
  return null;
}

/**
 * Install-method-aware upgrade instructions for an available release.
 * macOS `.app`, Linux `.AppImage`, and Windows installers support verified
 * in-app updates via the native Rust updater; `.deb` and `.rpm` installations
 * remain manual package-manager upgrades.
 */
export function describeInstallGuidance(result: UpdateCheck): InstallGuidance | null {
  if (!result.checked || !result.updateAvailable) return null;
  const asset = result.recommendedAsset;
  switch (result.installMethod) {
    case "macos_translocated":
      return {
        title: "Upgrade on macOS (app is translocated)",
        steps: asset
          ? `Download ${asset} from GitHub Releases, verify its SHA-256 checksum, then drag Waylode.app into /Applications and launch it from there.`
          : "Download the universal .dmg from GitHub Releases, verify its SHA-256 checksum, then drag Waylode.app into /Applications.",
        warning:
          "Waylode is currently running from a quarantined temporary path (App Translocation). Moving it into /Applications before upgrading prevents macOS from resetting permissions and login items.",
      };
    case "macos_app":
      return {
        title: "Automatic signed macOS update available",
        steps: asset
          ? `Install in-app to download, verify (Minisign + SHA-256), and atomically swap /Applications/Waylode.app with automatic rollback, or download ${asset} manually from GitHub Releases.`
          : "Install in-app to download, verify (Minisign + SHA-256), and atomically swap /Applications/Waylode.app with automatic rollback.",
        warning:
          "Unsigned / ad-hoc builds may require re-approving Gatekeeper or refreshing login LaunchAgents (`launchctl bootout` / re-toggling Launch at login in Settings) after replacing the bundle.",
      };
    case "linux_appimage":
      return {
        title: "Automatic signed Linux AppImage update available",
        steps: asset
          ? `Install in-app to verify and atomically replace your AppImage (preserving a .prev backup for rollback), or download ${asset} and run chmod +x "${asset}".`
          : "Install in-app to verify and atomically replace your AppImage (preserving a .prev backup for rollback), or download the matching .AppImage from GitHub Releases.",
      };
    case "linux_deb":
      return {
        title: "Upgrade Debian / Ubuntu package",
        steps: asset
          ? `Download ${asset}, verify its SHA-256 checksum, and run sudo apt install "./${asset}".`
          : "Download the matching .deb package from GitHub Releases, verify its SHA-256 checksum, and install it with sudo apt install.",
      };
    case "linux_rpm":
      if (asset) {
        return {
          title: "Upgrade RPM package",
          steps: `Download ${asset}, verify its SHA-256 checksum, and run sudo dnf upgrade "./${asset}".`,
        };
      }
      return {
        title: "RPM packages are stable-only",
        steps:
          "Labs pre-releases omit .rpm bundles because RPM forbids hyphens in version numbers. Use the Linux AppImage from GitHub Releases to test this build, or stay on stable for .rpm upgrades.",
      };
    case "windows_installer":
      return {
        title: "Automatic signed Windows update available",
        steps: asset
          ? `Install in-app to verify and run the signed Windows upgrade handoff (caching the previous installer for rollback), or download ${asset} to upgrade in place.`
          : "Install in-app to verify and run the signed Windows upgrade handoff, or download the Windows installer from GitHub Releases to upgrade in place.",
      };
    case "dev_build":
      return {
        title: "Update local source build",
        steps:
          "You are running a local development build. Pull the latest commits and rebuild (`git pull && bun run tauri build`), then run `bun run check:schema-parity`.",
      };
    default:
      return {
        title: "Manual upgrade",
        steps: asset
          ? `Download ${asset} from GitHub Releases and verify its SHA-256 checksum against the release manifest before installing.`
          : "Download the matching installer for your platform from GitHub Releases and verify its SHA-256 checksum against the release manifest.",
      };
  }
}

/**
 * Registered backend commands. Module-level literals so `scripts/check-ipc-contract.mjs`
 * statically verifies every IPC seam.
 */
const APP_UPDATE_COMMAND = "cmd_check_app_update";
const UPDATER_CHANNEL_STATUS_COMMAND = "cmd_updater_channel_status";
const UPDATER_SET_CHANNEL_COMMAND = "cmd_updater_set_channel";
const UPDATER_CHECK_COMMAND = "cmd_updater_check";
const UPDATER_INSTALL_COMMAND = "cmd_updater_install";
const UPDATER_ROLLBACK_STATUS_COMMAND = "cmd_updater_rollback_status";

export const updaterProgress = writable<UpdaterProgressState>({
  phase: "idle",
  targetVersion: null,
  usedDelta: false,
  deferReasons: [],
  terminalsPreservedByPtyd: true,
  error: null,
});

export const lastRollbackStatus = writable<UpdaterRollbackStatus | null>(null);

export async function getUpdaterChannelStatus(): Promise<UpdaterChannelStatus> {
  return invoke<UpdaterChannelStatus>(UPDATER_CHANNEL_STATUS_COMMAND);
}

export async function setUpdaterChannel(channel: ReleaseChannel): Promise<UpdaterChannelStatus> {
  return invoke<UpdaterChannelStatus>(UPDATER_SET_CHANNEL_COMMAND, { channel });
}

export async function checkNativeUpdater(channel?: ReleaseChannel): Promise<UpdaterCheckResponse> {
  updaterProgress.set({
    phase: "checking",
    targetVersion: null,
    usedDelta: false,
    deferReasons: [],
    terminalsPreservedByPtyd: true,
    error: null,
  });
  try {
    const res = await invoke<UpdaterCheckResponse>(UPDATER_CHECK_COMMAND, {
      channel: channel ?? null,
    });
    updaterProgress.set({
      phase: res.error ? "error" : res.update_available ? "available" : "idle",
      targetVersion: res.latest_version ?? null,
      usedDelta: false,
      deferReasons: [],
      terminalsPreservedByPtyd: true,
      error: res.error ?? null,
    });
    return res;
  } catch (error) {
    const msg = describeError(error, "updates");
    updaterProgress.set({
      phase: "error",
      targetVersion: null,
      usedDelta: false,
      deferReasons: [],
      terminalsPreservedByPtyd: true,
      error: msg,
    });
    throw error;
  }
}

export async function installNativeUpdate(
  options: { channel?: ReleaseChannel; force?: boolean } = {},
): Promise<UpdaterInstallResponse> {
  updaterProgress.update((prev) => ({
    ...prev,
    phase: "downloading",
    error: null,
  }));
  try {
    const res = await invoke<UpdaterInstallResponse>(UPDATER_INSTALL_COMMAND, {
      channel: options.channel ?? null,
      force: options.force === true,
    });
    const phase: UpdaterProgressPhase = res.error
      ? "error"
      : res.ready_to_restart
        ? "ready_to_restart"
        : res.defer_reasons.length > 0
          ? "staged_deferred"
          : "idle";
    updaterProgress.set({
      phase,
      targetVersion: res.target_version ?? null,
      usedDelta: res.used_delta,
      deferReasons: res.defer_reasons,
      terminalsPreservedByPtyd: res.terminals_preserved_by_ptyd,
      error: res.error ?? null,
    });
    return res;
  } catch (error) {
    const msg = describeError(error, "updates");
    updaterProgress.update((prev) => ({
      ...prev,
      phase: "error",
      error: msg,
    }));
    throw error;
  }
}

export async function getUpdaterRollbackStatus(): Promise<UpdaterRollbackStatus> {
  const status = await invoke<UpdaterRollbackStatus>(UPDATER_ROLLBACK_STATUS_COMMAND);
  lastRollbackStatus.set(status);
  return status;
}

/** The command's arguments: which releases the check may announce. */
export interface UpdateCheckArgs {
  /** Mirrors the "Include beta releases" preference; false means stable only. */
  includeBetas: boolean;
  /** True for user-initiated "Check now" / menu actions (bypasses 24h cache). */
  manual?: boolean;
}

/** Injectable IPC seam, so tests never touch the real bridge. */
export type UpdateInvoker = (command: string, args: UpdateCheckArgs) => Promise<UpdateCheck>;

export interface CheckForUpdateOptions {
  invokeFn?: UpdateInvoker;
  manual?: boolean;
}

const defaultInvoker: UpdateInvoker = (_command, args) =>
  invoke<UpdateCheck>(APP_UPDATE_COMMAND, {
    includeBetas: args.includeBetas,
    manual: args.manual === true,
  });

/**
 * Runs one check.
 *
 * The backend command is infallible, but the IPC bridge itself is not (the
 * webview can tear down mid-call). A rejected invoke becomes an unchecked
 * result rather than a thrown error, so no caller can accidentally render a
 * transport failure as "up to date".
 */
export const updateCheckInFlight = writable(false);

/** Most recent update check result (background, menu, or manual). */
export const lastUpdateCheck = writable<UpdateCheck | null>(null);

/** Coalesced in-flight checks keyed by `${channel}:${manual}` so channel toggles
 * and manual checks never receive a stale response from a different mode. */
const inFlightChecks = new Map<string, Promise<UpdateCheck>>();

/** Monotonic sequence guarding `lastUpdateCheck` against out-of-order resolves. */
let checkSequence = 0;
let lastCommittedSeq = 0;

export function resetUpdateCheckStateForTests(): void {
  inFlightChecks.clear();
  checkSequence = 0;
  lastCommittedSeq = 0;
  updateCheckInFlight.set(false);
  lastUpdateCheck.set(null);
  updaterProgress.set({
    phase: "idle",
    targetVersion: null,
    usedDelta: false,
    deferReasons: [],
    terminalsPreservedByPtyd: true,
    error: null,
  });
  lastRollbackStatus.set(null);
}

export function checkForAppUpdate(
  optionsOrInvoke: UpdateInvoker | CheckForUpdateOptions = defaultInvoker,
): Promise<UpdateCheck> {
  const invokeFn =
    typeof optionsOrInvoke === "function"
      ? optionsOrInvoke
      : (optionsOrInvoke.invokeFn ?? defaultInvoker);
  const manual =
    typeof optionsOrInvoke === "function" ? false : optionsOrInvoke.manual === true;
  const includeBetas = get(interfaceStore).includeBetaUpdates === true;

  // Custom invokers in unit tests bypass the shared default coalescing map
  // unless they want to test coalescing explicitly via the default bridge.
  if (invokeFn !== defaultInvoker) {
    return performUpdateCheck(invokeFn, includeBetas, manual);
  }

  const key = `${includeBetas ? "labs" : "stable"}:${manual ? "manual" : "auto"}`;
  const existing = inFlightChecks.get(key);
  if (existing) return existing;

  const promise = performUpdateCheck(invokeFn, includeBetas, manual).finally(() => {
    inFlightChecks.delete(key);
    updateCheckInFlight.set(inFlightChecks.size > 0);
  });
  inFlightChecks.set(key, promise);
  updateCheckInFlight.set(true);
  return promise;
}

async function performUpdateCheck(
  invokeFn: UpdateInvoker,
  includeBetas: boolean,
  manual: boolean,
): Promise<UpdateCheck> {
  const seq = ++checkSequence;
  const expectedChannel: ReleaseChannel = includeBetas ? "labs" : "stable";
  const commitResult = (outcome: UpdateCheck) => {
    const activeChannel: ReleaseChannel = get(interfaceStore).includeBetaUpdates === true ? "labs" : "stable";
    if (seq > lastCommittedSeq && activeChannel === expectedChannel) {
      lastCommittedSeq = seq;
      lastUpdateCheck.set(outcome);
    }
  };
  const args: UpdateCheckArgs = { includeBetas, manual };
  try {
    const result = await invokeFn(APP_UPDATE_COMMAND, args);
    commitResult(result);
    return result;
  } catch (error) {
    const failed: UpdateCheck = {
      currentVersion: APP_VERSION,
      latestVersion: "",
      updateAvailable: false,
      releaseUrl: RELEASES_URL,
      checked: false,
      error: describeError(error, "updates"),
      channel: expectedChannel,
      arch: "",
      installMethod: "unknown",
      recommendedAsset: null,
      checksumsUrl: null,
    };
    commitResult(failed);
    return failed;
  }
}

/** Everything the background check needs, injected so it is testable. */
export interface UpdateNotifyDeps {
  prefs: {
    checkForUpdates: boolean;
    lastUpdateCheckAt: number;
    dismissedUpdateVersion: string;
  };
  now: number;
  check: () => Promise<UpdateCheck>;
  /** Records a *completed* check, restarting the throttle. */
  markChecked: (at: number) => void;
  /** Surfaces an available, undismissed release to the user. */
  notify: (result: UpdateCheck) => void;
  /** Where a failed background check goes — diagnostics, not the user. */
  onError: (message: string) => void;
}

/** What one background pass did, for tests and diagnostics. */
export type UpdateNotifyOutcome = "skipped" | "current" | "notified" | "failed";

/**
 * The whole automatic path, in one testable function.
 *
 * Contract, in order:
 *   1. `shouldAutoCheck` gates everything — opted out means no network call.
 *   2. Only a *completed* check restarts the 24h throttle, so a flaky network
 *      retries on the next launch instead of going quiet for a day.
 *   3. A failed check is reported to diagnostics, never to the user: nobody
 *      opted into a toast about a background request they did not make.
 *   4. A dismissed version stays silent, but only that exact version.
 */
export async function maybeNotifyUpdate(
  deps: UpdateNotifyDeps,
): Promise<UpdateNotifyOutcome> {
  if (!shouldAutoCheck(deps.prefs, deps.now)) return "skipped";

  const result = await deps.check();
  if (!result.checked) {
    deps.onError(describeUpdateCheck(result).message);
    return "failed";
  }
  deps.markChecked(deps.now);
  if (!result.updateAvailable) return "current";
  if (isDismissed(result, deps.prefs.dismissedUpdateVersion)) return "current";
  deps.notify(result);
  return "notified";
}
