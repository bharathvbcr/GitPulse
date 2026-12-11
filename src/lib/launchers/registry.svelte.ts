/**
 * Unified reactive launcher registry shared across Settings, Terminal, and Mavi.
 *
 * Loads built-in and validated `tools.json` custom CLI profiles from
 * `cmd_launchers_catalog` and stays synchronized across every open window via
 * the backend `custom-launchers-changed` event.
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { Terminal } from "@lucide/svelte";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import type { MaviBackend } from "../mavi/types";
import type { CustomLauncherMode } from "../settings/platformOps";
import { LAUNCHER_ICONS, type LauncherIconSpec } from "../terminal/launcherIcons";
import type { TabKind } from "../terminal/tabs";

export const CUSTOM_LAUNCHERS_CHANGED_EVENT = "custom-launchers-changed";

/** Mirrors Rust `tool_config::LauncherDescriptor` (`#[serde(rename_all = "camelCase")]`). */
export interface LauncherDescriptor {
  id: string;
  label: string;
  isBuiltin: boolean;
  binary: string | null;
  args: string[];
  env: Record<string, string>;
  mode: CustomLauncherMode;
  readyPattern: string | null;
  supportsTerminal: boolean;
  supportsMavi: boolean;
  supportsSsh: boolean;
  maviBackend: MaviBackend | null;
  binaryFound: boolean;
  resolvedBinary: string | null;
}

const CUSTOM_LAUNCHER_ICON: LauncherIconSpec = {
  icon: Terminal,
  tint: "var(--color-accent)",
};

/**
 * Fallback catalog matching the six built-in launchers in `tool_config.rs`
 * before the first Tauri IPC read completes or in browser-only runs.
 */
export const BUILTIN_LAUNCHERS: readonly LauncherDescriptor[] = [
  {
    id: "shell",
    label: "Shell",
    isBuiltin: true,
    binary: null,
    args: [],
    env: {},
    mode: "terminal",
    readyPattern: null,
    supportsTerminal: true,
    supportsMavi: false,
    supportsSsh: false,
    maviBackend: null,
    binaryFound: true,
    resolvedBinary: null,
  },
  {
    id: "claude",
    label: "Claude Code",
    isBuiltin: true,
    binary: "claude",
    args: [],
    env: {},
    mode: "terminal",
    readyPattern: null,
    supportsTerminal: true,
    supportsMavi: true,
    supportsSsh: true,
    maviBackend: "claude",
    binaryFound: true,
    resolvedBinary: null,
  },
  {
    id: "manvi",
    label: "Manvi",
    isBuiltin: true,
    binary: "manvi",
    args: [],
    env: {},
    mode: "terminal",
    readyPattern: null,
    supportsTerminal: true,
    supportsMavi: false,
    supportsSsh: false,
    maviBackend: null,
    binaryFound: true,
    resolvedBinary: null,
  },
  {
    id: "codex",
    label: "Codex",
    isBuiltin: true,
    binary: "codex",
    args: [],
    env: {},
    mode: "terminal",
    readyPattern: null,
    supportsTerminal: true,
    supportsMavi: true,
    supportsSsh: false,
    maviBackend: "codex",
    binaryFound: true,
    resolvedBinary: null,
  },
  {
    id: "grok",
    label: "Grok",
    isBuiltin: true,
    binary: "grok",
    args: [],
    env: {},
    mode: "terminal",
    readyPattern: null,
    supportsTerminal: true,
    supportsMavi: false,
    supportsSsh: false,
    maviBackend: null,
    binaryFound: true,
    resolvedBinary: null,
  },
  {
    id: "agy",
    label: "Antigravity",
    isBuiltin: true,
    binary: "agy",
    args: [],
    env: {},
    mode: "terminal",
    readyPattern: null,
    supportsTerminal: true,
    supportsMavi: true,
    supportsSsh: false,
    maviBackend: null,
    binaryFound: true,
    resolvedBinary: null,
  },
];

export interface LauncherRegistryDeps {
  fetchCatalog?: () => Promise<LauncherDescriptor[]>;
  subscribe?: (handler: () => void) => Promise<UnlistenFn>;
  canUseIpc?: () => boolean;
}

const STATIC_NON_PROCESS_LABELS: Readonly<Record<"browser" | "file", string>> = {
  browser: "Browser",
  file: "Files",
};

