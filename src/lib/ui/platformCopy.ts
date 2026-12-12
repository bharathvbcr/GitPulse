import type { HostOS } from "../platform";

/**
 * The one place platform-specific vocabulary is decided.
 *
 * Every string here was previously hard-coded to macOS inside a component and
 * shown on every host, so a Windows reader was told about the Dock, Finder, and
 * "this Mac". Centralising them means a new platform is one arm of one switch
 * rather than a grep across components — and it makes the wording testable
 * without rendering anything, which matters because these strings live behind
 * `$effect`-gated markup that a server render never reaches.
 */

/** The host's file manager, as its users call it. */
export function fileManagerName(os: HostOS): string {
  switch (os) {
    case "macos":
      return "Finder";
    case "windows":
      return "File Explorer";
    case "linux":
      return "your file manager";
    default:
      return "your file manager";
  }
}

/** Where a background status icon lives on this host. */
export function statusIconLocationName(os: HostOS): string {
  switch (os) {
    case "macos":
      return "menu bar";
    case "windows":
      return "notification area";
    case "linux":
      return "system tray";
    default:
      return "system tray";
  }
}

/**
 * Sentence-case title for the background status-icon setting.
 *
 * Kept beside the location name so the label and the sentences that mention it
 * can never drift into naming different things on the same screen.
 */
export function statusIconSettingLabel(os: HostOS): string {
  const location = statusIconLocationName(os);
  return `${location.charAt(0).toUpperCase()}${location.slice(1)} status icon`;
}

/** The host's own settings app, for "grant this permission over there" copy. */
export function systemSettingsName(os: HostOS): string {
  switch (os) {
    case "macos":
      return "System Settings";
    case "windows":
      return "Windows Settings";
    case "linux":
      return "your desktop settings";
    default:
      return "your system settings";
  }
}

/**
 * Why native desktop notifications are unavailable — keeping the reasons
 * distinct.
 *
 * Three different negatives were previously one message. They are not
 * interchangeable: a reader on a supported OS who has merely denied permission
 * must not be told their platform is unsupported, and a Windows reader must not
 * be sent to macOS Settings to fix something no amount of clicking will fix.
 *
 * `available` is the backend's runtime probe (did the notification centre
 * actually install), never a guess from the OS name.
 */
export function notificationUnavailableReason(
  os: HostOS,
  available: boolean,
  error: string | null,
): string | null {
  if (available) return null;
  if (os !== "macos") {
    return `Waylode does not deliver desktop notifications on ${osDisplayName(os)} yet. Activity still appears in the in-app inbox.`;
  }
  // On macOS the feature exists, so the probe failing is a real fault worth
  // surfacing verbatim rather than restating as "unsupported".
  return error
    ? `Desktop notifications are unavailable: ${error}`
    : "Desktop notifications couldn't start. Open the activity inbox, or refresh below.";
}

/**
 * Whether the desktop-notification controls may be shown at all.
 *
 * Split out of the component because everything it decides sits behind an
 * `$effect`, which a server render never runs — so left inline it was the one
 * part of the largest platform leak with no test at all.
 *
 * `native` is the backend's runtime probe and `null` until it answers. Outside
 * Tauri the browser preview keeps its controls, because there the panel is
 * editing saved settings rather than promising an OS banner.
 *
 * Every control in that panel shapes native delivery only — the eligibility
 * query behind `enabled`, `sound`, quiet hours and the mute lists feeds the
 * native queue, and the local-minute lookup quiet hours need errors off macOS.
 * So where delivery is impossible the controls are not merely mislabelled, they
 * are inert, and showing them promises an effect that cannot happen.
 */
export function desktopNotificationsSupported(
  isTauriHost: boolean,
  os: HostOS,
  native: { available: boolean } | null,
): boolean {
  if (!isTauriHost) return true;
  // A host with no implementation cannot deliver whatever a probe says, and this
  // is known before any probe runs — so the panel closes immediately rather than
  // showing controls for one frame and then taking them away.
  if (os === "windows" || os === "linux") return false;
  // macOS, or an OS that could not be named: only the probe can say, and a probe
  // that has not answered is not a finding. Reading `null` as "unsupported" was
  // wrong in both directions — it blinked the controls away on every open, and
  // when the probe failed outright it removed the reader's saved settings with
  // no explanation, because the unavailable reason is also blank while the
  // status is null. Hide only on a probe that ran and said no.
  return native === null ? true : native.available;
}

