import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { hostPlatformNow } from "../stores/platformStore";
import { bundleLocationGuidance, signingGuidanceCopy } from "../ui/platformCopy";

/** Code-signing identity classification reported by the desktop bundle inspector. */
export type SigningKind =
  | "developer_id"
  | "apple_development"
  | "adhoc"
  | "unsigned"
  | "unknown";

/** Observed state of an OS permission or background capability. */
export type PermissionStatus =
  | "granted"
  | "provisional"
  | "on_demand"
  | "not_determined"
  | "not_granted"
  | "denied"
  | "active"
  | "stale"
  | "off"
  | "unavailable"
  | "unknown";

/** Destination pane identifiers understood by `cmd_open_system_settings_pane`. */
export type SystemSettingsPane =
  | "privacy"
  | "files_and_folders"
  | "full_disk_access"
  | "automation"
  | "notifications"
  | "login_items";

/** Stable identifiers for each permission row in the OS permissions card. */
export type SystemPermissionId =
  | "files_and_folders"
  | "notifications"
  | "full_disk_access"
  | "automation"
  | "login_items";

/** Bundle placement, translocation, and signing identity facts from Rust. */
export interface AppBundleTrustInfo {
  readonly is_bundled: boolean;
  readonly bundle_id: string | null;
  readonly executable_path: string;
  readonly in_applications: boolean;
  readonly translocated: boolean;
  readonly signing_kind: SigningKind;
  readonly signing_detail: string;
}

/** One OS permission or background entry in `SystemPermissionsSnapshot`. */
export interface SystemPermissionEntry {
  readonly id: string;
  readonly title: string;
  readonly required: boolean;
  readonly status: PermissionStatus;
  readonly summary: string;
  readonly why_needed: string;
  readonly settings_path: string | null;
  readonly settings_pane: SystemSettingsPane | null;
  readonly can_request_in_app: boolean;
  readonly requires_relaunch: boolean;
  readonly detail: string | null;
}

/** A sensitive capability that Waylode explicitly never requests. */
export interface NeverRequestedPermission {
  readonly id: string;
  readonly label: string;
  readonly reason: string;
}

/** Declarative readiness status for a single row in the Step 7 Host Capabilities checklist. */
export type CapabilityStatus = "ready" | "action_needed" | "optional";

/** One platform-applicable capability check returned by the unified host capability service. */
export interface HostCapabilityCheck {
  readonly id: string;
  readonly title: string;
  readonly status: CapabilityStatus;
  readonly summary: string;
  readonly code_snippet: string | null;
  readonly action_id: string | null;
  readonly action_label: string | null;
  readonly detail: string | null;
}

/** Full privacy and permissions snapshot returned by `cmd_system_permissions_status`. */
export interface SystemPermissionsSnapshot {
  readonly schema_version: number;
  readonly os: string;
  readonly os_label: string;
  readonly capabilities: HostCapabilityCheck[];
  readonly bundle: AppBundleTrustInfo;
  readonly permissions: SystemPermissionEntry[];
  readonly never_requested: NeverRequestedPermission[];
}

/** A repository trust grant recorded by Waylode. */
export interface TrustedRepositoryEntry {
  readonly path: string;
  readonly identity: string;
  readonly scope: "checkout" | "repository";
  readonly exists: boolean | null;
  readonly protected_folder: "Desktop" | "Documents" | "Downloads" | null;
}

export type PermissionsInvoke = <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

export type BadgeTone = "ok" | "warn" | "danger" | "info" | "muted";

export interface PermissionBadge {
  readonly label: string;
  readonly tone: BadgeTone;
}

export interface SigningGuidance {
  readonly label: string;
  readonly tone: BadgeTone;
  readonly summary: string;
  readonly persistenceNote: string;
  readonly locationNote: string;
}

