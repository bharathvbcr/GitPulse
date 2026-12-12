import { get, writable, type Writable } from "svelte/store";
import {
  WORKSPACE_PRESETS,
  buildSavedProfile,
  exportProfileDocument,
  validateProfileImport,
} from "../../settings/profiles";
import type { InterfacePrefs, SavedInterfaceProfile } from "../../stores/interfaceStore";
import { formatError } from "../../ui/formatError";

export const INVALID_JSON_MESSAGE = "Invalid JSON. Check the pasted syntax and try again.";
export const INVALID_TOOLS_JSON_OBJECT_MESSAGE = "Expected a JSON object for tools.json import.";

/**
 * Shared busy lock across separately mounted `ProfilesSettingsSection` cards
 * (`part="presets"` and `part="portable"`), preventing a preset application and
 * a profile or tools import from overlapping and overwriting each other.
 */
export const profilesBusy = writable(false);

/**
 * Parses pasted JSON as user input rather than letting a `SyntaxError` reach
 * `formatError`, which classifies `SyntaxError` as an internal programming
 * fault and records it in Diagnostics.
 */
export function parseImportJson(
  raw: string,
): { ok: true; value: unknown } | { ok: false; error: string } {
  try {
    return { ok: true, value: JSON.parse(raw) };
  } catch (e) {
    if (e instanceof SyntaxError) {
      return { ok: false, error: INVALID_JSON_MESSAGE };
    }
    throw e;
  }
}

export interface ProfilesFeatureStoreApi {
  getState(): { disabled: readonly string[]; error: string | null };
  save(disabled: readonly string[]): Promise<boolean>;
}

export interface ProfilesInterfaceStoreApi {
  getPrefs(): InterfacePrefs;
  applySettingsPatch(patch: Partial<InterfacePrefs>): void;
  saveProfile(profile: SavedInterfaceProfile): void;
}

export interface ProfilesToolsConfigApi {
  exportToolsConfig(): Promise<Record<string, unknown>>;
  importToolsConfig(payload: Record<string, unknown>): Promise<unknown>;
}

export interface ProfilesSettingsViewState {
  setExportedJson(value: string): void;
  setStatus(value: string | null): void;
  setError(value: string | null): void;
}

export interface ProfilesSettingsControllerDeps {
  busyStore?: Writable<boolean>;
  featureStore: ProfilesFeatureStoreApi;
  interfaceStore: ProfilesInterfaceStoreApi;
  toolsConfig: ProfilesToolsConfigApi;
  state: ProfilesSettingsViewState;
  now?: () => number;
}

/**
 * Coordinates Profiles settings actions across the presets and portable cards
 * through a shared busy store, handles malformed JSON as an input validation
 * error, and formats unexpected post-parse failures via `formatError`.
 */
export function createProfilesSettingsController({
  busyStore = profilesBusy,
  featureStore,
  interfaceStore,
  toolsConfig,
  state,
  now = Date.now,
}: ProfilesSettingsControllerDeps) {
  function featureFailure(): string {
    return featureStore.getState().error ?? "Feature settings couldn't be saved.";
  }

  async function runGuarded(action: () => Promise<void>): Promise<void> {
    if (get(busyStore)) return;
    busyStore.set(true);
    state.setError(null);
    state.setStatus(null);
    try {
      await action();
    } catch (e) {
      state.setError(formatError(e, "profiles"));
    } finally {
      busyStore.set(false);
    }
  }

  return {
    async applyPreset(id: string): Promise<void> {
      const preset = WORKSPACE_PRESETS.find((p) => p.id === id);
      if (!preset) return;
      await runGuarded(async () => {
        // What is turned off is Rust's to store, so it goes first: when it is
        // refused nothing of the preset is applied, and the person is told.
        if (!(await featureStore.save(preset.disabledFeatures))) {
          state.setError(`"${preset.name}" was not applied: ${featureFailure()}`);
          return;
        }
        interfaceStore.applySettingsPatch(preset.prefsPatch);
        state.setStatus(`Applied "${preset.name}" preset.`);
      });
    },

    exportProfile(profileName: string): void {
      const doc = exportProfileDocument(
        interfaceStore.getPrefs(),
        profileName,
        featureStore.getState().disabled,
      );
      state.setExportedJson(JSON.stringify(doc, null, 2));
      state.setStatus("Exported allow-listed waylode-profile/1 JSON below.");
      state.setError(null);
    },

    async importProfile(importJson: string): Promise<void> {
      await runGuarded(async () => {
        const parsed = parseImportJson(importJson);
        if (!parsed.ok) {
          state.setError(parsed.error);
          return;
        }
        const res = validateProfileImport(parsed.value);
        if (!res.ok) {
          state.setError(res.errors.join("; "));
          return;
        }
        if (res.disabledFeatures !== null && !(await featureStore.save(res.disabledFeatures))) {
          state.setError(`"${res.name}" was not imported: ${featureFailure()}`);
          return;
        }
        interfaceStore.applySettingsPatch(res.patch);
        interfaceStore.saveProfile(
          buildSavedProfile(
            interfaceStore.getPrefs(),
            `import-${now()}`,
            res.name,
            featureStore.getState().disabled,
          ),
        );
        state.setStatus(
          res.skippedFields.length > 0
            ? `Imported "${res.name}" (skipped ${res.skippedFields.join(", ")}).`
            : `Imported "${res.name}".`,
        );
      });
    },

    async handleExportTools(): Promise<void> {
      await runGuarded(async () => {
        const doc = await toolsConfig.exportToolsConfig();
        state.setExportedJson(JSON.stringify(doc, null, 2));
        state.setStatus(
          "Exported portable tools.json settings. Secrets and protection modes are not included.",
        );
      });
    },

    async handleImportTools(importJson: string): Promise<void> {
      await runGuarded(async () => {
        const parsed = parseImportJson(importJson);
        if (!parsed.ok) {
          state.setError(parsed.error);
          return;
        }
        if (typeof parsed.value !== "object" || parsed.value === null || Array.isArray(parsed.value)) {
          state.setError(INVALID_TOOLS_JSON_OBJECT_MESSAGE);
          return;
        }
        await toolsConfig.importToolsConfig(parsed.value as Record<string, unknown>);
        state.setStatus("Imported portable tools.json settings. Protection modes are never imported.");
      });
    },
  };
}
