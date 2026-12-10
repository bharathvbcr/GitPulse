import { get } from "svelte/store";
import { normalizeEditorChoice, type EditorChoice } from "../desktop/editorChoice";
import { acceptedKeymapOverrides } from "../keyboard/keymap";
import { isOverlappingKeymapAction } from "../keyboard/keymapBridge";
import { notificationRoutingStore, type NotificationRoutingPrefs } from "../notifications/routing";
import { interfaceStore } from "../stores/interfaceStore";
import { hostPlatformNow } from "../stores/platformStore";
import {
  keymapStore,
  sanitizeUserKeysConfig,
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
  keybindings: {
    preset: KeymapPresetId;
    leaderKey: string;
    keys: UserKeysConfig;
    keymapOverrides?: Record<string, string>;
  };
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
    keybindings: {
      preset: keymap.preset,
      leaderKey: keymap.leaderKey,
      keys: keymap.keys,
      keymapOverrides: { ...iface.keymapOverrides },
    },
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

/** Parses and validates a JSON string or object into a sanitized `PortableWaylodeConfig`. */
export function parseWaylodeConfig(input: string | unknown): PortableWaylodeConfig {
  const obj = parseRawConfigObject(input);
  if (obj.version !== undefined && (typeof obj.version !== "number" || obj.version < 1)) {
    throw new Error("Unsupported config version.");
  }

  const kbRaw =
    obj.keybindings && typeof obj.keybindings === "object" && !Array.isArray(obj.keybindings)
      ? (obj.keybindings as Record<string, unknown>)
      : {};
  const preset: KeymapPresetId = kbRaw.preset === "vim-triage" ? "vim-triage" : "default";
  const leaderKey =
    typeof kbRaw.leaderKey === "string" ? kbRaw.leaderKey.trim() : keymapStore.getState().leaderKey;
  const keys = kbRaw.keys ? sanitizeUserKeysConfig(kbRaw.keys) : keymapStore.getState().keys;
  let keymapOverrides: Record<string, string> | undefined;
  if (
    kbRaw.keymapOverrides &&
    typeof kbRaw.keymapOverrides === "object" &&
    !Array.isArray(kbRaw.keymapOverrides)
  ) {
    keymapOverrides = {};
    for (const [k, v] of Object.entries(kbRaw.keymapOverrides as Record<string, unknown>)) {
      if (typeof k === "string" && typeof v === "string" && v.trim().length > 0) {
        keymapOverrides[k] = v.trim();
      }
    }
  }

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
    keybindings:
      keymapOverrides !== undefined
        ? { preset, leaderKey, keys, keymapOverrides }
        : { preset, leaderKey, keys },
    editor: { preferredEditor },
    notifications: { routing },
    terminalRecipes,
  };
}

/** Validates and applies an exported Waylode config JSON to local stores. */
export function importWaylodeConfig(input: string | unknown): ConfigImportSummary {
  const rawObj = parseRawConfigObject(input);
  const parsed = parseWaylodeConfig(rawObj);

  const hasKeybindings = Boolean(rawObj && typeof rawObj === "object" && "keybindings" in rawObj);
  const hasEditor = Boolean(rawObj && typeof rawObj === "object" && "editor" in rawObj);
  const hasNotifications = Boolean(rawObj && typeof rawObj === "object" && "notifications" in rawObj);
  const hasRecipes = Boolean(rawObj && typeof rawObj === "object" && "terminalRecipes" in rawObj);

  if (hasKeybindings) {
    keymapStore.applyPreset(parsed.keybindings.preset);
    keymapStore.setLeaderKey(parsed.keybindings.leaderKey);
    keymapStore.applyKeys(parsed.keybindings.keys);
    if (parsed.keybindings.keymapOverrides !== undefined) {
      const os = hostPlatformNow().os;
      const { accepted } = acceptedKeymapOverrides(parsed.keybindings.keymapOverrides, os);
      const currentOverrides = get(interfaceStore).keymapOverrides;
      // Start from overlapping overrides synced by applyKeys, drop stale
      // non-overlapping overrides not present in the imported map, then apply
      // every accepted override from the imported config.
      const nextOverrides: Record<string, string> = {};
      for (const [id, chord] of Object.entries(currentOverrides)) {
        if (isOverlappingKeymapAction(id)) {
          nextOverrides[id] = chord;
        }
      }
      for (const [id, chord] of Object.entries(accepted)) {
        nextOverrides[id] = chord;
      }
      interfaceStore.applySettingsPatch({ keymapOverrides: nextOverrides });
    }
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
    appliedKeybindings: hasKeybindings,
    appliedEditor: hasEditor,
    appliedNotifications: hasNotifications,
    appliedRecipesCount,
  };
}