/** How to phrase a notification-permission prompt for this host. */
export function notificationPermissionHint(os: HostOS): string {
  return os === "macos"
    ? `Allow Waylode notifications in ${systemSettingsName(os)}, then try again.`
    : `Waylode does not deliver desktop notifications on ${osDisplayName(os)} yet.`;
}

/**
 * Why closed-app cleanup scheduling is unavailable.
 *
 * The backend reports one boolean for two causes — wrong platform, or a macOS
 * build that is not an installed app bundle. Telling a Windows reader to
 * install a macOS application bundle is the collapse this separates.
 */
export function closedAppSchedulingReason(os: HostOS, supported: boolean): string {
  if (supported) {
    return "Closed-app mode uses a per-user background job and the same saved limits.";
  }
  return os === "macos"
    ? "Closed-app mode is available from an installed macOS application bundle."
    : `Closed-app mode is only available on macOS, not on ${osDisplayName(os)}.`;
}

/** How this host starts an app at sign-in, for the launch-at-login note. */
export function launchAtLoginMechanism(os: HostOS): string {
  switch (os) {
    case "macos":
      return "a per-user LaunchAgent";
    case "windows":
      return "a per-user startup registry entry";
    case "linux":
      return "a per-user autostart entry";
    default:
      return "the host's own startup mechanism";
  }
}

/**
 * What the Liquid Glass window switch needs and what it does when that is not
 * there. The row is shown only where the build has the code (macOS); the
 * version requirement is a runtime fact, so this says it rather than hiding the
 * row, and the answer to a refused request names the same version.
 */
export function liquidGlassRequirement(os: HostOS): string {
  return os === "macos"
    ? "Needs macOS 26 or later; on an older version the window keeps its standard material."
    : `Not available on ${osDisplayName(os)}; the window keeps its standard material.`;
}

/**
 * What the watch-scope setting does on this host. The narrowing applies to the
 * macOS file-event stream only, so elsewhere this says the choice changes
 * nothing rather than describing a saving the host never gets.
 */
export function watchScopeDescription(os: HostOS): string {
  return os === "macos"
    ? "Narrow stops watching folders git ignores that hold build output or other worktrees, which cuts system file-event work during builds. Whole worktree watches everything, as before."
    : `This setting changes file watching on macOS only; on ${osDisplayName(os)} both choices watch the same folders.`;
}

/** The OS as a reader would name it. */
export function osDisplayName(os: HostOS): string {
  switch (os) {
    case "macos":
      return "macOS";
    case "windows":
      return "Windows";
    case "linux":
      return "Linux";
    default:
      return "this platform";
  }
}

/**
 * Rewrites a macOS modifier glyph for hosts that do not use it.
 *
 * The native menu binds `CmdOrCtrl`, which really is Command on macOS and
 * Control elsewhere, so the keys work on every host — only the printed
 * reference was wrong. An entry that already reads "Ctrl" is left alone: those
 * accelerators are literally `Ctrl` on every platform, so substituting would
 * introduce the error this removes.
 */
const GLYPH_WORDS: Readonly<Record<string, string>> = {
  "⌘": "Ctrl",
  "⇧": "Shift",
  "⌥": "Alt",
  "⌃": "Ctrl",
};

export function shortcutKeyLabel(key: string, os: HostOS): string {
  if (os === "macos") return key;
  const direct = GLYPH_WORDS[key];
  if (direct !== undefined) return direct;
  // Composite labels such as "⇧ ← / →" carry a glyph inside other text.
  let mapped = key;
  for (const [glyph, word] of Object.entries(GLYPH_WORDS)) {
    mapped = mapped.replaceAll(glyph, word);
  }
  return mapped;
}

/**
 * Rewrites macOS glyphs inside a compact shortcut string or a sentence.
 *
 * Distinct from `shortcutKeyLabel`, which labels one key for one `<kbd>` chip
 * and so wants a bare word. Here the glyph is a modifier bound to whatever
 * follows it — "⌘T", "⌃`", "⇧F3 for previous" — so the word needs a joining
 * "+": "Ctrl+T", "Ctrl+`", "Shift+F3 for previous".
 *
 * Two cases the previous ad-hoc substitution in the command palette got wrong,
 * and the reason this is one function rather than a `replaceAll` per caller:
 *
 *   - It covered only ⌘ and ⇧, so "⌃`" (toggle the terminal dock) reached
 *     Windows and Linux readers with a macOS glyph intact.
 *   - A glyph already followed by a separator produced a doubled one:
 *     "Ctrl+⇧+Tab" became "Ctrl+Shift++Tab". A "+" between two modifiers is a
 *     separator and is absorbed; a trailing "+" is the key itself ("⌘+" is Zoom
 *     In) and is kept.
 */
