// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable, type Readable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import type {
  BackendProbe,
  ContainerRuntimeKind,
  DevcontainerAudit,
  EgressAuditEntry,
  EgressMode,
  EnforcedIsolationPolicy,
  EnterprisePostureFloor,
  FloorTrustLevel,
  FloorViolation,
  GitSigningSettings,
  IsolationPolicy,
  IsolationPosture,
  ReconcileReport,
  SigningAuditEntry,
} from "../isolation/types";
import type { ResolvedRepo } from "../repos/storeTypes";

export const DEFAULT_ISOLATION_POLICY: IsolationPolicy = {
  posture: "native",
  runtime: "auto",
  egress: {
    mode: "open",
    allowed_domains: [],
    deny_raw_ips: true,
    inject_credential_origins: [],
    credential_bindings: [],
  },
  limits: {
    memory_mib: 4096,
    cpus: 4,
    pids_limit: 512,
  },
  deny_read: [],
  deny_write: [],
  writable_roots: [],
  allow_devcontainer: false,
  break_glass_devcontainer: false,
};

export interface IsolationStoreState {
  savedPolicy: IsolationPolicy;
  policy: IsolationPolicy;
  floor: EnterprisePostureFloor | null;
  trustLevel: FloorTrustLevel;
  orgId: string | null;
  violations: FloorViolation[];
  backends: BackendProbe[];
  devcontainerAudit: DevcontainerAudit | null;
  egressLog: EgressAuditEntry[];
  /** Why the egress log could not be read; an empty log is not the same answer. */
  egressLogError: string | null;
  signingLog: SigningAuditEntry[];
  signingLogError: string | null;
  lastReconcileSummary: string | null;
  /** True once the policy and its floor were read; until then `policy` is a default. */
  loaded: boolean;
  /** Why the policy or its floor could not be read. The level in force is unknown while set. */
  loadError: string | null;
  loading: boolean;
  saving: boolean;
  probing: boolean;
  auditing: boolean;
  error: string | null;
}

const INITIAL_STATE: IsolationStoreState = {
  savedPolicy: DEFAULT_ISOLATION_POLICY,
  policy: DEFAULT_ISOLATION_POLICY,
  floor: null,
  trustLevel: "none",
  orgId: null,
  violations: [],
  backends: [],
  devcontainerAudit: null,
  egressLog: [],
  egressLogError: null,
  signingLog: [],
  signingLogError: null,
  lastReconcileSummary: null,
  loaded: false,
  loadError: null,
  loading: false,
  saving: false,
  probing: false,
  auditing: false,
  error: null,
};

const store = writable<IsolationStoreState>(INITIAL_STATE);

export const isolationStore: Readable<IsolationStoreState> = {
  subscribe: store.subscribe,
};

export function resetIsolationStore(): void {
  store.set(INITIAL_STATE);
}


export async function loadIsolationState(repoPath?: string | null): Promise<void> {
  if (!isTauri()) return;
  store.update((s) => ({ ...s, loading: true, error: null }));
  // A failed probe says nothing about the policy, so it is not a load failure.
  const probed = probeIsolationBackends();
  try {
    const [effectiveOnly, enforced] = await Promise.all([
      invoke<IsolationPolicy>("cmd_isolation_get_policy"),
      invoke<EnforcedIsolationPolicy>("cmd_isolation_enforce_floor", {
        requested: null,
      }),
    ]);
    store.update((s) => ({
      ...s,
      savedPolicy: enforced.saved_policy ?? effectiveOnly,
      policy: enforced.policy ?? effectiveOnly,
      floor: enforced.floor ?? null,
      trustLevel: enforced.trust_level ?? "none",
      orgId: enforced.org_id ?? null,
      violations: enforced.violations ?? [],
      loaded: true,
      loadError: null,
      loading: false,
    }));
    await probed;
    if (repoPath && repoPath.trim().length > 0) {
      await auditDevcontainer(repoPath);
    }
  } catch (err) {
    store.update((s) => ({
      ...s,
      loaded: false,
      loading: false,
      loadError: err instanceof Error ? err.message : String(err),
    }));
    await probed;
  }
}

export async function probeIsolationBackends(): Promise<BackendProbe[]> {
  if (!isTauri()) return [];
  store.update((s) => ({ ...s, probing: true, error: null }));
  try {
    const backends = await invoke<BackendProbe[]>("cmd_isolation_probe_backends");
    store.update((s) => ({ ...s, backends, probing: false }));
    return backends;
  } catch (err) {
    store.update((s) => ({
      ...s,
      probing: false,
      error: err instanceof Error ? err.message : String(err),
    }));
    return [];
  }
}

/**
 * Saves `next`. A change that weakens the saved policy is confirmed by a
 * dialog the OS draws from Rust, which page script cannot answer; when it is
 * refused the saved policy is unchanged and the store keeps showing it.
 */