/** Baseline Apple Privacy Nutrition Label items when running outside Tauri. */
export const DEFAULT_NEVER_REQUESTED_PERMISSIONS: readonly NeverRequestedPermission[] = [
  {
    id: "camera",
    label: "Camera",
    reason: "Waylode never captures video or photos.",
  },
  {
    id: "microphone",
    label: "Microphone",
    reason: "Waylode never listens to or records audio.",
  },
  {
    id: "screen_recording",
    label: "Screen Recording",
    reason: "Waylode never captures your screen or other windows.",
  },
  {
    id: "accessibility",
    label: "Accessibility / Input Monitoring",
    reason: "Waylode never injects keystrokes, reads other apps, or logs global input.",
  },
  {
    id: "personal_data",
    label: "Contacts / Calendar / Photos",
    reason: "Waylode never reads personal address books, calendars, or photo libraries.",
  },
  {
    id: "telemetry",
    label: "Remote Telemetry & Analytics",
    reason: "Waylode sends no usage analytics, crash pings, or repository data to remote servers.",
  },
];

function browserPreviewCapabilities(os: string): HostCapabilityCheck[] {
  if (os === "windows") {
    return [
      {
        id: "inert_admission",
        title: "Inert repository admission",
        status: "ready",
        summary: "NTFS owner SID and DACL verification is active for repository trust checks.",
        code_snippet: null,
        action_id: null,
        action_label: null,
        detail: null,
      },
      {
        id: "agent_cli_path",
        title: "Agent CLI PATH",
        status: "action_needed",
        summary: "Not on user PATH yet.",
        code_snippet: "%LOCALAPPDATA%\\Waylode\\bin",
        action_id: "add_to_user_path",
        action_label: "Add to user PATH",
        detail: "Opt-in and reversible via HKCU\\Environment without administrator privileges.",
      },
      {
        id: "credential_store",
        title: "Windows Credential Manager",
        status: "ready",
        summary: "GitHub tokens are read non-interactively via Win32 CredReadW.",
        code_snippet: null,
        action_id: null,
        action_label: null,
        detail: null,
      },
      {
        id: "notifications",
        title: "Desktop notifications",
        status: "optional",
        summary: "Managed in Windows Settings → System → Notifications.",
        code_snippet: null,
        action_id: "open_system_settings:notifications",
        action_label: "Open Windows Settings",
        detail: null,
      },
    ];
  }
  if (os === "linux") {
    return [
      {
        id: "inert_admission",
        title: "Inert repository admission",
        status: "ready",
        summary: "POSIX ownership and non-world-writable checks are active for repository admission.",
        code_snippet: null,
        action_id: null,
        action_label: null,
        detail: null,
      },
      {
        id: "agent_cli_path",
        title: "Agent CLI PATH",
        status: "action_needed",
        summary: "Not on user PATH yet.",
        code_snippet: "~/.local/bin",
        action_id: "install_cli_links",
        action_label: "Install CLI links",
        detail: null,
      },
      {
        id: "credential_store",
        title: "Secret Service (libsecret)",
        status: "ready",
        summary: "GitHub tokens are read non-interactively via secret-tool when unlocked.",
        code_snippet: null,
        action_id: null,
        action_label: null,
        detail: null,
      },
      {
        id: "notifications",
        title: "Desktop notifications",
        status: "optional",
        summary: "Browser preview — org.freedesktop.Notifications status is probed inside the desktop app.",
        code_snippet: null,
        action_id: "open_system_settings:notifications",
        action_label: "Open Notification Settings",
        detail: null,
      },
    ];
  }
  return [
    {
      id: "inert_admission",
      title: "Inert repository admission",
      status: "ready",
      summary: "POSIX ownership and non-world-writable checks are active for repository admission.",
      code_snippet: null,
      action_id: null,
      action_label: null,
      detail: null,
    },
    {
      id: "agent_cli_path",
      title: "Agent CLI PATH",
      status: "action_needed",
      summary: "Install or verify CLI links in your user bin directory.",
      code_snippet: "~/.local/bin",
      action_id: "install_cli_links",
      action_label: "Install CLI links",
      detail: null,
    },
    {
      id: "credential_store",
      title: "macOS Keychain",
      status: "ready",
      summary: "GitHub tokens are read non-interactively from the unlocked login keychain.",
      code_snippet: null,
      action_id: null,
      action_label: null,
      detail: null,
    },
    {
      id: "notifications",
      title: "Desktop notifications",
      status: "optional",
      summary: "Browser preview — desktop alert status is read inside the Waylode desktop app.",
      code_snippet: null,
      action_id: "open_system_settings:notifications",
      action_label: "Open System Settings",
      detail: null,
    },
  ];
}

