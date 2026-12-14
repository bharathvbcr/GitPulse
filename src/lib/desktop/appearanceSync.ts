/**
 * Single Rust-backed appearance sync bridge (`waylode:appearance-changed`).
 *
 * Mirrors `src-tauri/src/desktop/appearance.rs` wire types 1:1. Every Tauri
 * webview (`main`, `PopoutShell`, `StatusApp`) hydrates from
 * `cmd_get_appearance` and subscribes to `waylode:appearance-changed` with
 * monotonic `seq` ordering so stale IPC replies never overwrite newer events.
 * Outside Tauri (browser tests), every function is a safe no-op.
 */
import { isTauri } from "../platform";

export const APPEARANCE_CHANGED_EVENT = "waylode:appearance-changed";

/** Mirrors `src-tauri/src/desktop/appearance.rs::AppearanceSnapshot`. */
export interface AppearanceSnapshot {
  readonly themePreference: string;
  readonly resolvedTheme: string;
  readonly appearanceJson?: string;
  readonly seq: number;
}

/** Mirrors `src-tauri/src/desktop/appearance.rs::AppearanceUpdate`. */
export interface AppearanceUpdate {
  readonly themePreference?: string;
  readonly resolvedTheme?: string;
  readonly appearanceJson?: string;
}

export function isAppearanceSnapshot(value: unknown): value is AppearanceSnapshot {
  if (typeof value !== "object" || value === null) return false;
  const raw = value as Record<string, unknown>;
  return (
    (raw.themePreference === "system" ||
      raw.themePreference === "light" ||
      raw.themePreference === "dark") &&
    (raw.resolvedTheme === "light" || raw.resolvedTheme === "dark") &&
    (raw.appearanceJson === undefined || typeof raw.appearanceJson === "string") &&
    typeof raw.seq === "number" &&
    Number.isFinite(raw.seq)
  );
}

export async function fetchAppearanceSnapshot(): Promise<AppearanceSnapshot | null> {
  if (!isTauri()) return null;
  try {
    const { invoke } = await import("../ipc/invoke");
    const raw = await invoke<AppearanceSnapshot>("cmd_get_appearance");
    return isAppearanceSnapshot(raw) ? raw : null;
  } catch {
    return null;
  }
}

export async function pushAppearanceUpdate(
  update: AppearanceUpdate,
): Promise<AppearanceSnapshot | null> {
  if (!isTauri()) return null;
  try {
    const { invoke } = await import("../ipc/invoke");
    const raw = await invoke<AppearanceSnapshot>("cmd_set_appearance", { update });
    return isAppearanceSnapshot(raw) ? raw : null;
  } catch {
    return null;
  }
}

/**
 * Hydrates from Rust and subscribes to `waylode:appearance-changed`, ignoring
 * out-of-order snapshots via `seq`. Returns a stop function.
 */
export function subscribeAppearance(
  onSnapshot: (snapshot: AppearanceSnapshot) => void,
): () => void {
  if (!isTauri()) return () => {};
  let disposed = false;
  let lastSeq = 0;
  let unlisten: (() => void) | null = null;

  const deliver = (snapshot: AppearanceSnapshot | null) => {
    if (disposed || !snapshot || snapshot.seq <= lastSeq) return;
    lastSeq = snapshot.seq;
    onSnapshot(snapshot);
  };

  void import("@tauri-apps/api/event")
    .then(({ listen }) =>
      listen<AppearanceSnapshot>(APPEARANCE_CHANGED_EVENT, ({ payload }) => {
        if (isAppearanceSnapshot(payload)) deliver(payload);
      }),
    )
    .then((stop) => {
      if (disposed) stop();
      else unlisten = stop;
    })
    .catch(() => {});

  void fetchAppearanceSnapshot().then((snapshot) => deliver(snapshot));

  return () => {
    disposed = true;
    unlisten?.();
    unlisten = null;
  };
}
