// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { normalizeEditorChoice, type EditorChoice } from "../desktop/editorChoice";
import { notificationRoutingStore, type NotificationRoutingPrefs } from "../notifications/routing";
import { interfaceStore } from "../stores/interfaceStore";
import {
  DEFAULT_KEYS,
  keymapStore,
  sanitizeUserKeysConfig,
  serializeKeymapStateToFile,
  type KeymapPresetId,
  type UserKeysConfig,
} from "../stores/keymapStore";
import {
  sanitizeSavedSplitRecipes,
  splitRecipesStore,
  type SavedSplitRecipe,
} from "../terminal/splitRecipes";

export const WAYLODE_CONFIG_VERSION = 1;

export interface PortableNotificationConfig {
  routing: NotificationRoutingPrefs;
}

export interface PortableWaylodeConfig {
  version: number;
  exportedAt: string;
  keybindings: UserKeysConfig;
  editor: {
    preferredEditor: EditorChoice;
  };
  notifications: PortableNotificationConfig;
  terminalRecipes: SavedSplitRecipe[];
}

export interface ConfigImportSummary {
  appliedKeybindings: boolean;
  appliedEditor: boolean;
  appliedNotifications: boolean;
  appliedRecipesCount: number;
}

/** Captures portable dotfiles config JSON from current stores. */
export function exportWaylodeConfig(): PortableWaylodeConfig {
  const keymap = keymapStore.getState();
  const iface = get(interfaceStore);
  const routing = get(notificationRoutingStore);
  const terminalRecipes = splitRecipesStore.getAll();

  return {
    version: WAYLODE_CONFIG_VERSION,
    exportedAt: new Date().toISOString(),
    keybindings: serializeKeymapStateToFile(keymap),
    editor: {
      preferredEditor: iface.preferredEditor,
    },
    notifications: {
      routing: {
        focusDnd: routing.focusDnd,
        allowBlockingInFocus: routing.allowBlockingInFocus,
        mutedRepos: [...routing.mutedRepos],
        mutedLanes: [...routing.mutedLanes],
      },
    },
    terminalRecipes: [...terminalRecipes],
  };
}

/** Serializes portable config as formatted JSON for `~/.config/waylode/config.json`. */
export function serializeWaylodeConfig(config: PortableWaylodeConfig = exportWaylodeConfig()): string {
  return JSON.stringify(config, null, 2);
}

function parseRawConfigObject(input: string | unknown): Record<string, unknown> {
  let raw: unknown = input;
  if (typeof input === "string") {
    try {
      raw = JSON.parse(input);
    } catch {
      throw new Error("Config JSON is not valid JSON.");
    }
  }
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    throw new Error("Config root must be a JSON object.");
  }
  return raw as Record<string, unknown>;
}

const KEYBINDINGS_SCOPE_KEYS = ["global", "terminal", "tasks", "diff", "views", "leader", "platform"] as const;

function looksLikeKeybindingsFileRoot(obj: Record<string, unknown>): boolean {
  if ("keybindings" in obj) return false;
  return (
    "leader_key" in obj ||
    "preset" in obj ||
    KEYBINDINGS_SCOPE_KEYS.some((k) => k in obj)
  );
}

function parseKeybindingsSection(kbRaw: Record<string, unknown>): UserKeysConfig {
  const current = keymapStore.getState();
  const preset: KeymapPresetId =
    kbRaw.preset === "vim-triage" || kbRaw.preset === "git-keyboard" ? kbRaw.preset : "default";
  const leaderRaw = typeof kbRaw.leader_key === "string"
    ? kbRaw.leader_key
    : typeof kbRaw.leaderKey === "string"
      ? kbRaw.leaderKey
      : current.leaderKey;
  const leader_key = leaderRaw.trim();

  // Support both canonical keybindings.json (scopes at top level) and legacy `{ keys: { ... } }`.
  const hasTopLevelScopes = KEYBINDINGS_SCOPE_KEYS.some((k) => k in kbRaw);
  const keysSource: unknown = hasTopLevelScopes
    ? kbRaw
    : kbRaw.keys !== undefined
      ? kbRaw.keys
      : current.keys;
  const sanitized: UserKeysConfig = sanitizeUserKeysConfig(keysSource);

  const payload: UserKeysConfig = {
    version: typeof kbRaw.version === "number" && kbRaw.version >= 1 ? kbRaw.version : DEFAULT_KEYS.version,
    preset,
    leader_key,
    global: sanitized.global,
    terminal: sanitized.terminal,
    tasks: sanitized.tasks,
    diff: sanitized.diff,
    views: sanitized.views,
    leader: sanitized.leader,
  };
  if (sanitized.platform) {
    payload.platform = sanitized.platform;
  }
  return payload;
}

