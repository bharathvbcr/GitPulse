import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  DEFAULT_ISOLATION_POLICY,
  DEFAULT_WORKTREE_ISOLATION_POLICY,
  auditDevcontainer,
  effectiveWorktreeIsolation,
  isolationStore,
  loadEgressAuditLog,
  loadIsolationState,
  probeIsolationBackends,
  reconcileContainerLanes,
  resetIsolationStore,
  saveIsolationPolicy,
  setContainerRuntime,
  setEgressMode,
  setIsolationPosture,
  setWorktreeIsolation,
} from "./isolationStore";
import type {
  BackendProbe,
  DevcontainerAudit,
  EgressAuditEntry,
  EnforcedIsolationPolicy,
} from "../isolation/types";

const invokeMock = vi.hoisted(() => vi.fn());

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

vi.mock("../platform", () => ({
  isTauri: () => true,
}));

describe("isolationStore", () => {
  beforeEach(() => {
    invokeMock.mockReset();
    resetIsolationStore();
  });

  it("loads saved vs clamped policy, enterprise trust level, backend probes, and devcontainer audit", async () => {
    const probes: BackendProbe[] = [
      { kind: "docker", available: true, version: "27.1.0", detail: "ready" },
      { kind: "apple_container", available: false, detail: "not installed" },
    ];
    const enforced: EnforcedIsolationPolicy = {
      saved_policy: { ...DEFAULT_ISOLATION_POLICY, posture: "native" },
      policy: { ...DEFAULT_ISOLATION_POLICY, posture: "contained" },
      violations: [
        {
          field: "posture",
          rule: "enterprise.min_posture",
          message: "upgraded to enterprise minimum",
        },
      ],
      floor: {
        min_posture: "contained",
        mandatory_deny_read: ["~/.ssh"],
        allowed_domains_cap: ["api.anthropic.com"],
        allow_break_glass_devcontainer: false,
      },
      trust_level: "enterprise_enforced",
      org_id: "acme",
    };
    const audit: DevcontainerAudit = {
      found: true,
      path: ".devcontainer/devcontainer.json",
      admitted: true,
      findings: [],
      safe_image: "ubuntu:24.04",
      safe_features: [],
    };

    invokeMock.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case "cmd_isolation_get_policy":
          return { ...DEFAULT_ISOLATION_POLICY, posture: "contained" };
        case "cmd_isolation_enforce_floor":
          return enforced;
        case "cmd_isolation_probe_backends":
          return probes;
        case "cmd_isolation_audit_devcontainer":
          return audit;
        default:
          throw new Error(`unexpected command: ${cmd}`);
      }
    });

    await loadIsolationState("/tmp/repo");

    const state = get(isolationStore);
    expect(state.savedPolicy.posture).toBe("native");
    expect(state.policy.posture).toBe("contained");
    expect(state.trustLevel).toBe("enterprise_enforced");
    expect(state.orgId).toBe("acme");
    expect(state.backends).toHaveLength(2);
    expect(state.devcontainerAudit?.admitted).toBe(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_isolation_enforce_floor", {
      requested: null,
    });
  });

  it("keeps saved preference unclamped when updating runtime under an active floor (H7)", async () => {
    invokeMock.mockResolvedValueOnce({
      saved_policy: { ...DEFAULT_ISOLATION_POLICY, posture: "native" },
      policy: { ...DEFAULT_ISOLATION_POLICY, posture: "container" },
      violations: [
        {
          field: "posture",
          rule: "enterprise.min_posture",
          message: "clamped to container",
        },
      ],
      floor: {
        min_posture: "container",
        mandatory_deny_read: [],
        allowed_domains_cap: [],
        allow_break_glass_devcontainer: false,
      },
      trust_level: "local_advisory",
      org_id: "local-org",
    } satisfies EnforcedIsolationPolicy);

    await setIsolationPosture("native");
    expect(invokeMock).toHaveBeenCalledWith("cmd_isolation_set_policy", {
      policy: { ...DEFAULT_ISOLATION_POLICY, posture: "native" },
    });
    expect(get(isolationStore).savedPolicy.posture).toBe("native");
    expect(get(isolationStore).policy.posture).toBe("container");
    expect(get(isolationStore).trustLevel).toBe("local_advisory");

    invokeMock.mockResolvedValueOnce({
      saved_policy: { ...DEFAULT_ISOLATION_POLICY, posture: "native", runtime: "podman" },
      policy: { ...DEFAULT_ISOLATION_POLICY, posture: "container", runtime: "podman" },
      violations: [],
      trust_level: "local_advisory",
    } satisfies EnforcedIsolationPolicy);

    await setContainerRuntime("podman");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_isolation_set_policy", {
      policy: { ...DEFAULT_ISOLATION_POLICY, posture: "native", runtime: "podman" },
    });
  });

  it("sends no confirmation of its own, and keeps the saved policy when Rust refuses (H12)", async () => {
    const strictBase = {
      ...DEFAULT_ISOLATION_POLICY,
      posture: "container" as const,
      egress: { ...DEFAULT_ISOLATION_POLICY.egress, mode: "deny_all" as const },
      deny_read: ["~/.ssh", "~/.aws"],
      deny_write: [".git/hooks"],
      break_glass_devcontainer: false,
    };

    invokeMock.mockResolvedValueOnce({
      saved_policy: { ...strictBase, egress: { ...strictBase.egress, mode: "open" } },
      policy: { ...strictBase, egress: { ...strictBase.egress, mode: "open" } },
      violations: [],
      trust_level: "none",
    } satisfies EnforcedIsolationPolicy);
    await setEgressMode("open");
    expect(invokeMock).toHaveBeenCalledWith("cmd_isolation_set_policy", {
      policy: {
        ...DEFAULT_ISOLATION_POLICY,
        egress: { ...DEFAULT_ISOLATION_POLICY.egress, mode: "open" },
      },
    });
    // The page never carries the decision: whether a weakening is allowed is
    // the native dialog's answer in Rust.
    for (const [, payload] of invokeMock.mock.calls) {
      expect(payload ?? {}).not.toHaveProperty("confirmDowngrade");
    }

    invokeMock.mockResolvedValueOnce({
      saved_policy: { ...DEFAULT_ISOLATION_POLICY, posture: "container" },
      policy: { ...DEFAULT_ISOLATION_POLICY, posture: "container" },
      violations: [],
      trust_level: "none",
    } satisfies EnforcedIsolationPolicy);
    await saveIsolationPolicy({ ...DEFAULT_ISOLATION_POLICY, posture: "container" });

    invokeMock.mockRejectedValueOnce(
      new Error(
        "Isolation settings were not changed: weakening them was not confirmed (posture container -> native)",
      ),
    );
    const failed = await setIsolationPosture("native");
    expect(failed).toBeNull();
    expect(get(isolationStore).error).toContain("was not confirmed");
    expect(get(isolationStore).savedPolicy.posture).toBe("container");

    invokeMock.mockRejectedValueOnce(new Error("host unreachable"));
    expect(await reconcileContainerLanes(false)).toBeNull();
    expect(get(isolationStore).error).toContain("host unreachable");

    invokeMock.mockRejectedValueOnce(new Error("probe timeout"));
    expect(await probeIsolationBackends()).toEqual([]);
    expect(get(isolationStore).error).toContain("probe timeout");

    invokeMock.mockRejectedValueOnce(new Error("audit read error"));
    expect(await auditDevcontainer("/tmp/repo", true)).toBeNull();
    expect(get(isolationStore).error).toContain("audit read error");

    invokeMock.mockRejectedValueOnce(new Error("egress log unavailable"));
    expect(await loadEgressAuditLog(25)).toEqual([]);
    expect(get(isolationStore).error).toContain("egress log unavailable");
  });

  it("reconciles lanes via host TerminalSessions and loads egress audit entries", async () => {
    invokeMock.mockResolvedValueOnce({
      boot_id: "boot-1",
      removed: ["waylode-lane-orphan"],
      kept: ["waylode-lane-live"],
      errors: [],
    });
    await reconcileContainerLanes(true);
    expect(invokeMock).toHaveBeenCalledWith("cmd_isolation_reconcile_lanes", {
      confirmEmpty: true,
    });
    expect(get(isolationStore).lastReconcileSummary).toContain("removed 1, kept 1");

    const logs: EgressAuditEntry[] = [
      {
        timestamp_secs: 1700000000,
        method: "CONNECT",
        target_host: "169.254.169.254",
        target_origin: "https://169.254.169.254",
        decision: "blocked_metadata_ssrf",
        credential_injected: false,
        detail: "metadata IP blocked",
      },
    ];
    invokeMock.mockResolvedValueOnce(logs);
    expect(await loadEgressAuditLog(25)).toEqual(logs);
    expect(get(isolationStore).egressLog).toEqual(logs);
  });

  it("tracks saved worktree isolation policy and clamps effective policy under enterprise floor", async () => {
    expect(get(isolationStore).worktreeIsolation).toBe(DEFAULT_WORKTREE_ISOLATION_POLICY);
    expect(effectiveWorktreeIsolation("main_checkout", null)).toBe("main_checkout");
    expect(
      effectiveWorktreeIsolation("main_checkout", {
        min_posture: "contained",
        mandatory_deny_read: [],
        allowed_domains_cap: [],
        allow_break_glass_devcontainer: false,
      }),
    ).toBe("isolate_when_busy");
    expect(
      effectiveWorktreeIsolation("main_checkout", {
        min_posture: "container",
        mandatory_deny_read: [],
        allowed_domains_cap: [],
        allow_break_glass_devcontainer: false,
      }),
    ).toBe("always_isolate");

    setWorktreeIsolation("main_checkout");
    expect(get(isolationStore).savedWorktreeIsolation).toBe("main_checkout");
    expect(get(isolationStore).worktreeIsolation).toBe("main_checkout");

    invokeMock.mockImplementation(async (cmd: string) => {
      switch (cmd) {
        case "cmd_isolation_get_policy":
          return { ...DEFAULT_ISOLATION_POLICY, posture: "container" };
        case "cmd_isolation_enforce_floor":
          return {
            saved_policy: { ...DEFAULT_ISOLATION_POLICY, posture: "native" },
            policy: { ...DEFAULT_ISOLATION_POLICY, posture: "container" },
            violations: [],
            floor: {
              min_posture: "container",
              mandatory_deny_read: [],
              allowed_domains_cap: [],
              allow_break_glass_devcontainer: false,
            },
            trust_level: "enterprise_enforced",
            org_id: "acme",
          } satisfies EnforcedIsolationPolicy;
        case "cmd_isolation_probe_backends":
          return [];
        case "cmd_isolation_audit_devcontainer":
          return null;
        default:
          throw new Error(`unexpected command: ${cmd}`);
      }
    });

    await loadIsolationState("/tmp/repo");
    expect(get(isolationStore).savedWorktreeIsolation).toBe("main_checkout");
    expect(get(isolationStore).worktreeIsolation).toBe("always_isolate");
  });
});