export async function saveIsolationPolicy(
  next: IsolationPolicy,
): Promise<EnforcedIsolationPolicy | null> {
  if (!isTauri()) {
    store.update((s) => ({ ...s, savedPolicy: next, policy: next }));
    return null;
  }
  // `next` was built from `savedPolicy`, which is only a default when the read
  // failed: saving it would replace settings nobody has seen.
  if (get(store).loadError !== null) {
    store.update((s) => ({
      ...s,
      error: "Couldn't read the current isolation settings, so nothing was changed.",
    }));
    return null;
  }
  store.update((s) => ({ ...s, saving: true, error: null }));
  try {
    const result = await invoke<EnforcedIsolationPolicy>("cmd_isolation_set_policy", {
      policy: next,
    });
    store.update((s) => ({
      ...s,
      savedPolicy: result.saved_policy,
      policy: result.policy,
      floor: result.floor ?? null,
      trustLevel: result.trust_level ?? "none",
      orgId: result.org_id ?? null,
      violations: result.violations ?? [],
      saving: false,
    }));
    return result;
  } catch (err) {
    store.update((s) => ({
      ...s,
      saving: false,
      error: err instanceof Error ? err.message : String(err),
    }));
    return null;
  }
}

/** The person's global git signing settings; null when they could not be read. */
export async function readGitSigningSettings(): Promise<GitSigningSettings | null> {
  if (!isTauri()) return null;
  store.update((s) => ({ ...s, error: null }));
  try {
    return await invoke<GitSigningSettings>("cmd_isolation_signing_settings");
  } catch (err) {
    store.update((s) => ({
      ...s,
      error: err instanceof Error ? err.message : String(err),
    }));
    return null;
  }
}

/** The Git directory every worktree of `repoPath`'s repository shares; null when it could not be read. */
export async function readRepoCommonDir(repoPath: string): Promise<string | null> {
  if (!isTauri()) return null;
  try {
    const resolved = await invoke<ResolvedRepo>("cmd_resolve_repo", { repoPath });
    return resolved.common_dir ?? null;
  } catch (err) {
    store.update((s) => ({
      ...s,
      error: err instanceof Error ? err.message : String(err),
    }));
    return null;
  }
}

export async function setIsolationPosture(
  posture: IsolationPosture,
): Promise<EnforcedIsolationPolicy | null> {
  const saved = get(store).savedPolicy;
  return saveIsolationPolicy({ ...saved, posture });
}

export async function setContainerRuntime(runtime: ContainerRuntimeKind): Promise<void> {
  const saved = get(store).savedPolicy;
  await saveIsolationPolicy({ ...saved, runtime });
}

export async function setEgressMode(mode: EgressMode): Promise<EnforcedIsolationPolicy | null> {
  const saved = get(store).savedPolicy;
  return saveIsolationPolicy({
    ...saved,
    egress: { ...saved.egress, mode },
  });
}

export async function auditDevcontainer(
  repoPath: string,
  strict?: boolean,
): Promise<DevcontainerAudit | null> {
  if (!isTauri() || !repoPath.trim()) return null;
  store.update((s) => ({ ...s, auditing: true, error: null }));
  try {
    const audit = await invoke<DevcontainerAudit>("cmd_isolation_audit_devcontainer", {
      repoPath,
      strict: strict ?? null,
    });
    store.update((s) => ({ ...s, devcontainerAudit: audit, auditing: false }));
    return audit;
  } catch (err) {
    store.update((s) => ({
      ...s,
      auditing: false,
      error: err instanceof Error ? err.message : String(err),
    }));
    return null;
  }
}

export async function reconcileContainerLanes(confirmEmpty = false): Promise<ReconcileReport | null> {
  if (!isTauri()) return null;
  store.update((s) => ({ ...s, error: null }));
  try {
    const report = await invoke<ReconcileReport>("cmd_isolation_reconcile_lanes", {
      confirmEmpty,
    });
    const summary = `Reconciled (${report.boot_id}): removed ${report.removed.length}, kept ${report.kept.length}${report.errors.length > 0 ? `, errors: ${report.errors.length}` : ""}`;
    store.update((s) => ({ ...s, lastReconcileSummary: summary }));
    return report;
  } catch (err) {
    store.update((s) => ({
      ...s,
      error: err instanceof Error ? err.message : String(err),
    }));
    return null;
  }
}

export async function loadEgressAuditLog(limit = 50): Promise<EgressAuditEntry[]> {
  if (!isTauri()) return [];
  store.update((s) => ({ ...s, error: null, egressLogError: null }));
  try {
    const egressLog = await invoke<EgressAuditEntry[]>("cmd_isolation_egress_log", { limit });
    store.update((s) => ({ ...s, egressLog }));
    return egressLog;
  } catch (err) {
    const reason = err instanceof Error ? err.message : String(err);
    store.update((s) => ({ ...s, egressLog: [], error: reason, egressLogError: reason }));
    return [];
  }
}

/** The newest `limit` answers the host gave sandboxed sessions that asked for a signature. */
export async function loadSigningAuditLog(limit = 50): Promise<SigningAuditEntry[]> {
  if (!isTauri()) return [];
  store.update((s) => ({ ...s, signingLogError: null }));
  try {
    const signingLog = await invoke<SigningAuditEntry[]>("cmd_isolation_signing_log", { limit });
    store.update((s) => ({ ...s, signingLog }));
    return signingLog;
  } catch (err) {
    const reason = err instanceof Error ? err.message : String(err);
    store.update((s) => ({ ...s, signingLog: [], signingLogError: reason }));
    return [];
  }
}
