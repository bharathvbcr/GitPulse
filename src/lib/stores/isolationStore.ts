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
  IsolationPolicy,
  IsolationPosture,
  ReconcileReport,
  WorktreeIsolationPolicy,
} from "../isolation/types";

export const DEFAULT_WORKTREE_ISOLATION_POLICY: WorktreeIsolationPolicy = "isolate_when_busy";

const WORKTREE_POLICY_STORAGE_KEY = "waylode.isolation.worktreePolicy";

function isWorktreeIsolationPolicy(value: unknown): value is WorktreeIsolationPolicy {
  return (
    value === "always_isolate" ||
    value === "isolate_when_busy" ||
    value === "main_checkout"
  );
}

function readStoredWorktreeIsolation(): WorktreeIsolationPolicy {
  try {
    if (typeof localStorage === "undefined") return DEFAULT_WORKTREE_ISOLATION_POLICY;
    const raw = localStorage.getItem(WORKTREE_POLICY_STORAGE_KEY);
    return isWorktreeIsolationPolicy(raw) ? raw : DEFAULT_WORKTREE_ISOLATION_POLICY;
  } catch {
    return DEFAULT_WORKTREE_ISOLATION_POLICY;
  }
}

function writeStoredWorktreeIsolation(next: WorktreeIsolationPolicy): void {
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(WORKTREE_POLICY_STORAGE_KEY, next);
    }
  } catch {
    // Storage unavailable (private/headless mode); keep in-memory state.
  }
}

/**
 * Resolves the effective worktree isolation policy after applying any active
 * enterprise or local isolation floor (`min_posture`). Mirrors the Rust backend
 * (`terminal_launch::effective_dock_worktree_policy`):
 * - `container` floor always requires isolated worktrees (`always_isolate`).
 * - `contained` floor upgrades `main_checkout` to `isolate_when_busy`.
 */
export function effectiveWorktreeIsolation(
  requested: WorktreeIsolationPolicy,
  floor: EnterprisePostureFloor | null,
): WorktreeIsolationPolicy {
  if (!floor) return requested;
  if (floor.min_posture === "container") return "always_isolate";
  if (floor.min_posture === "contained" && requested === "main_checkout") {
    return "isolate_when_busy";
  }
  return requested;
}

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
  savedWorktreeIsolation: WorktreeIsolationPolicy;
  worktreeIsolation: WorktreeIsolationPolicy;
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
  savedWorktreeIsolation: readStoredWorktreeIsolation(),
  worktreeIsolation: readStoredWorktreeIsolation(),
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
  writeStoredWorktreeIsolation(DEFAULT_WORKTREE_ISOLATION_POLICY);
  store.set({
    ...INITIAL_STATE,
    savedWorktreeIsolation: DEFAULT_WORKTREE_ISOLATION_POLICY,
    worktreeIsolation: DEFAULT_WORKTREE_ISOLATION_POLICY,
  });
}

export function setWorktreeIsolation(next: WorktreeIsolationPolicy): WorktreeIsolationPolicy {
  writeStoredWorktreeIsolation(next);
  let effective = next;
  store.update((s) => {
    effective = effectiveWorktreeIsolation(next, s.floor);
    return {
      ...s,
      savedWorktreeIsolation: next,
      worktreeIsolation: effective,
    };
  });
  return effective;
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
    store.update((s) => {
      const floor = enforced.floor ?? null;
      return {
        ...s,
        savedPolicy: enforced.saved_policy ?? effectiveOnly,
        policy: enforced.policy ?? effectiveOnly,
        worktreeIsolation: effectiveWorktreeIsolation(s.savedWorktreeIsolation, floor),
        floor,
        trustLevel: enforced.trust_level ?? "none",
        orgId: enforced.org_id ?? null,
        violations: enforced.violations ?? [],
        backends,
        loading: false,
      };
    });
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
    store.update((s) => {
      const floor = result.floor ?? null;
      return {
        ...s,
        savedPolicy: result.saved_policy,
        policy: result.policy,
        worktreeIsolation: effectiveWorktreeIsolation(s.savedWorktreeIsolation, floor),
        floor,
        trustLevel: result.trust_level ?? "none",
        orgId: result.org_id ?? null,
        violations: result.violations ?? [],
        saving: false,
      };
    });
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