export function shortcutTextLabel(text: string, os: HostOS): string {
  if (os === "macos") return text;
  let mapped = text;
  for (const glyph of Object.keys(GLYPH_WORDS)) {
    // A separator "+" directly after a glyph, with something following it, is
    // absorbed so the substitution below does not double it.
    mapped = mapped.replaceAll(new RegExp(`${glyph}\\+(?=.)`, "g"), glyph);
  }
  for (const [glyph, word] of Object.entries(GLYPH_WORDS)) {
    mapped = mapped.replaceAll(glyph, `${word}+`);
  }
  return mapped;
}

/**
 * Picks between two chords that are genuinely different per platform.
 *
 * Distinct from `shortcutTextLabel`, which rewrites ONE chord's notation: the
 * terminal really is bound to ⌘F on macOS and Ctrl+Shift+F elsewhere, because
 * the plain Ctrl+F belongs to the shell. Printing both to everyone — which is
 * what these hints used to do — makes the reader work out which half is theirs,
 * and still shows a Mac glyph to someone who has no Command key.
 */
export function platformChord(macChord: string, otherChord: string, os: HostOS): string {
  return os === "macos" ? macChord : otherChord;
}

export function shortcutKeyLabels(keys: readonly string[], os: HostOS): string[] {
  return keys.map((key) => shortcutKeyLabel(key, os));
}

/** Folder access guidance is descriptive; it never claims an OS permission probe. */
export function repositoryAccessGuidance(os: HostOS): string {
  switch (os) {
    case "macos":
      return "macOS may ask for access when you open repositories in Desktop, Documents, or Downloads. If denied, review Waylode under System Settings → Privacy & Security → Files and Folders, then open the repository again.";
    case "windows":
      return "On Windows, choose a folder your account can read and write. If access is blocked, review its folder permissions and Windows Security protection, then try opening it again.";
    case "linux":
      return "On Linux, your account needs permission to read the repository and write Git data. Check folder ownership, permissions, and any application confinement if access is denied.";
    default:
      return "This host’s permission controls are unknown. If opening a folder fails, review your operating system’s folder-access controls. This tour does not verify access.";
  }
}

/**
 * Summary for the Privacy & Permissions section in Settings.
 * Centralized here so platform vocabulary stays inside `platformCopy.ts`.
 */
export const PRIVACY_PERMISSIONS_SUMMARY =
  "macOS privacy access, signing identity, trusted repositories, and what Waylode never requests.";

/** OS-aware summary for the Privacy & Permissions section in Settings. */
export function privacyPermissionsSummary(os: HostOS): string {
  if (os === "macos") return PRIVACY_PERMISSIONS_SUMMARY;
  return "Host executable environment, notification delivery, trusted repositories, and what Waylode never requests.";
}

/** Human-readable executable guidance for non-macOS hosts (no /Applications or TCC claims). */
export function hostExecutableGuidance(os: HostOS): string {
  switch (os) {
    case "windows":
      return "Running as a standard Windows desktop executable. File access follows your Windows user account permissions.";
    case "linux":
      return "Running as a standard Linux desktop executable. File access follows your user account permissions and any desktop confinement.";
    default:
      return "Running as a standard desktop executable. File access follows your operating system account permissions.";
  }
}

/** Advises the reader when macOS App Translocation is active. */
export function translocationWarningCopy(): string {
  return "Waylode is running under macOS App Translocation (likely opened directly from Downloads or a disk image). Move Waylode.app to /Applications and reopen it so macOS privacy grants and CLI links persist across launches.";
}

/** Human-readable guidance for where the app bundle sits. */
export function bundleLocationGuidance(inApplications: boolean, isBundled: boolean): string {
  if (!isBundled) {
    return "Running from a development or unbundled executable. macOS privacy permissions tie to the host terminal or development runner until packaged as Waylode.app.";
  }
  return inApplications
    ? "Installed in /Applications. macOS privacy approvals stay attached to this bundle location."
    : "Running outside /Applications. Move Waylode.app to /Applications so macOS privacy approvals and updates stay consistent.";
}