/**
 * Creates a reactive Svelte 5 launcher registry instance.
 * Exported as a factory so unit tests can inject mock IPC and event emitters.
 */
export function createLauncherRegistry(deps: LauncherRegistryDeps = {}) {
  const fetchCatalog =
    deps.fetchCatalog ?? (() => invoke<LauncherDescriptor[]>("cmd_launchers_catalog"));
  const subscribe =
    deps.subscribe ??
    ((handler: () => void) =>
      listen(CUSTOM_LAUNCHERS_CHANGED_EVENT, () => {
        handler();
      }));
  const canUseIpc = deps.canUseIpc ?? isTauri;

  let descriptors = $state<LauncherDescriptor[]>([...BUILTIN_LAUNCHERS]);
  let loading = $state(false);
  let loaded = $state(false);
  let error = $state<string | null>(null);
  let unlisten: UnlistenFn | null = null;
  let initPromise: Promise<void> | null = null;
  let reloadInFlight: Promise<LauncherDescriptor[]> | null = null;

  const terminalLaunchers = $derived(descriptors.filter((d) => d.supportsTerminal));
  const maviLaunchers = $derived(descriptors.filter((d) => d.supportsMavi));
  const customLaunchers = $derived(descriptors.filter((d) => !d.isBuiltin));
  const byIdMap = $derived(new Map(descriptors.map((d) => [d.id, d] as const)));

  async function reload(): Promise<LauncherDescriptor[]> {
    if (!canUseIpc()) {
      loaded = true;
      return descriptors;
    }
    if (reloadInFlight) return reloadInFlight;
    loading = true;
    error = null;
    const run = fetchCatalog()
      .then((next) => {
        if (Array.isArray(next) && next.length > 0) {
          descriptors = next;
        }
        loaded = true;
        return descriptors;
      })
      .catch((err) => {
        error = err instanceof Error ? err.message : String(err);
        return descriptors;
      })
      .finally(() => {
        loading = false;
        if (reloadInFlight === run) reloadInFlight = null;
      });
    reloadInFlight = run;
    return run;
  }

  function init(): Promise<void> {
    if (initPromise) return initPromise;
    initPromise = (async () => {
      if (!canUseIpc()) {
        loaded = true;
        return;
      }
      if (!unlisten) {
        try {
          unlisten = await subscribe(() => {
            void reload();
          });
        } catch {
          // Non-fatal in headless or test environments without event listeners.
        }
      }
      await reload();
    })();
    return initPromise;
  }

  function dispose() {
    if (unlisten) {
      unlisten();
      unlisten = null;
    }
    initPromise = null;
  }

  function byId(id: string | null | undefined): LauncherDescriptor | undefined {
    if (!id) return undefined;
    return byIdMap.get(id);
  }

  function labelFor(id: string | null | undefined): string {
    if (!id) return "Shell";
    if (id === "browser" || id === "file") return STATIC_NON_PROCESS_LABELS[id];
    const match = byIdMap.get(id);
    if (match) return match.label;
    return id;
  }

  function iconFor(id: string | null | undefined): LauncherIconSpec {
    if (!id) return LAUNCHER_ICONS.shell;
    if (Object.prototype.hasOwnProperty.call(LAUNCHER_ICONS, id)) {
      return LAUNCHER_ICONS[id as TabKind];
    }
    if (byIdMap.has(id)) {
      return CUSTOM_LAUNCHER_ICON;
    }
    return CUSTOM_LAUNCHER_ICON;
  }

  return {
    get all(): readonly LauncherDescriptor[] {
      return descriptors;
    },
    get terminalLaunchers(): readonly LauncherDescriptor[] {
      return terminalLaunchers;
    },
    get maviLaunchers(): readonly LauncherDescriptor[] {
      return maviLaunchers;
    },
    get customLaunchers(): readonly LauncherDescriptor[] {
      return customLaunchers;
    },
    get loading(): boolean {
      return loading;
    },
    get loaded(): boolean {
      return loaded;
    },
    get error(): string | null {
      return error;
    },
    byId,
    labelFor,
    iconFor,
    reload,
    init,
    dispose,
  };
}

export const launcherRegistry = createLauncherRegistry();

// Auto-initialize once in browser/Tauri runtime so every surface receives
// live `custom-launchers-changed` updates without manual bootstrapping.
if (typeof window !== "undefined" && isTauri()) {
  void launcherRegistry.init();
}
