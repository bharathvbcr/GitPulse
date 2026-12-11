import { get } from "svelte/store";
import { normalizeEditorChoice, type EditorChoice } from "../desktop/editorChoice";
import { notificationRoutingStore, type NotificationRoutingPrefs } from "../notifications/routing";
import { interfaceStore } from "../stores/interfaceStore";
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
import {
  PROFILE_SCHEMA_ID,
  TOOLS_EXPORT_SCHEMA_ID,
  buildSavedProfile,
  exportProfileDocument,
  validateProfileImport,
  type ProfileDocument,
} from "./profiles";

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
    keybindings: { preset, leaderKey, keys },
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

export interface UnifiedWorkspaceBundle extends ProfileDocument {
  readonly config: PortableWaylodeConfig;
}

export type PortableImportFormat = "profile" | "legacy-config" | "tools" | "unknown";

export interface UnifiedImportDeps {
  saveDisabledFeatures: (ids: readonly string[]) => Promise<boolean>;
  getFeatureError?: () => string | null;
  getCurrentDisabledFeatures: () => readonly string[];
  importTools: (payload: Record<string, unknown>) => Promise<unknown>;
}

export type UnifiedImportResult =
  | {
      readonly ok: true;
      readonly kind: "profile";
      readonly name: string;
      readonly skippedFields: readonly string[];
      readonly configSummary: ConfigImportSummary | null;
      readonly message: string;
    }
  | {
      readonly ok: true;
      readonly kind: "legacy-config";
      readonly configSummary: ConfigImportSummary;
      readonly message: string;
    }
  | {
      readonly ok: true;
      readonly kind: "tools";
      readonly message: string;
    }
  | {
      readonly ok: false;
      readonly error: string;
    };

/** Captures a unified workspace JSON bundle combining UI profile settings and portable dotfiles config. */
export function exportWorkspaceBundle(
  name: string,
  disabledFeatures: readonly string[] = [],
): UnifiedWorkspaceBundle {
  return {
    ...exportProfileDocument(get(interfaceStore), name, disabledFeatures),
    config: exportWaylodeConfig(),
  };
}

/** Detects which supported Waylode export schema a parsed JSON payload represents. */
export function detectImportFormat(raw: unknown): PortableImportFormat {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return "unknown";
  const obj = raw as Record<string, unknown>;
  if (obj.schema === PROFILE_SCHEMA_ID) return "profile";
  if (obj.schema === TOOLS_EXPORT_SCHEMA_ID) return "tools";
  if (
    obj.schema === undefined &&
    ("keybindings" in obj ||
      "editor" in obj ||
      "notifications" in obj ||
      "terminalRecipes" in obj ||
      typeof obj.version === "number")
  ) {
    return "legacy-config";
  }
  return "unknown";
}

function summarizeConfigImport(summary: ConfigImportSummary): string[] {
  const parts: string[] = [];
  if (summary.appliedKeybindings) parts.push("keybindings");
  if (summary.appliedEditor) parts.push("editor");
  if (summary.appliedNotifications) parts.push("notifications");
  if (summary.appliedRecipesCount > 0) {
    parts.push(`${summary.appliedRecipesCount} terminal recipe(s)`);
  }
  return parts;
}

let importQueue: Promise<unknown> = Promise.resolve();

function serializeImport<T>(run: () => Promise<T>): Promise<T> {
  const next = importQueue.then(run, run);
  importQueue = next.catch(() => undefined);
  return next;
}

/**
 * Auto-detects and imports a unified `waylode-profile/1` bundle, a legacy
 * UI-only `waylode-profile/1` file, a legacy `PortableWaylodeConfig` file,
 * or a `waylode-tools-export/1` file.
 *
 * When importing a profile with `disabledFeatures`, persists feature toggles
 * first and aborts without mutating `interfaceStore`, `keymapStore`,
 * `notificationRoutingStore`, or `splitRecipesStore` if persistence fails.
 */
export function importUnifiedWorkspaceJson(
  input: string | unknown,
  deps: UnifiedImportDeps,
): Promise<UnifiedImportResult> {
  return serializeImport(() => runUnifiedWorkspaceImport(input, deps));
}

async function runUnifiedWorkspaceImport(
  input: string | unknown,
  deps: UnifiedImportDeps,
): Promise<UnifiedImportResult> {
  let raw: unknown = input;
  if (typeof input === "string") {
    try {
      raw = JSON.parse(input);
    } catch {
      return { ok: false, error: "Config JSON is not valid JSON." };
    }
  }

  const format = detectImportFormat(raw);
  if (format === "unknown") {
    if (raw && typeof raw === "object" && !Array.isArray(raw) && typeof (raw as Record<string, unknown>).schema === "string") {
      return {
        ok: false,
        error: `Unsupported schema "${(raw as Record<string, unknown>).schema}".`,
      };
    }
    return {
      ok: false,
      error: `Unrecognized JSON format. Expected "${PROFILE_SCHEMA_ID}", legacy Waylode config JSON, or "${TOOLS_EXPORT_SCHEMA_ID}".`,
    };
  }

  const obj = raw as Record<string, unknown>;

  if (format === "tools") {
    try {
      await deps.importTools(obj);
      return {
        ok: true,
        kind: "tools",
        message: "Imported portable tools.json settings. Protection modes are never imported.",
      };
    } catch (e) {
      return { ok: false, error: e instanceof Error ? e.message : String(e) };
    }
  }

  if (format === "legacy-config") {
    try {
      const configSummary = importWaylodeConfig(obj);
      const parts = summarizeConfigImport(configSummary);
      return {
        ok: true,
        kind: "legacy-config",
        configSummary,
        message:
          parts.length > 0
            ? `Imported ${parts.join(", ")}.`
            : "Config imported (no recognized sections).",
      };
    } catch (e) {
      return { ok: false, error: e instanceof Error ? e.message : String(e) };
    }
  }

  // format === "profile" (unified workspace bundle or legacy waylode-profile/1)
  const res = validateProfileImport(obj);
  if (!res.ok) {
    return { ok: false, error: res.errors.join("; ") };
  }

  const hasEmbeddedConfig = obj.config !== undefined;
  if (hasEmbeddedConfig) {
    try {
      parseWaylodeConfig(obj.config);
    } catch (e) {
      return { ok: false, error: e instanceof Error ? e.message : String(e) };
    }
  }

  if (res.disabledFeatures !== null) {
    const saved = await deps.saveDisabledFeatures(res.disabledFeatures);
    if (!saved) {
      const reason = deps.getFeatureError?.() ?? "Feature settings couldn't be saved.";
      return { ok: false, error: `"${res.name}" was not imported: ${reason}` };
    }
  }

  interfaceStore.applySettingsPatch(res.patch);
  const configSummary = hasEmbeddedConfig ? importWaylodeConfig(obj.config) : null;
  interfaceStore.saveProfile(
    buildSavedProfile(
      get(interfaceStore),
      `import-${Date.now()}`,
      res.name,
      deps.getCurrentDisabledFeatures(),
    ),
  );

  const configParts = configSummary ? summarizeConfigImport(configSummary) : [];
  const details: string[] = [];
  if (configParts.length > 0) details.push(`with ${configParts.join(", ")}`);
  if (res.skippedFields.length > 0) details.push(`skipped ${res.skippedFields.join(", ")}`);
  const suffix = details.length > 0 ? ` (${details.join("; ")})` : "";
  return {
    ok: true,
    kind: "profile",
    name: res.name,
    skippedFields: res.skippedFields,
    configSummary,
    message: `Imported "${res.name}"${suffix}.`,
  };
}
