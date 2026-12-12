import { MOD_CHANGED_MESSAGE, unchangedSinceShown } from "../../mods/consent";
import type { InstalledModView, ModsState } from "../../mods/types";
import type { ConfirmDialog } from "../../stores/modalStore";
import { formatError } from "../../ui/formatError";

export interface ModsSettingsStoreApi {
  refresh(): Promise<ModsState>;
  install(source: string): Promise<ModsState>;
  setEnabled(modId: string, enabled: boolean, expectedSha256?: string): Promise<ModsState>;
  uninstall(modId: string): Promise<ModsState>;
  setSafeMode(enabled: boolean, reason?: string): Promise<ModsState>;
}

export interface ModsSettingsViewState {
  getBusy(): boolean;
  setBusy(value: boolean): void;
  setFeedback(value: string | null): void;
  setError(value: string | null): void;
  clearInstallSource(): void;
}

export interface ModsSettingsControllerDeps {
  store: ModsSettingsStoreApi;
  confirm: (dialog: ConfirmDialog) => Promise<boolean>;
  state: ModsSettingsViewState;
}

/**
 * Serializes Mods settings mutations behind a single `busy` lock, requires
 * destructive confirmation before uninstall, and formats every caught failure
 * through `formatError(..., "mods")` so runtime faults are masked consistently.
 */
export function createModsSettingsController({
  store,
  confirm,
  state,
}: ModsSettingsControllerDeps) {
  async function runGuarded(action: () => Promise<void>): Promise<void> {
    if (state.getBusy()) return;
    state.setBusy(true);
    state.setError(null);
    state.setFeedback(null);
    try {
      await action();
    } catch (e) {
      state.setError(formatError(e, "mods"));
    } finally {
      state.setBusy(false);
    }
  }

  return {
    runGuarded,
    async install(rawSource: string): Promise<void> {
      const src = rawSource.trim();
      if (!src) return;
      await runGuarded(async () => {
        await store.install(src);
        state.clearInstallSource();
        state.setFeedback("Mod installed and verified.");
      });
    },

    /**
     * Turning a mod on approves the card the person is looking at. The files are
     * read again first: when they no longer hash to what the card shows, nothing
     * is approved and the card is redrawn from the fresh read.
     */
    async enableShown(mod: InstalledModView): Promise<void> {
      await runGuarded(async () => {
        const fresh = await store.refresh();
        if (!unchangedSinceShown(mod, fresh)) {
          state.setError(MOD_CHANGED_MESSAGE);
          return;
        }
        await store.setEnabled(mod.manifest.id, true, mod.contentSha256);
      });
    },

    async disableMod(mod: InstalledModView): Promise<void> {
      await runGuarded(async () => {
        await store.setEnabled(mod.manifest.id, false);
      });
    },

    async uninstallMod(mod: InstalledModView): Promise<void> {
      await runGuarded(async () => {
        const confirmed = await confirm({
          title: `Uninstall "${mod.manifest.name}"?`,
          message: "This removes the mod files from your mods directory. You can reinstall it later.",
          confirmLabel: "Uninstall",
          destructive: true,
        });
        if (!confirmed) return;
        await store.uninstall(mod.manifest.id);
        state.setFeedback(`Uninstalled "${mod.manifest.name}".`);
      });
    },

    async toggleSafeMode(enable: boolean): Promise<void> {
      await runGuarded(async () => {
        await store.setSafeMode(enable, enable ? "Toggled from Settings → Mods" : undefined);
      });
    },
  };
}
