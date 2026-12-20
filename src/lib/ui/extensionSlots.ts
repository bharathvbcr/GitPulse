/**
 * Typed frontend extension slots for shared Waylode UI shells.
 *
 * Allows downstream edition overlays to mount Svelte 5 components and extra
 * settings sections into shared shells (`App.svelte`, `SettingsModal.svelte`,
 * `StatusBar.svelte`, `TerminalPanel.svelte`) without forking `.svelte` files.
 *
 * Standalone Primary registers zero overlay components, keeping the startup
 * bundle and DOM completely unchanged.
 */
import type { Component } from "svelte";
import { derived, writable, type Readable } from "svelte/store";

export interface ShellExtensionSlotMap {
  "app:titlebar-right": { readonly repoPath: string | null };
  "app:global-overlays": { readonly repoPath: string | null };
  "settings:section-content": { readonly sectionId: string; readonly searchQuery: string };
  "settings:section-footer": { readonly sectionId: string };
  "statusbar:left-overlay": { readonly repoPath: string | null };
  "statusbar:right-overlay": { readonly repoPath: string | null };
  "terminal:header-actions": { readonly repoPath: string | null };
  "terminal:overlays": { readonly repoPath: string | null };
}

export type ShellExtensionSlotId = keyof ShellExtensionSlotMap;

// eslint-disable-next-line @typescript-eslint/no-explicit-any
export type ExtensionComponentLoader<P extends Record<string, any> = Record<string, any>> = () => Promise<{
  default: Component<P>;
}>;

export interface ShellSlotRegistration<K extends ShellExtensionSlotId = ShellExtensionSlotId> {
  readonly id: string;
  readonly slot: K;
  /** Lower numbers render first; defaults to 100. */
  readonly priority?: number;
  readonly load: ExtensionComponentLoader<ShellExtensionSlotMap[K]>;
}

export interface SettingsSectionExtension {
  readonly id: string;
  readonly label: string;
  readonly summary: string;
  /** Lower numbers render first; defaults to 100. */
  readonly priority?: number;
  readonly load: ExtensionComponentLoader<{ readonly active: boolean; readonly searchQuery: string }>;
}

const VALID_SHELL_SLOTS: ReadonlySet<string> = new Set<ShellExtensionSlotId>([
  "app:titlebar-right",
  "app:global-overlays",
  "settings:section-content",
  "settings:section-footer",
  "statusbar:left-overlay",
  "statusbar:right-overlay",
  "terminal:header-actions",
  "terminal:overlays",
]);

export function isShellExtensionSlotId(value: unknown): value is ShellExtensionSlotId {
  return typeof value === "string" && VALID_SHELL_SLOTS.has(value);
}

function sortByPriority<T extends { readonly id: string; readonly priority?: number }>(
  items: readonly T[],
): readonly T[] {
  return [...items].sort((a, b) => {
    const diff = (a.priority ?? 100) - (b.priority ?? 100);
    return diff !== 0 ? diff : a.id.localeCompare(b.id);
  });
}

function createExtensionSlotRegistry() {
  const slots = writable<readonly ShellSlotRegistration[]>([]);
  const sections = writable<readonly SettingsSectionExtension[]>([]);

  return {
    slots: { subscribe: slots.subscribe } as Readable<readonly ShellSlotRegistration[]>,
    settingsSections: { subscribe: sections.subscribe } as Readable<readonly SettingsSectionExtension[]>,

    register<K extends ShellExtensionSlotId>(entry: ShellSlotRegistration<K>): () => void {
      if (!entry.id || !isShellExtensionSlotId(entry.slot)) {
        return () => {};
      }
      slots.update((current) =>
        sortByPriority([...current.filter((item) => item.id !== entry.id), entry as unknown as ShellSlotRegistration]),
      );
      return () => {
        slots.update((current) => current.filter((item) => item.id !== entry.id));
      };
    },

    registerSettingsSection(section: SettingsSectionExtension): () => void {
      if (!section.id || !section.label) {
        return () => {};
      }
      sections.update((current) =>
        sortByPriority([...current.filter((item) => item.id !== section.id), section]),
      );
      return () => {
        sections.update((current) => current.filter((item) => item.id !== section.id));
      };
    },

    entriesForSlot<K extends ShellExtensionSlotId>(
      slot: K,
    ): Readable<readonly ShellSlotRegistration<K>[]> {
      return derived(slots, ($slots) =>
        $slots.filter((entry) => entry.slot === slot) as unknown as readonly ShellSlotRegistration<K>[],
      );
    },

    unregister(id: string): void {
      slots.update((current) => current.filter((item) => item.id !== id));
      sections.update((current) => current.filter((item) => item.id !== id));
    },

    clear(): void {
      slots.set([]);
      sections.set([]);
    },
  };
}

export const extensionSlotRegistry = createExtensionSlotRegistry();