/**
 * Setup-wizard install tip about launching from a translocated disk image, or
 * null on hosts that have no such thing, so the wizard renders nothing there.
 */
export function bundleInstallTip(os: HostOS): string | null {
  return os === "macos"
    ? "macOS tip: run Waylode from /Applications rather than a translocated DMG so permissions and CLI links persist."
    : null;
}

/** Signing-kind summary and macOS TCC persistence guidance. */
export function signingGuidanceCopy(kind: "developer_id" | "apple_development" | "adhoc" | "unsigned" | "unknown"): {
  readonly label: string;
  readonly summary: string;
  readonly persistenceNote: string;
} {
  switch (kind) {
    case "developer_id":
      return {
        label: "Developer ID",
        summary: "Signed with a stable Apple Developer ID certificate.",
        persistenceNote: "macOS remembers privacy approvals across updates and restarts.",
      };
    case "apple_development":
      return {
        label: "Apple Development",
        summary: "Signed with an Apple Development certificate.",
        persistenceNote: "macOS remembers privacy approvals for this development signing identity.",
      };
    case "adhoc":
      return {
        label: "Ad-hoc",
        summary: "Signed locally without a Developer ID certificate.",
        persistenceNote: "macOS may ask again for privacy approvals after rebuilding or replacing the app.",
      };
    case "unsigned":
      return {
        label: "Unsigned",
        summary: "No code signature was detected on this executable.",
        persistenceNote: "macOS privacy approvals may not persist across builds or launches.",
      };
    default:
      return {
        label: "Unknown",
        summary: "The code-signing identity couldn't be determined.",
        persistenceNote: "Privacy approval persistence on macOS couldn't be verified.",
      };
  }
}

/** Explains the difference between OS folder access and Waylode Repository Trust. */
export function repoTrustBoundaryCopy(os: HostOS): string {
  if (os === "macos") {
    return "macOS Files and Folders controls whether the operating system lets Waylode read a directory such as Desktop, Documents, or Downloads. Waylode Repository Trust is separate: it controls whether Waylode runs a repository's own code (its Git hooks, scripts, installs, agents and terminals). A repository whose Git setup runs nothing opens for Git and read-only tools without asking.";
  }
  return "Operating system folder permissions control whether Waylode can read files on disk. Waylode Repository Trust is separate: it controls whether Waylode runs a repository's own code (its Git hooks, scripts, installs, agents and terminals). A repository whose Git setup runs nothing opens for Git and read-only tools without asking.";
}

/**
 * Keep Awake (Settings → Keep Awake) is built on macOS power management, so its
 * copy names macOS, the Keychain and a LaunchAgent. The section renders that copy
 * only on macOS; every other host sees `keepAwakeUnavailableNotice` alone.
 */
export const KEEP_AWAKE_SUMMARY =
  "Keep your Mac awake while agents run, including safely managing lid-closed power, thermal and audio state on macOS.";

/** OS-aware summary for the Keep Awake section in Settings. */
export function keepAwakeSummary(os: HostOS): string {
  switch (os) {
    case "macos":
      return KEEP_AWAKE_SUMMARY;
    case "windows":
      return "Keep your Windows PC awake while agents run using native SetThreadExecutionState power assertions.";
    case "linux":
      return "Keep your Linux session awake while agents run using native systemd-inhibit or Freedesktop ScreenSaver assertions.";
    default:
      return "Keep your host awake while agents run.";
  }
}

/** Compact host capability strip metadata for Keep Awake on Windows and Linux. */
export function keepAwakeCapabilityStrip(os: HostOS): {
  readonly adapter: string;
  readonly scope: string;
  readonly excludedNote: string;
} {
  switch (os) {
    case "windows":
      return {
        adapter: "Windows native adapter · SetThreadExecutionState",
        scope: "Open-lid sessions",
        excludedNote: "Lid-closed clamshell, CoreAudio, and Keychain controls are macOS-only.",
      };
    case "linux":
      return {
        adapter: "Linux native adapter · systemd-inhibit / D-Bus",
        scope: "Open-lid sessions",
        excludedNote: "Lid-closed clamshell, CoreAudio, and Keychain controls are macOS-only.",
      };
    case "macos":
      return {
        adapter: "macOS native adapter · IOKit & pmset",
        scope: "Open-lid & lid-closed sessions",
        excludedNote: "",
      };
    default:
      return {
        adapter: "Unsupported host",
        scope: "Unavailable",
        excludedNote: "Keep Awake is not available on this operating system.",
      };
  }
}