function browserPreviewPermissionsSnapshot(): SystemPermissionsSnapshot {
  const host = hostPlatformNow();
  const osLabel = host.os === "windows" ? "Windows" : host.os === "linux" ? "Linux" : "macOS";
  return {
    schema_version: 1,
    os: host.os,
    os_label: osLabel,
    capabilities: browserPreviewCapabilities(host.os),
    bundle: {
      is_bundled: false,
      bundle_id: null,
      executable_path: "Browser preview",
      in_applications: false,
      translocated: false,
      signing_kind: "unknown",
      signing_detail: "Running in a browser preview outside the Waylode desktop bundle.",
    },
    permissions: [
      {
        id: "files_and_folders",
        title: "Files and Folders",
        required: true,
        status: "on_demand",
        summary: "Browser preview — folder grants are inspected inside the Waylode desktop app.",
        why_needed: "Needed only when you open a repository inside Desktop, Documents, or Downloads.",
        settings_path: "Privacy & Security → Files and Folders",
        settings_pane: "files_and_folders",
        can_request_in_app: false,
        requires_relaunch: false,
        detail: null,
      },
      {
        id: "notifications",
        title: "Notifications",
        required: false,
        status: "not_determined",
        summary: "Browser preview — desktop alert status is read inside the Waylode desktop app.",
        why_needed: "Used only for optional banners when a background agent or task needs your attention.",
        settings_path: "Notifications → Waylode",
        settings_pane: "notifications",
        can_request_in_app: false,
        requires_relaunch: false,
        detail: null,
      },
      {
        id: "full_disk_access",
        title: "Full Disk Access",
        required: false,
        status: "not_granted",
        summary: "Optional and not required for normal repository workflows.",
        why_needed: "Only helpful if your repositories or Git worktrees live inside protected system directories.",
        settings_path: "Privacy & Security → Full Disk Access",
        settings_pane: "full_disk_access",
        can_request_in_app: false,
        requires_relaunch: true,
        detail: "Toggling Full Disk Access in System Settings requires relaunching Waylode.",
      },
      {
        id: "automation",
        title: "Automation",
        required: false,
        status: "on_demand",
        summary: "Browser preview — requested by the system only if external scripts or agents send Apple Events to Waylode.",
        why_needed: "Applies only if external scripts or agents send Apple Events (for example, via osascript) to Waylode; normal Git and agent workflows do not use Apple Events.",
        settings_path: "Privacy & Security → Automation",
        settings_pane: "automation",
        can_request_in_app: false,
        requires_relaunch: false,
        detail: null,
      },
      {
        id: "login_items",
        title: "Login Items",
        required: false,
        status: "off",
        summary: "Controlled by the Open at login switch in Settings → Layout.",
        why_needed: "Allows Waylode to start automatically when you sign in if you enable Open at login.",
        settings_path: "General → Login Items",
        settings_pane: "login_items",
        can_request_in_app: false,
        requires_relaunch: false,
        detail: null,
      },
    ],
    never_requested: [...DEFAULT_NEVER_REQUESTED_PERMISSIONS],
  };
}

/** Reads the live OS permissions and bundle trust snapshot from the backend. */
export async function readSystemPermissions(
  invokeFn: PermissionsInvoke = invoke,
): Promise<SystemPermissionsSnapshot> {
  if (invokeFn === invoke && !isTauri()) {
    return browserPreviewPermissionsSnapshot();
  }
  return invokeFn<SystemPermissionsSnapshot>("cmd_system_permissions_status");
}

