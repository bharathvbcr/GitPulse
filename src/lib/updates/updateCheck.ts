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
  /** True when the current bundle type supports signed in-app updates via tauri-plugin-updater. */
  canInstallInApp: boolean;
}

/** Mirrors `crate::updates::AppUpdateInstallOutcome` (serde `camelCase`). */
export interface AppUpdateInstallOutcome {
  installed: boolean;
  version: string;
  channel: string;
  installMethod: string;
  restartRequired: boolean;
}

/** Install methods supported by `tauri-plugin-updater` for signed in-app updates. */
export const UPDATER_SUPPORTED_INSTALL_METHODS = [
  "macos_app",
  "linux_appimage",
  "windows_installer",
] as const;

export function supportsInAppUpdater(installMethod: string): boolean {
  return (UPDATER_SUPPORTED_INSTALL_METHODS as readonly string[]).includes(installMethod);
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
    return `$expected = (Select-String -Path ".\\${manifest}" -Pattern "${asset}$").Line.Split()[0]; $actual = (Get-FileHash ".\\${asset}" -Algorithm SHA256).Hash; if ($actual -ieq $expected) { "OK" } else { throw "Checksum mismatch: $actual != $expected" }`;
  }
  return null;
}

/**
 * Install-method-aware upgrade instructions for an available release.
 * Supported desktop bundles offer signed in-app installation with manual
 * fallback steps; package-managed installs stay on manual package manager commands.
 */
export function describeInstallGuidance(result: UpdateCheck): InstallGuidance | null {
  if (!result.checked || !result.updateAvailable) return null;
  const asset = result.recommendedAsset;
  const inAppNote = result.canInstallInApp
    ? "Use Download & install update above to apply the signed update in-app, or "
    : "";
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
        title: "Upgrade macOS app bundle",
        steps: asset
          ? `${inAppNote}download ${asset} from GitHub Releases, verify its SHA-256 checksum, quit Waylode, and replace /Applications/Waylode.app.`
          : `${inAppNote}download the universal .dmg from GitHub Releases, quit Waylode, and replace /Applications/Waylode.app.`,
        warning:
          "Unsigned / ad-hoc builds may require re-approving Gatekeeper or refreshing login LaunchAgents (`launchctl bootout` / re-toggling Launch at login in Settings) after replacing the bundle.",
      };
    case "linux_appimage":
      return {
        title: "Upgrade Linux AppImage",
        steps: asset
          ? `${inAppNote}download ${asset}, verify its SHA-256 checksum, run chmod +x "${asset}", and replace your existing AppImage.`
          : `${inAppNote}download the matching .AppImage from GitHub Releases, verify its SHA-256 checksum, mark it executable, and replace your existing AppImage.`,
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
          "Beta releases omit .rpm bundles because RPM forbids hyphens in version numbers. Use the Linux AppImage from GitHub Releases to test this beta, or stay on stable for .rpm upgrades.",
      };
    case "windows_installer":
      return {
        title: "Upgrade on Windows",
        steps: asset
          ? `${inAppNote}download ${asset} (or the matching .msi) from GitHub Releases, verify its SHA-256 checksum, and run the installer to upgrade in place.`
          : `${inAppNote}download the Windows installer from GitHub Releases, verify its SHA-256 checksum, and run it to upgrade in place.`,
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
 * The registered backend command. A module-level literal, not an inline
 * argument: `scripts/check-ipc-contract.mjs` resolves the name statically to
 * prove this seam is registered, and a name it cannot resolve fails the
 * contract check rather than passing unverified.
 */
const APP_UPDATE_COMMAND = "cmd_check_app_update";
const APP_UPDATE_INSTALL_COMMAND = "cmd_install_app_update";

export type UpdateInstallInvoker = (
  command: string,
  args: { includeBetas: boolean },
) => Promise<AppUpdateInstallOutcome>;

const defaultInstallInvoker: UpdateInstallInvoker = (_command, args) =>
  invoke<AppUpdateInstallOutcome>(APP_UPDATE_INSTALL_COMMAND, {
    includeBetas: args.includeBetas,
  });

/**
 * Downloads, verifies the minisign signature, and installs a signed update via
 * `tauri-plugin-updater` for supported desktop bundle types.
 */
export function installAppUpdate(
  invokeFn: UpdateInstallInvoker = defaultInstallInvoker,
): Promise<AppUpdateInstallOutcome> {
  const includeBetas = get(interfaceStore).includeBetaUpdates === true;
  return invokeFn(APP_UPDATE_INSTALL_COMMAND, { includeBetas });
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

  const key = `${includeBetas ? "beta" : "stable"}:${manual ? "manual" : "auto"}`;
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
  const expectedChannel = includeBetas ? "beta" : "stable";
  const commitResult = (outcome: UpdateCheck) => {
    const activeChannel = get(interfaceStore).includeBetaUpdates === true ? "beta" : "stable";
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
      canInstallInApp: false,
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
