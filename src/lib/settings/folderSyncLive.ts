// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The folder sync of `folderSync.ts`, joined to this app's real settings. */
import { get } from "svelte/store";
import { featureStore } from "../features/featureStore";
import { invoke } from "../ipc/invoke";
import { interfaceStore } from "../stores/interfaceStore";
import { keymapStore, serializeKeymapStateToFile } from "../stores/keymapStore";
import { toastStore } from "../stores/toastStore";
import {
  canonical,
  createFolderSync,
  type Applied,
  type FolderSync,
  type SettingValues,
  type SettingsFolderCommit,
  type SettingsFolderStatus,
} from "./folderSync";
import {
  PROFILE_FEATURES_KEY,
  PROFILE_KEYBINDINGS_KEY,
  PROFILE_SCHEMA_ID,
  exportProfileDocument,
  validateProfileImport,
} from "./profiles";

/** What the person turned off, without what an organization policy did. */
function ownDisabled(): string[] {
  const { disabled, managed } = get(featureStore);
  return disabled.filter((id) => !managed.includes(id));
}

/**
 * Exactly what a profile export holds. Features and shortcuts live in files
 * that Rust reads: until it has answered, or when it could not read one, what
 * is on screen is not the person's choice and must not be sent out.
 */
export function readSyncedSettings(): Record<string, unknown> {
  const features = get(featureStore);
  const keymap = keymapStore.getState();
  const { leaderKey, preset, errors, configDir } = keymap;
  // As the shortcuts file spells them, so that two computers with the same
  // shortcuts write the same thing.
  const keys = serializeKeymapStateToFile(keymap);
  const settings: Record<string, unknown> = {
    ...exportProfileDocument(get(interfaceStore), "", ownDisabled(), { keys, leaderKey, preset }).settings,
  };
  // Zen mode is what someone is doing now, on this screen, not a preference.
  delete settings.zenMode;
  if (!features.loaded || features.unreadable) delete settings[PROFILE_FEATURES_KEY];
  if (configDir === undefined || errors.length > 0) delete settings[PROFILE_KEYBINDINGS_KEY];
  return settings;
}

/** Applies the file's values through the check a pasted profile gets. */
export async function applySyncedSettings(settings: SettingValues): Promise<Applied> {
  const wanted = Object.fromEntries(Object.entries(settings).filter(([key]) => key !== "zenMode"));
  const checked = validateProfileImport({ schema: PROFILE_SCHEMA_ID, name: "Settings folder", settings: wanted });
  if (!checked.ok) throw new Error(checked.errors.join("; "));
  const [interfaceBefore, keymapBefore] = [get(interfaceStore), keymapStore.getState()];
  interfaceStore.applySettingsPatch(checked.patch);
  if (checked.keybindings) {
    const { keys, preset, leaderKey } = checked.keybindings;
    // One change, so one save: a half-applied set must not be read back as the
    // person's and sent out.
    // An empty leader key is a choice (none), which the profile check replaces.
    const none = keys.leader_key === "";
    keymapStore.applyKeys({ ...keys, preset, leader_key: none ? "" : leaderKey });
  }
  // Read now, before anything is waited for.
  const now = readSyncedSettings();
  const values: Record<string, unknown> = {};
  for (const key of Object.keys(settings)) if (key !== PROFILE_FEATURES_KEY && has(now, key)) values[key] = now[key];
  const refused = [...checked.skippedFields];
  let problem: string | null = null;
  // Only what is on disk counts as taken. Noted down as agreed without being
  // saved, the old value would look like a new choice after a restart, and be
  // sent out over the file's. So what could not be saved is put back.
  const patched = Object.keys(checked.patch) as (keyof typeof checked.patch & keyof typeof interfaceBefore)[];
  if (patched.length > 0 && !interfaceStore.flush()) {
    interfaceStore.applySettingsPatch(Object.fromEntries(patched.map((key) => [key, interfaceBefore[key]])));
    for (const key of patched) delete values[key];
    problem = "Couldn't save the interface settings.";
  }
  if (checked.keybindings && !(await keymapStore.saved())) {
    const { configDir = "", fileExists, leaderKey, revision } = keymapBefore;
    keymapStore.applySnapshot({
      config_dir: configDir, file_exists: fileExists, ui: { leader_key: leaderKey }, keys: serializeKeymapStateToFile(keymapBefore),
      errors: [], migrated: false, revision,
    });
    delete values[PROFILE_KEYBINDINGS_KEY];
    problem = "Couldn't save the keyboard shortcuts.";
  }
  if (checked.disabledFeatures !== null) {
    // One save for all of it, so a failure leaves none of it half done.
    const saved = await featureStore.saveOwn(checked.disabledFeatures);
    const { managed } = get(featureStore);
    if (saved) values[PROFILE_FEATURES_KEY] = ownDisabled();
    else problem = get(featureStore).error ?? "Couldn't save the feature settings.";
    for (const id of checked.disabledFeatures) {
      if (managed.includes(id)) refused.push(`${PROFILE_FEATURES_KEY}: ${id} (managed by your organization)`);
    }
  } else if (has(settings, PROFILE_FEATURES_KEY)) values[PROFILE_FEATURES_KEY] = ownDisabled();
  return { values, refused, problem };
}

const has = (values: object, key: string) => Object.prototype.hasOwnProperty.call(values, key);

export const folderSync: FolderSync = createFolderSync({
  status: () => invoke<SettingsFolderStatus>("cmd_settings_folder_status"),
  chooseFolder: () => invoke<SettingsFolderStatus>("cmd_settings_folder_choose"),
  stop: () => invoke<SettingsFolderStatus>("cmd_settings_folder_stop"),
  commit: (args) => invoke<SettingsFolderCommit>("cmd_settings_folder_commit", args),
  read: readSyncedSettings,
  apply: applySyncedSettings,
  now: () => Date.now(),
});

/** Long enough that a dragged slider is one write. */
const SETTLE_MS = 1_500;

/**
 * Syncs at start, when the window is come back to, and shortly after a setting
 * changes. With no folder chosen this is one read of a small file at start.
 */
export function startFolderSync(target: Pick<Window, "addEventListener" | "removeEventListener"> = window): () => void {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let seen = canonical(readSyncedSettings());
  let told = false;

  const on = () => get(folderSync).folder !== null;
  const changed = () => {
    if (!on()) return;
    const now = canonical(readSyncedSettings());
    if (now === seen) return;
    seen = now;
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = null;
      void folderSync.sync();
    }, SETTLE_MS);
  };
  const focused = () => {
    if (on()) void folderSync.sync();
  };

  const stops = [
    interfaceStore.subscribe(changed),
    keymapStore.subscribe(changed),
    featureStore.subscribe(changed),
    folderSync.subscribe(({ conflicts, missing }) => {
      const asks = conflicts.length > 0 || missing;
      if (asks && !told) {
        toastStore.warning(
          missing ? "The synced settings file is gone from its folder." : "Settings in the synced folder need your choice.",
          {
            label: "Open Settings",
            onClick: () => {
              window.dispatchEvent(new CustomEvent("waylode:open-settings", { detail: { section: "profiles", setting: "profiles-folder" } }));
            },
          },
          12_000,
        );
      }
      told = asks;
    }),
  ];
  target.addEventListener("focus", focused);
  void folderSync.sync();
  return () => {
    if (timer !== null) clearTimeout(timer);
    target.removeEventListener("focus", focused);
    for (const stop of stops) stop();
  };
}
