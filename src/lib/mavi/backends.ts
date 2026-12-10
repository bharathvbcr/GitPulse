/**
 * Backend identity metadata and cached ACP custom launcher profiles shared
 * across Mavi's composer, rail, and pane header.
 */
import { writable, type Readable } from "svelte/store";
import { listCustomLaunchers, type CustomLauncherProfile } from "../settings/platformOps";
import type { TabKind } from "../terminal/tabs";
import type { MaviBackend } from "./types";

export function isMaviBackend(value: unknown): value is MaviBackend {
  return value === "claude" || value === "codex" || value === "acp";
}

export function backendIconKind(backend: MaviBackend): TabKind {
  switch (backend) {
    case "codex":
      return "codex";
    case "acp":
      return "shell";
    default:
      return "claude";
  }
}

export function backendFullLabel(backend: MaviBackend): string {
  switch (backend) {
    case "codex":
      return "Codex";
    case "acp":
      return "ACP";
    default:
      return "Claude Code";
  }
}

export function backendShortLabel(
  backend: MaviBackend,
  launcherId?: string | null,
  profiles?: readonly CustomLauncherProfile[],
): string {
  if (backend === "codex") return "Codex";
  if (backend === "acp") {
    const id = launcherId?.trim();
    if (id && profiles?.length) {
      const found = profiles.find((p) => p.id === id);
      if (found?.label.trim()) return found.label.trim();
    }
    return id || "ACP";
  }
  return "Claude";
}

export function backendBadgeTone(backend: MaviBackend): "neutral" | "accent" | "warn" {
  switch (backend) {
    case "codex":
      return "accent";
    case "acp":
      return "warn";
    default:
      return "neutral";
  }
}

export interface AcpProfilesState {
  status: "idle" | "loading" | "ready" | "failed";
  profiles: CustomLauncherProfile[];
  error: string | null;
}

const initialState: AcpProfilesState = { status: "idle", profiles: [], error: null };
const store = writable<AcpProfilesState>(initialState);
let snapshot: AcpProfilesState = initialState;
store.subscribe((value) => {
  snapshot = value;
});

let inFlight: Promise<AcpProfilesState> | null = null;

export const acpLauncherProfiles: Readable<AcpProfilesState> = { subscribe: store.subscribe };

/**
 * Loads custom launchers from `tools.json` and filters to `mode === "acp"`.
 * Concurrent calls share one request; previous profiles stay visible while refreshing.
 */
export function loadAcpLauncherProfiles(refresh = false): Promise<AcpProfilesState> {
  if (inFlight) return inFlight;
  if (!refresh && snapshot.status === "ready") return Promise.resolve(snapshot);
  const previous = snapshot.profiles;
  store.set({ status: "loading", profiles: previous, error: null });
  inFlight = listCustomLaunchers()
    .then((all): AcpProfilesState => {
      const profiles = Array.isArray(all) ? all.filter((p) => p && p.mode === "acp") : [];
      return { status: "ready", profiles, error: null };
    })
    .catch((err: unknown): AcpProfilesState => ({
      status: "failed",
      profiles: previous,
      error: err instanceof Error ? err.message : String(err),
    }))
    .then((next) => {
      store.set(next);
      return next;
    })
    .finally(() => {
      inFlight = null;
    });
  return inFlight;
}

export function resetAcpLauncherProfilesForTests(): void {
  inFlight = null;
  store.set(initialState);
}
