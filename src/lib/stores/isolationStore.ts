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
  SecurityPreset,
  SecurityPresetDescriptor,
} from "../isolation/types";

export const DEFAULT_AGENT_ALLOWED_DOMAINS: readonly string[] = [
  "api.anthropic.com",
  "api.openai.com",
  "api.x.ai",
  "generativelanguage.googleapis.com",
  "github.com",
  "api.github.com",
  "registry.npmjs.org",
  "crates.io",
  "index.crates.io",
  "static.crates.io",
  "pypi.org",
  "files.pythonhosted.org",
];

const DEFAULT_LIMITS = {
  memory_mib: 4096,
  cpus: 4,
  pids_limit: 512,
};

export const STANDARD_LOCAL_POLICY: IsolationPolicy = {
  posture: "contained",
  runtime: "auto",
  egress: {
    mode: "allowlist",
    allowed_domains: [...DEFAULT_AGENT_ALLOWED_DOMAINS],
    deny_raw_ips: true,
    inject_credential_origins: [],
    credential_bindings: [],
  },
  limits: { ...DEFAULT_LIMITS },
  deny_read: [],
  deny_write: [],
  writable_roots: [],
  allow_devcontainer: false,
  break_glass_devcontainer: false,
};

export const STRICT_ENTERPRISE_POLICY: IsolationPolicy = {
  posture: "container",
  runtime: "auto",
  egress: {
    mode: "allowlist",
    allowed_domains: [...DEFAULT_AGENT_ALLOWED_DOMAINS],
    deny_raw_ips: true,
    inject_credential_origins: [],
    credential_bindings: [],
  },
  limits: { ...DEFAULT_LIMITS },
  deny_read: [],
  deny_write: [],
  writable_roots: [],
  allow_devcontainer: false,
  break_glass_devcontainer: false,
};

export const LEGACY_NATIVE_POLICY: IsolationPolicy = {
  posture: "native",
  runtime: "auto",
  egress: {
    mode: "open",
    allowed_domains: [],
    deny_raw_ips: true,
    inject_credential_origins: [],
    credential_bindings: [],
  },
  limits: { ...DEFAULT_LIMITS },
  deny_read: [],
  deny_write: [],
  writable_roots: [],
  allow_devcontainer: false,
  break_glass_devcontainer: false,
};

/** Safe default for new workspaces (`Standard Local`). Saved policies on disk are never overwritten on upgrade. */
export const DEFAULT_ISOLATION_POLICY: IsolationPolicy = STANDARD_LOCAL_POLICY;

export const SECURITY_PRESETS: readonly SecurityPresetDescriptor[] = [
  {
    id: "standard_local",
    name: "Standard Local",
    tagline: "Recommended · Contained sandbox + default allowlist",
    description:
      "Runs agents inside provider-first sandboxes or Waylode OS sandboxes (Seatbelt/bwrap) with the standard model & package registry egress allowlist. Works offline with zero sign-in.",
    offline_capable: true,
    policy: STANDARD_LOCAL_POLICY,
  },
  {
    id: "strict_enterprise",
    name: "Strict Enterprise",
    tagline: "Container isolation + allowlist · Org floor ready",
    description:
      "Requires ephemeral OCI container or Apple microVM isolation with egress allowlisting and optional signed Enterprise floor enforcement. Managed runs fail closed with a containerized terminal fallback.",
    offline_capable: true,
    policy: STRICT_ENTERPRISE_POLICY,
  },
  {
    id: "legacy_native",
    name: "Legacy Native",
    tagline: "Direct host execution · Open network",
    description:
      "Runs agents directly on the host with Waylode repository trust, command, and hook gates only. Switching down to Legacy Native requires an OS confirmation dialog.",
    offline_capable: true,
    policy: LEGACY_NATIVE_POLICY,
  },
];

export function detectSecurityPreset(policy: IsolationPolicy): SecurityPreset | null {
  if (policy.posture === "contained" && policy.egress.mode === "allowlist") {
    return "standard_local";
  }
  if (
    policy.posture === "container" &&
    (policy.egress.mode === "allowlist" || policy.egress.mode === "deny_all")
  ) {
    return "strict_enterprise";
  }
  if (policy.posture === "native" && policy.egress.mode === "open") {
    return "legacy_native";
  }
  return null;
}

export function presetPolicyFor(preset: SecurityPreset): IsolationPolicy {
  const found = SECURITY_PRESETS.find((p) => p.id === preset);
  return found ? structuredClone(found.policy) : structuredClone(STANDARD_LOCAL_POLICY);
}

export interface IsolationStoreState {
  savedPolicy: IsolationPolicy;
  policy: IsolationPolicy;
  presets: readonly SecurityPresetDescriptor[];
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
  presets: SECURITY_PRESETS,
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
    const [effectiveOnly, enforced, backends, presets] = await Promise.all([
      invoke<IsolationPolicy>("cmd_isolation_get_policy"),
      invoke<EnforcedIsolationPolicy>("cmd_isolation_enforce_floor", {
        requested: null,
      }),
      invoke<BackendProbe[]>("cmd_isolation_probe_backends"),
      invoke<SecurityPresetDescriptor[]>("cmd_isolation_list_presets").catch(
        () => SECURITY_PRESETS,
      ),
    ]);
    store.update((s) => ({
      ...s,
      savedPolicy: enforced.saved_policy ?? effectiveOnly,
      policy: enforced.policy ?? effectiveOnly,
      presets: presets.length > 0 ? presets : SECURITY_PRESETS,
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

/**
 * Applies a curated security preset (`standard_local`, `strict_enterprise`,
 * or `legacy_native`). Downgrading to `legacy_native` or widening egress
 * routes through the Rust-owned OS confirmation dialog.
 */
export async function applySecurityPreset(
  preset: SecurityPreset,
): Promise<EnforcedIsolationPolicy | null> {
  if (!isTauri()) {
    const next = presetPolicyFor(preset);
    store.update((s) => ({ ...s, savedPolicy: next, policy: next, error: null }));
    return null;
  }
  store.update((s) => ({ ...s, saving: true, error: null }));
  try {
    const result = await invoke<EnforcedIsolationPolicy>("cmd_isolation_apply_preset", {
      preset,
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

/**
 * Imports and verifies a signed organization enterprise floor bundle from disk.
 * Verification happens in Rust via `ed25519_dalek` before persisting.
 */
export async function importOrgFloorBundle(
  bundlePath: string,
  pubkeyPath: string,
  keyId?: string | null,
): Promise<EnforcedIsolationPolicy | null> {
  if (!isTauri()) {
    store.update((s) => ({
      ...s,
      error: "Org floor bundle import requires the Waylode desktop runtime.",
    }));
    return null;
  }
  store.update((s) => ({ ...s, saving: true, error: null }));
  try {
    const result = await invoke<EnforcedIsolationPolicy>("cmd_isolation_import_org_floor", {
      bundlePath,
      pubkeyPath,
      keyId: keyId ?? null,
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