/** Opens the requested OS Settings pane via the desktop backend. */
export async function openSystemSettingsPane(
  pane: SystemSettingsPane,
  invokeFn: PermissionsInvoke = invoke,
): Promise<void> {
  if (invokeFn === invoke && !isTauri()) {
    throw new Error("System Settings panes can only be opened from the Waylode desktop app.");
  }
  await invokeFn<void>("cmd_open_system_settings_pane", { pane });
}

/** Runs an inline remediation action from a `HostCapabilityCheck` row and returns the refreshed snapshot. */
export async function runHostCapabilityAction(
  actionId: string,
  invokeFn: PermissionsInvoke = invoke,
): Promise<SystemPermissionsSnapshot> {
  if (invokeFn === invoke && !isTauri()) {
    throw new Error("Host capability actions can only be run from the Waylode desktop app.");
  }
  return invokeFn<SystemPermissionsSnapshot>("cmd_run_host_capability_action", { actionId });
}

/** Maps a declarative `CapabilityStatus` value to a display label and semantic tone. */
export function capabilityBadge(status: CapabilityStatus): PermissionBadge {
  switch (status) {
    case "ready":
      return { label: "Ready", tone: "ok" };
    case "action_needed":
      return { label: "Action needed", tone: "warn" };
    case "optional":
    default:
      return { label: "Optional", tone: "muted" };
  }
}

/** Lists repositories the user has explicitly trusted in Waylode. */
export async function listTrustedRepositories(
  invokeFn: PermissionsInvoke = invoke,
): Promise<TrustedRepositoryEntry[]> {
  if (invokeFn === invoke && !isTauri()) {
    return [];
  }
  return invokeFn<TrustedRepositoryEntry[]>("cmd_list_trusted_repositories");
}

/** Revokes Waylode's recorded trust grant for the given repository path. */
export async function revokeTrustedRepository(
  path: string,
  invokeFn: PermissionsInvoke = invoke,
): Promise<void> {
  if (invokeFn === invoke && !isTauri()) {
    throw new Error("Trusted repositories can only be revoked from the Waylode desktop app.");
  }
  await invokeFn<void>("cmd_revoke_repository_trust", { repoPath: path });
}

/** Maps a backend `PermissionStatus` value to a display label and semantic tone. */
export function permissionBadge(
  status: PermissionStatus,
  required = true,
): PermissionBadge {
  switch (status) {
    case "granted":
      return { label: "Allowed", tone: "ok" };
    case "active":
      return { label: "Active", tone: "ok" };
    case "provisional":
      return { label: "Provisional", tone: "info" };
    case "on_demand":
      return { label: "On demand", tone: "info" };
    case "not_determined":
      return { label: "Not asked yet", tone: "muted" };
    case "not_granted":
      return { label: "Not granted", tone: required ? "warn" : "muted" };
    case "stale":
      return { label: "Needs re-approval", tone: "warn" };
    case "denied":
      return { label: "Denied", tone: "danger" };
    case "off":
      return { label: "Off", tone: "muted" };
    case "unavailable":
      return { label: "Unavailable", tone: "muted" };
    case "unknown":
    default:
      return { label: "Unknown", tone: "muted" };
  }
}

/** Summarizes bundle placement and code-signing persistence guidance. */
export function signingGuidance(bundle: AppBundleTrustInfo): SigningGuidance {
  const copy = signingGuidanceCopy(bundle.signing_kind);
  const locationNote = bundleLocationGuidance(bundle.in_applications, bundle.is_bundled);
  const tone: BadgeTone =
    bundle.signing_kind === "developer_id"
      ? "ok"
      : bundle.signing_kind === "apple_development"
        ? "info"
        : bundle.signing_kind === "adhoc" || bundle.signing_kind === "unsigned"
          ? "warn"
          : "muted";
  return {
    label: copy.label,
    tone,
    summary: copy.summary,
    persistenceNote: copy.persistenceNote,
    locationNote,
  };
}
