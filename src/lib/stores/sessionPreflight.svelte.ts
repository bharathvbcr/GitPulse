/**
 * Shared local session preflight store for Mavi and Terminal Dock.
 *
 * Queries `cmd_session_preflight` per repository, caches results by normalized
 * repository path, deduplicates concurrent reads, and automatically refreshes
 * whenever trust is granted, extended, or revoked anywhere in the app.
 *
 * Advisory UX only: backend trust enforcement in `repository_trust::require`
 * and `mavi::start` remains authoritative.
 */
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { requestRepositoryTrust, type TrustPreview } from "../repos/repositoryTrust";
import { trustExtended, trustGranted, trustRevoked } from "../repos/trustExtension";
import type { InvokeFn } from "./graphStore";

export type PreflightBackend = "claude" | "codex" | "agy" | "acp";

/** Mirrors `session_preflight::PreflightLauncher`. */
export interface PreflightLauncher {
  id: string;
  label: string;
  backend: PreflightBackend | string;
  binary: string;
  installed: boolean;
  resolved_path?: string;
  launcher_id?: string;
  reason?: string;
}

/** Mirrors `session_preflight::SessionPreflight`. */
export interface SessionPreflight {
  repo_path: string;
  trust?: TrustPreview;
  trust_error?: string;
  trusted: boolean;
  launchers: PreflightLauncher[];
  recommended_id?: string;
}

export type PreflightStatus = "idle" | "loading" | "ready" | "error";

export interface PreflightEntry {
  readonly status: PreflightStatus;
  readonly data: SessionPreflight | null;
  readonly error: string | null;
  readonly updatedAt: number;
}

const EMPTY_ENTRY: PreflightEntry = {
  status: "idle",
  data: null,
  error: null,
  updatedAt: 0,
};

function normalizeKey(repoPath: string): string {
  const trimmed = repoPath.trim().replace(/[\\/]+$/, "");
  return isCaseInsensitiveFs() ? trimmed.toLowerCase() : trimmed;
}

export function installedLaunchers(data: SessionPreflight | null | undefined): PreflightLauncher[] {
  if (!data) return [];
  return data.launchers.filter((launcher) => launcher.installed);
}

export function launcherById(
  data: SessionPreflight | null | undefined,
  id: string | null | undefined,
): PreflightLauncher | null {
  if (!data || !id) return null;
  return data.launchers.find((launcher) => launcher.id === id) ?? null;
}

export function launcherByBackend(
  data: SessionPreflight | null | undefined,
  backend: string,
  launcherId?: string | null,
): PreflightLauncher | null {
  if (!data) return null;
  if (backend === "acp" && launcherId) {
    return data.launchers.find((l) => l.backend === "acp" && l.launcher_id === launcherId) ?? null;
  }
  return data.launchers.find((l) => l.backend === backend || l.id === backend) ?? null;
}

/**
 * Picks the best installed runtime: keeps `preferredId` when installed,
 * otherwise falls back to the backend's `recommended_id` or first installed launcher.
 */
export function preferredLauncher(
  data: SessionPreflight | null | undefined,
  preferredId?: string | null,
): PreflightLauncher | null {
  if (!data) return null;
  if (preferredId) {
    const exact = launcherById(data, preferredId);
    if (exact?.installed) return exact;
  }
  if (data.recommended_id) {
    const rec = launcherById(data, data.recommended_id);
    if (rec?.installed) return rec;
  }
  return data.launchers.find((l) => l.installed) ?? null;
}

export interface DockPreflightSummary {
  readonly untrusted: boolean;
  readonly installedCount: number;
  readonly totalCount: number;
  readonly installedNames: readonly string[];
  readonly label: string;
}

export function dockPreflightSummary(data: SessionPreflight | null | undefined): DockPreflightSummary | null {
  if (!data) return null;
  const installed = installedLaunchers(data);
  const installedNames = installed.map((l) => l.label);
  const installedCount = installed.length;
  const totalCount = data.launchers.length;
  const untrusted = !data.trusted;
  const agentPhrase =
    installedCount === 0
      ? "no agents installed"
      : installedCount === 1
        ? "1 agent installed"
        : `${installedCount} agents installed`;
  const label = untrusted ? `Untrusted · ${agentPhrase}` : agentPhrase;
  return {
    untrusted,
    installedCount,
    totalCount,
    installedNames,
    label,
  };
}

export function maviReadinessHeadline(data: SessionPreflight | null | undefined): string {
  if (!data) return "";
  const installed = installedLaunchers(data);
  const names = installed.map((l) => l.label);
  const prefix = data.trust?.scope === "inert" ? "Read-only repository" : "Untrusted repository";
  if (installed.length === 0) {
    return `${prefix} · No local agent CLIs found on PATH`;
  }
  const countLabel = installed.length === 1 ? "1 local agent ready" : `${installed.length} local agents ready`;
  return `${prefix} · ${countLabel} (${names.join(", ")})`;
}

export interface SessionPreflightDeps {
  invokeFn?: InvokeFn;
  requestTrustFn?: typeof requestRepositoryTrust;
  isTauriFn?: () => boolean;
}