/** Parses and validates a JSON string or object into a sanitized `PortableWaylodeConfig`. */
export function parseWaylodeConfig(input: string | unknown): PortableWaylodeConfig {
  const obj = parseRawConfigObject(input);
  if (obj.version !== undefined && (typeof obj.version !== "number" || obj.version < 1)) {
    throw new Error("Unsupported config version.");
  }

  const kbRaw =
    obj.keybindings && typeof obj.keybindings === "object" && !Array.isArray(obj.keybindings)
      ? (obj.keybindings as Record<string, unknown>)
      : looksLikeKeybindingsFileRoot(obj)
        ? obj
        : {};
  const keybindings = parseKeybindingsSection(kbRaw);

  const editorRaw =
    obj.editor && typeof obj.editor === "object" && !Array.isArray(obj.editor)
      ? (obj.editor as Record<string, unknown>)
      : {};
  const preferredEditor = normalizeEditorChoice(editorRaw.preferredEditor);

  const notifRaw =
    obj.notifications && typeof obj.notifications === "object" && !Array.isArray(obj.notifications)
      ? (obj.notifications as Record<string, unknown>)
      : {};
  const routingRaw =
    notifRaw.routing && typeof notifRaw.routing === "object" && !Array.isArray(notifRaw.routing)
      ? (notifRaw.routing as Record<string, unknown>)
      : {};

  const currentRouting = get(notificationRoutingStore);
  const routing: NotificationRoutingPrefs = {
    focusDnd:
      typeof routingRaw.focusDnd === "boolean" ? routingRaw.focusDnd : currentRouting.focusDnd,
    allowBlockingInFocus:
      typeof routingRaw.allowBlockingInFocus === "boolean"
        ? routingRaw.allowBlockingInFocus
        : currentRouting.allowBlockingInFocus,
    mutedRepos: Array.isArray(routingRaw.mutedRepos)
      ? routingRaw.mutedRepos.filter((v): v is string => typeof v === "string" && v.trim().length > 0)
      : [...currentRouting.mutedRepos],
    mutedLanes: Array.isArray(routingRaw.mutedLanes)
      ? routingRaw.mutedLanes.filter((v): v is string => typeof v === "string" && v.trim().length > 0)
      : [...currentRouting.mutedLanes],
  };

  const terminalRecipes = sanitizeSavedSplitRecipes(obj.terminalRecipes);

  return {
    version: typeof obj.version === "number" ? obj.version : WAYLODE_CONFIG_VERSION,
    exportedAt: typeof obj.exportedAt === "string" ? obj.exportedAt : new Date().toISOString(),
    keybindings,
    editor: { preferredEditor },
    notifications: { routing },
    terminalRecipes,
  };
}

/** Validates and applies an exported Waylode config JSON to local stores. */
export function importWaylodeConfig(input: string | unknown): ConfigImportSummary {
  const rawObj = parseRawConfigObject(input);
  const parsed = parseWaylodeConfig(rawObj);

  const hasKeybindings = Boolean(
    rawObj && typeof rawObj === "object" && ("keybindings" in rawObj || looksLikeKeybindingsFileRoot(rawObj)),
  );
  const legacyOverrides =
    !hasKeybindings &&
    rawObj &&
    typeof rawObj === "object" &&
    "keymapOverrides" in rawObj &&
    rawObj.keymapOverrides &&
    typeof rawObj.keymapOverrides === "object" &&
    !Array.isArray(rawObj.keymapOverrides)
      ? (rawObj.keymapOverrides as Record<string, string>)
      : null;
  const hasEditor = Boolean(rawObj && typeof rawObj === "object" && "editor" in rawObj);
  const hasNotifications = Boolean(rawObj && typeof rawObj === "object" && "notifications" in rawObj);
  const hasRecipes = Boolean(rawObj && typeof rawObj === "object" && "terminalRecipes" in rawObj);

  if (hasKeybindings) {
    keymapStore.applyPreset(parsed.keybindings.preset ?? "default");
    keymapStore.setLeaderKey(parsed.keybindings.leader_key ?? "Ctrl+Space");
    keymapStore.applyKeys(parsed.keybindings);
  } else if (legacyOverrides) {
    keymapStore.migrateLegacyOverrides(legacyOverrides);
  }
  if (hasEditor) {
    interfaceStore.setPreferredEditor(parsed.editor.preferredEditor);
  }
  if (hasNotifications) {
    const r = parsed.notifications.routing;
    notificationRoutingStore.setFocusDnd(r.focusDnd);
    notificationRoutingStore.setAllowBlockingInFocus(r.allowBlockingInFocus);
    notificationRoutingStore.clearMutes();
    for (const repo of r.mutedRepos) notificationRoutingStore.toggleMuteRepo(repo);
    for (const lane of r.mutedLanes) notificationRoutingStore.toggleMuteLane(lane);
  }
  let appliedRecipesCount = 0;
  if (hasRecipes) {
    appliedRecipesCount = splitRecipesStore.replaceAll(parsed.terminalRecipes).length;
  }

  return {
    appliedKeybindings: hasKeybindings || Boolean(legacyOverrides),
    appliedEditor: hasEditor,
    appliedNotifications: hasNotifications,
    appliedRecipesCount,
  };
}
