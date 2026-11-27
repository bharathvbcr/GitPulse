import { writable } from "svelte/store";
import type { SettingsSectionId } from "./settingsSections";

const pending = writable<SettingsSectionId | null>(null);

/** A Settings category a caller wants shown when the modal is (or becomes) open. */
export const settingsSectionRequest = { subscribe: pending.subscribe };

/** Asks the Settings modal to land on `section`, then opens it. */
export function openSettingsSection(section: SettingsSectionId): void {
  pending.set(section);
  window.dispatchEvent(new CustomEvent("gitpulse:settings"));
}

/** Takes the pending request, so a later open starts where the reader left off. */
export function takeSettingsSectionRequest(): SettingsSectionId | null {
  let taken: SettingsSectionId | null = null;
  pending.update((current) => {
    taken = current;
    return null;
  });
  return taken;
}