export function createSessionPreflightStore(deps: SessionPreflightDeps = {}) {
  let entries = $state<Record<string, PreflightEntry>>({});
  const repoPathsByKey = new Map<string, string>();
  const inFlight = new Map<string, Promise<SessionPreflight | null>>();
  let requestSeq = 0;
  const latestSeq = new Map<string, number>();

  const invokeFn: InvokeFn = deps.invokeFn ?? invoke;
  const requestTrustFn = deps.requestTrustFn ?? requestRepositoryTrust;
  const canInvoke = () => (deps.invokeFn ? true : (deps.isTauriFn ?? isTauri)());

  function matchingKeys(path: string): string[] {
    const opts = { caseInsensitive: isCaseInsensitiveFs() };
    const matched: string[] = [];
    for (const [key, storedPath] of repoPathsByKey.entries()) {
      const dataPath = entries[key]?.data?.repo_path;
      if (
        sameRepo(storedPath, path, opts) ||
        (dataPath && sameRepo(dataPath, path, opts))
      ) {
        matched.push(key);
      }
    }
    const directKey = normalizeKey(path);
    if (directKey && entries[directKey] && !matched.includes(directKey)) {
      matched.push(directKey);
    }
    return matched;
  }

  function read(repoPath: string | null | undefined): PreflightEntry {
    if (!repoPath || !repoPath.trim()) return EMPTY_ENTRY;
    return entries[normalizeKey(repoPath)] ?? EMPTY_ENTRY;
  }

  async function load(
    repoPath: string | null | undefined,
    options: { force?: boolean } = {},
  ): Promise<SessionPreflight | null> {
    if (!repoPath || !repoPath.trim()) return null;
    if (!canInvoke()) return null;
    const trimmed = repoPath.trim();
    const key = normalizeKey(trimmed);
    repoPathsByKey.set(key, trimmed);

    const existing = entries[key];
    if (!options.force && existing?.status === "ready" && existing.data) {
      return existing.data;
    }
    if (!options.force) {
      const active = inFlight.get(key);
      if (active) return active;
    }

    const seq = ++requestSeq;
    latestSeq.set(key, seq);
    entries[key] = {
      status: "loading",
      data: existing?.data ?? null,
      error: null,
      updatedAt: existing?.updatedAt ?? 0,
    };

    const run = invokeFn<SessionPreflight>("cmd_session_preflight", { repoPath: trimmed })
      .then((data) => {
        if (latestSeq.get(key) !== seq) return entries[key]?.data ?? data;
        entries[key] = {
          status: "ready",
          data,
          error: null,
          updatedAt: Date.now(),
        };
        return data;
      })
      .catch((err: unknown) => {
        if (latestSeq.get(key) !== seq) return entries[key]?.data ?? null;
        const message = err instanceof Error ? err.message : String(err);
        entries[key] = {
          status: "error",
          data: existing?.data ?? null,
          error: message,
          updatedAt: Date.now(),
        };
        return null;
      })
      .finally(() => {
        if (inFlight.get(key) === run) {
          inFlight.delete(key);
        }
      });

    inFlight.set(key, run);
    return run;
  }

  function refresh(repoPath?: string | null): Promise<SessionPreflight | null> {
    if (repoPath && repoPath.trim()) {
      return load(repoPath, { force: true });
    }
    const paths = Array.from(repoPathsByKey.values());
    if (paths.length === 0) return Promise.resolve(null);
    return Promise.all(paths.map((p) => load(p, { force: true }))).then((results) => results[0] ?? null);
  }

  function invalidate(repoPath?: string | null): void {
    if (!repoPath) {
      entries = {};
      repoPathsByKey.clear();
      inFlight.clear();
      latestSeq.clear();
      return;
    }
    const keys = matchingKeys(repoPath);
    if (keys.length === 0) return;
    const next = { ...entries };
    for (const key of keys) {
      delete next[key];
      inFlight.delete(key);
    }
    entries = next;
  }

  async function approveTrust(repoPath: string, confirmLabel = "Trust Repository"): Promise<string | null> {
    const approved = await requestTrustFn(repoPath, confirmLabel, invokeFn, { offerExtension: false });
    if (approved) {
      await load(repoPath, { force: true });
      if (normalizeKey(approved) !== normalizeKey(repoPath) && repoPathsByKey.has(normalizeKey(approved))) {
        await load(approved, { force: true });
      }
    }
    return approved;
  }

  function reset(): void {
    entries = {};
    repoPathsByKey.clear();
    inFlight.clear();
    latestSeq.clear();
    requestSeq = 0;
  }

  let lastGrantedCount = 0;
  const unsubGranted = trustGranted.subscribe((event) => {
    if (!event || event.count === lastGrantedCount) return;
    lastGrantedCount = event.count;
    const keys = matchingKeys(event.path);
    for (const key of keys) {
      const target = repoPathsByKey.get(key) ?? event.path;
      void load(target, { force: true });
    }
  });

  let lastExtendedCount = 0;
  const unsubExtended = trustExtended.subscribe((count) => {
    if (count === 0 || count === lastExtendedCount) return;
    lastExtendedCount = count;
    for (const path of repoPathsByKey.values()) {
      void load(path, { force: true });
    }
  });

  let lastRevokedCount = 0;
  const unsubRevoked = trustRevoked.subscribe((event) => {
    if (!event || event.count === lastRevokedCount) return;
    lastRevokedCount = event.count;
    const keys = matchingKeys(event.path);
    for (const key of keys) {
      const target = repoPathsByKey.get(key) ?? event.path;
      void load(target, { force: true });
    }
  });

  function dispose(): void {
    unsubGranted();
    unsubExtended();
    unsubRevoked();
  }

  return {
    get entries() {
      return entries;
    },
    read,
    load,
    refresh,
    invalidate,
    approveTrust,
    reset,
    dispose,
  };
}

export const sessionPreflight = createSessionPreflightStore();
