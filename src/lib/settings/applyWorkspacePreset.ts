import { get } from "svelte/store";
import { featureStore } from "../features/featureStore";
import { interfaceStore, type SavedInterfaceProfile } from "../stores/interfaceStore";
import {
  presetByProfileId,
  validateProfileImport,
  type ProfileDocument,
  type WorkspacePresetSpec,
} from "./profiles";

export interface ApplyProfileResult {
  readonly ok: boolean;
  readonly name: string;
  readonly skippedFields: readonly string[];
  readonly error?: string;
}

function featureSaveFailure(): string {
  return get(featureStore).error ?? "Feature settings couldn't be saved.";
}

/**
 * Applies a built-in workspace preset atomically across Rust-owned features
 * and frontend layout geometry.
 *
 * Rust owns `disabledFeatures`, so `featureStore.save` always runs first: if
 * Rust rejects the save, we abort immediately without applying any partial UI
 * preference mutations.
 */
export async function applyWorkspacePreset(
  presetOrId: WorkspacePresetSpec | string,
): Promise<ApplyProfileResult> {
  const preset = typeof presetOrId === "string" ? presetByProfileId(presetOrId) : presetOrId;
  if (!preset) {
    return {
      ok: false,
      name: "",
      skippedFields: [],
      error: "Unknown workspace preset.",
    };
  }

  if (!(await featureStore.save(preset.disabledFeatures))) {
    return {
      ok: false,
      name: preset.name,
      skippedFields: [],
      error: `"${preset.name}" was not applied: ${featureSaveFailure()}`,
    };
  }

  interfaceStore.applySettingsPatch(preset.prefsPatch);
  return {
    ok: true,
    name: preset.name,
    skippedFields: [],
  };
}

/**
 * Validates and applies a user-saved `waylode-profile/1` profile from the
 * Saved Profiles shelf or Command Palette.
 *
 * Like `applyWorkspacePreset`, any `disabledFeatures` carried by the profile
 * are saved through Rust first so a rejection never leaves partial UI state.
 */
export async function applySavedProfile(
  profile: SavedInterfaceProfile,
): Promise<ApplyProfileResult> {
  const doc: ProfileDocument = {
    schema: profile.schema,
    name: profile.name,
    exportedAt: profile.createdAt,
    settings: profile.payload,
  };
  const validated = validateProfileImport(doc);
  if (!validated.ok) {
    return {
      ok: false,
      name: profile.name,
      skippedFields: validated.skippedFields,
      error: validated.errors.join("; "),
    };
  }

  if (validated.disabledFeatures !== null) {
    if (!(await featureStore.save(validated.disabledFeatures))) {
      return {
        ok: false,
        name: validated.name,
        skippedFields: validated.skippedFields,
        error: `"${validated.name}" was not applied: ${featureSaveFailure()}`,
      };
    }
  }

  interfaceStore.applySettingsPatch({
    ...validated.patch,
    activeProfileId: profile.id,
  });
  return {
    ok: true,
    name: validated.name,
    skippedFields: validated.skippedFields,
  };
}
