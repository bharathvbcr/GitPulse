// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Coalesced static boot snapshot (`cmd_boot_snapshot`).
 *
 * Mirrors the serde structs in `src-tauri/src/commands/boot.rs` field for
 * field (checked by `scripts/check-coverage-types.mjs`).
 */
import { invoke } from "../ipc/invoke";
import type { SafeModeStatus } from "../diagnostics/crashReport";
import type { FeaturesView } from "../features/featureStore";
import type { HostPlatform } from "../platform";
import type { IdleMemoryStatus } from "../runtime/idleShedderWiring";
import type { SessionAlertSettings } from "../stores/sessionAlertsStore";
import type { ToolConfigView } from "../tools/externalTools";
import type { AccessibilityDisplay } from "../ui/transparencyPreference";

export interface DesktopChromeSettings {
  show_status_icon: boolean;
  hide_dock_when_closed: boolean;
}

export interface NotificationPreferences {
  desktop_banners: boolean;
  sound: boolean;
  quiet_hours: boolean;
}

export interface BootWindowStateSnapshot {
  hostPlatform: HostPlatform;
  accessibilityDisplay: AccessibilityDisplay;
  idleMemory: IdleMemoryStatus;
}

export interface BootUserConfigSnapshot {
  schema: string;
  sessionAlerts: SessionAlertSettings;
  desktopChrome: DesktopChromeSettings;
  notifications: NotificationPreferences;
  mutedRepositoryIds: string[];
}

export interface BootSafeModeSection {
  ok: boolean;
  data: SafeModeStatus | null;
  error: string | null;
}

export interface BootPendingOpenSection {
  ok: boolean;
  data: string | null;
  error: string | null;
}

export interface BootToolConfigSection {
  ok: boolean;
  data: ToolConfigView | null;
  error: string | null;
}

export interface BootFeaturesSection {
  ok: boolean;
  data: FeaturesView | null;
  error: string | null;
}

export interface BootWindowStateSection {
  ok: boolean;
  data: BootWindowStateSnapshot | null;
  error: string | null;
}

export interface BootUserConfigSection {
  ok: boolean;
  data: BootUserConfigSnapshot | null;
  error: string | null;
}

export interface BootSnapshot {
  safeMode: BootSafeModeSection;
  pendingOpen: BootPendingOpenSection;
  toolConfig: BootToolConfigSection;
  features: BootFeaturesSection;
  windowState: BootWindowStateSection;
  userConfig: BootUserConfigSection;
}

/** Fetches the coalesced static startup shell snapshot in one IPC call. */
export function fetchBootSnapshot(): Promise<BootSnapshot> {
  return invoke<BootSnapshot>("cmd_boot_snapshot");
}
