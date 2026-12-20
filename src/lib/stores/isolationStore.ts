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
  HostResignPushResult,
  IsolationPolicy,
  IsolationPosture,
  ReconcileReport,
} from "../isolation/types";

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
  lastReconcileSummary: string | null;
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
  lastReconcileSummary: null,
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
  try {
    const [effectiveOnly, enforced, backends] = await Promise.all([
      invoke<IsolationPolicy>("cmd_isolation_get_policy"),
      invoke<EnforcedIsolationPolicy>("cmd_isolation_enforce_floor", {
        requested: null,
      }),
      invoke<BackendProbe[]>("cmd_isolation_probe_backends"),
    ]);
    store.update((s) => ({
      ...s,
      savedPolicy: enforced.saved_policy ?? effectiveOnly,
      policy: enforced.policy ?? effectiveOnly,
      floor: enforced.floor ?? null,
      trustLevel: enforced.trust_level ?? "none",
      orgId: enforced.org_id ?? null,
      violations: enforced.violations ?? [],
      backends,
      loading: false,
    }));
    if (repoPath && repoPath.trim().length > 0) {
      await auditDevcontainer(repoPath);
    }
  } catch (err) {
    store.update((s) => ({
      ...s,
      loading: false,
      error: err instanceof Error ? err.message : String(err),
    }));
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
  store.update((s) => ({ ...s, error: null }));
  try {
    const egressLog = await invoke<EgressAuditEntry[]>("cmd_isolation_egress_log", { limit });
    store.update((s) => ({ ...s, egressLog }));
    return egressLog;
  } catch (err) {
    store.update((s) => ({
      ...s,
      error: err instanceof Error ? err.message : String(err),
    }));
    return [];
  }
}

export interface ResignAndPushLaneParams {
  repoPath: string;
  laneBranch: string;
  baseCommit?: string;
  remote?: string;
  remoteBranch?: string;
  signCommits?: boolean;
}

/**
 * Re-signs unsigned lane commits on the host using the user's host Git signing
 * configuration and optionally pushes the lane branch from the host.
 */
export async function resignAndPushLane(
  params: ResignAndPushLaneParams,
): Promise<HostResignPushResult | null> {
  if (!isTauri() || !params.repoPath.trim() || !params.laneBranch.trim()) return null;
  store.update((s) => ({ ...s, error: null }));
  try {
    return await invoke<HostResignPushResult>("cmd_isolation_resign_and_push_lane", {
      repoPath: params.repoPath,
      laneBranch: params.laneBranch,
      baseCommit: params.baseCommit ?? null,
      remote: params.remote ?? null,
      remoteBranch: params.remoteBranch ?? null,
      signCommits: params.signCommits ?? true,
    });
  } catch (err) {
    store.update((s) => ({
      ...s,
      error: err instanceof Error ? err.message : String(err),
    }));
    return null;
  }
}