/** Short tier label for the Keep Awake session status card. */
export function keepAwakeTierLabel(os: HostOS, isLidClosedPmset: boolean): string {
  if (isLidClosedPmset) return "Tier: Lid-closed (pmset)";
  switch (os) {
    case "windows":
      return "Native adapter: SetThreadExecutionState (open-lid)";
    case "linux":
      return "Native adapter: systemd-inhibit / D-Bus (open-lid)";
    default:
      return "Tier: Unprivileged assertion (lid open / docked)";
  }
}

/** Shown in place of the Keep Awake controls on hosts without any Keep Awake adapter. */
export function keepAwakeUnavailableNotice(os?: HostOS): string {
  if (os === "unknown") {
    return "Keep Awake is not available on this operating system.";
  }
  return "Keep Awake is only available on macOS.";
}

/** Fixed Keep Awake sentences that name macOS furniture. */
export const KEEP_AWAKE_COPY = {
  lockScreenDescription:
    "Locks the macOS session immediately when the lid closes without an external display (opt-in).",
  lowPowerDescription:
    "Enables macOS battery Low Power Mode while the lid is closed (requires sudoers setup) and restores it when the lid opens.",
  hotspotPasswordMissing: "Enter a password to store in the macOS Keychain.",
  hotspotPasswordPlaceholder: "Stored in macOS Keychain (never shown)",
  hotspotPrivacyNote:
    "Passwords are stored directly in the macOS Keychain and never echoed back to the UI or written to disk config. Open networks are refused. macOS CoreWLAN requires opt-in Location Services permission to verify the active Wi-Fi SSID; no location coordinates are read or sent.",
} as const;

/** The confirmation body for relaunching a Chromium browser without occlusion throttling. */
export function keepAwakeRelaunchBrowserMessage(name: string, bundleId: string, pid: number): string {
  return `${name} (${bundleId}, PID ${pid}) was started without Chromium's occlusion-throttling override flags, so macOS will throttle background tabs when the lid is closed. Relaunching quits the browser and reopens it with --disable-backgrounding-occluded-windows and --disable-renderer-backgrounding while preserving your other flags.`;
}

/** State of the per-user LaunchAgent that restores power settings if Waylode exits mid-session. */
export function keepAwakeBackstopLabel(installed: boolean, current: boolean): string {
  if (!installed) return "LaunchAgent backstop not installed";
  return current ? "LaunchAgent backstop current" : "LaunchAgent backstop outdated";
}

/** Why built-in brightness was not restored after the lid opened. */
export function keepAwakeBrightnessRestoreRefused(display: boolean, keyboard: boolean): string {
  if (display && keyboard) {
    return "macOS refused to restore both built-in display and keyboard brightness via private framework gates; restore them from Control Center or System Settings.";
  }
  return display
    ? "macOS refused to restore built-in display brightness; adjust brightness in Control Center or System Settings."
    : "macOS refused to restore keyboard backlight brightness; adjust keyboard brightness in Control Center or System Settings.";
}

/** Copy when the OS permissions section is viewed on non-macOS hosts. */
export function nonMacPermissionsSummary(
  os: HostOS,
  desktopNotificationsAvailable = false,
): string {
  if (desktopNotificationsAvailable) {
    return `Live per-pane privacy probes apply to macOS. On ${osDisplayName(os)}, Waylode uses standard account file permissions and native desktop notifications without separate privacy toggles.`;
  }
  return `Live per-pane privacy probes apply to macOS. On ${osDisplayName(os)}, Waylode uses standard account file permissions and delivers alerts in the in-app inbox (native OS desktop notifications are not yet enabled on ${osDisplayName(os)}).`;
}

/** Fixed Agent ops hook-capture sentences that name macOS. */
export const AGENT_OP_HOOKS_COPY = {
  unavailableBadge: "Hook capture: macOS-only",
  unavailableTitle:
    "Automatic pre-write agent op-hook capture is currently macOS-only. Existing snapshots remain readable here.",
  unavailableEmptyHint:
    "Automatic pre-write agent op-hook capture is currently macOS-only. Any existing refs/gitpulse/ops snapshots in this repository will still appear here.",
} as const;
