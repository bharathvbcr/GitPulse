import { describe, expect, it, vi } from "vitest";
import { createRunnersStore } from "./runnersStore.svelte";
import type {
  ApprovalList,
  CloudVmsConfigView,
  ProvisionBudgetView,
  RunnerSession,
  RunnerStatus,
  RunnerView,
  SnapshotReview,
} from "./client";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeStatus(build = "dev"): RunnerStatus {
  return {
    build,
    primary: true,
    problem: null,
    platform_supported: true,
    multiplexing: true,
    multiplexing_note: null,
    kill_switch_problem: null,
  };
}

function makeRunner(id = "r1"): RunnerView {
  return {
    id,
    alias: `host-${id}`,
    label: `Runner ${id}`,
    origin: "user",
    added_at: "2026-12-09T00:00:00Z",
    target: `user@host-${id}`,
    last_probe: null,
    last_used_at: null,
    sessions: 0,
  };
}

function makeBudget(capCents = 5000): ProvisionBudgetView {
  return {
    cap_set: true,
    monthly_cap_cents: capCents,
    current_spend_cents: 250,
    remaining_cents: capCents - 250,
    vms: [],
  };
}

function makeCloudConfig(overrides: Partial<CloudVmsConfigView> = {}): CloudVmsConfigView {
  return {
    configured: true,
    provider: "aws",
    region: "us-east-1",
    profile: "dev-profile",
    owner_tag: "solo",
    monthly_budget_cap_cents: 5000,
    instance_type: "t3.large",
    idle_destroy_after_s: 3600,
    ...overrides,
  };
}

function makeSession(repoPath: string, id: string): RunnerSession {
  return {
    id,
    runner_id: "r1",
    runner_label: "Runner r1",
    repo_path: repoPath,
    launcher: "claude",
    mode: "ask",
    created_at: "2026-12-09T00:00:00Z",
    head: "abcdef123456",
    state: "active",
    liveness: "alive",
    brought_back: false,
    ungated: false,
    run_id: null,
  };
}

function makeApprovals(count = 0): ApprovalList {
  return {
    approvals: Array.from({ length: count }, (_, idx) => ({
      id: `ap-${idx}`,
      runner_id: "r1",
      runner_label: "Runner r1",
      tier: "host" as const,
      remote_path: "",
      granted_at: "2026-12-09T00:00:00Z",
      last_used_at: "2026-12-09T00:00:00Z",
      expires_at: "2027-03-09T00:00:00Z",
      status: "valid" as const,
      use_mac_signin: false,
      mac_signin_label: null,
      mac_signin_account: null,
    })),
    ended: [],
    refused: 0,
    truncated: false,
    mac_signin_token_saved: true,
    signin_accounts: [],
  };
}

describe("runnersStore", () => {
  it("defers listRunnerApprovals until after primary refreshGlobal settles and guards approvals out-of-order", async () => {
    const statusDef = deferred<RunnerStatus>();
    const approvals1 = deferred<ApprovalList>();
    const approvals2 = deferred<ApprovalList>();
    let approvalsCall = 0;

    const listRunnerApprovals = vi.fn(() => (++approvalsCall === 1 ? approvals1.promise : approvals2.promise));
    const store = createRunnersStore({
      getRunnerStatus: vi.fn(() => statusDef.promise),
      listRunners: vi.fn(async () => [makeRunner("r1")]),
      getProvisionStatus: vi.fn(async () => makeBudget()),
      getCloudVmsConfig: vi.fn(async () => makeCloudConfig()),
      listRunnerApprovals,
    });

    const p = store.refreshGlobal();
    expect(store.loading).toBe(true);
    expect(store.approvalsPending).toBe(true);
    // Approvals must NOT be called before the primary runner data settles.
    expect(listRunnerApprovals).not.toHaveBeenCalled();

    statusDef.resolve(makeStatus("primary"));
    await p;

    expect(store.loading).toBe(false);
    expect(store.globalLoaded).toBe(true);
    expect(listRunnerApprovals).toHaveBeenCalledTimes(1);

    // Trigger a second approvals refresh and resolve out-of-order.
    const secondApprovals = store.refreshApprovals();
    approvals2.resolve(makeApprovals(2));
    await secondApprovals;
    expect(store.approvals?.approvals).toHaveLength(2);
    expect(store.approvalsPending).toBe(false);

    // Late resolution of first approvals call must be discarded.
    approvals1.resolve(makeApprovals(1));
    await Promise.resolve();
    expect(store.approvals?.approvals).toHaveLength(2);
  });

  it("isolates Cloud VM draft edits from background refreshes and surfaces remote config conflicts", async () => {
    let remoteConfig = makeCloudConfig({ profile: "initial", region: "us-east-1", monthly_budget_cap_cents: 5000 });
    const saveCloudVmsConfig = vi.fn(async (input) => ({
      configured: true,
      ...input,
      instance_type: input.instance_type ?? undefined,
      idle_destroy_after_s: input.idle_destroy_after_s ?? undefined,
    }));
    const setProvisionBudget = vi.fn(async (capCents: number) => makeBudget(capCents));

    const store = createRunnersStore({
      getRunnerStatus: vi.fn(async () => makeStatus()),
      listRunners: vi.fn(async () => []),
      getProvisionStatus: vi.fn(async () => makeBudget(remoteConfig.monthly_budget_cap_cents)),
      getCloudVmsConfig: vi.fn(async () => ({ ...remoteConfig })),
      listRunnerApprovals: vi.fn(async () => makeApprovals()),
      saveCloudVmsConfig,
      setProvisionBudget,
    });

    await store.refreshGlobal();
    expect(store.draftCloudConfig.profile).toBe("initial");
    expect(store.draftDirty).toBe(false);
    expect(store.hasRemoteConfigUpdate).toBe(false);

    // User edits draft locally.
    store.updateDraftCloudConfig({ profile: "my-unsaved-profile", budgetCapDollars: "120" });
    expect(store.draftDirty).toBe(true);

    // Background refresh with unchanged remote config preserves draft and does not raise conflict banner.
    await store.refreshGlobal({ force: true });
    expect(store.draftCloudConfig.profile).toBe("my-unsaved-profile");
    expect(store.hasRemoteConfigUpdate).toBe(false);

    // Remote config changes underneath while draft is dirty -> savedCloudConfig updates, draft stays intact, conflict banner flags.
    remoteConfig = makeCloudConfig({ profile: "remote-changed", region: "us-west-2", monthly_budget_cap_cents: 8000 });
    await store.refreshGlobal({ force: true });
    expect(store.savedCloudConfig?.profile).toBe("remote-changed");
    expect(store.draftCloudConfig.profile).toBe("my-unsaved-profile");
    expect(store.draftCloudConfig.budgetCapDollars).toBe("120");
    expect(store.hasRemoteConfigUpdate).toBe(true);

    // Discard restores latest savedCloudConfig and clears conflict flag.
    store.discardDraftCloudConfig();
    expect(store.draftCloudConfig.profile).toBe("remote-changed");
    expect(store.draftCloudConfig.region).toBe("us-west-2");
    expect(store.draftCloudConfig.budgetCapDollars).toBe("80");
    expect(store.draftDirty).toBe(false);
    expect(store.hasRemoteConfigUpdate).toBe(false);

    // Edit again and Save -> persists draft and clears dirty/conflict state.
    store.updateDraftCloudConfig({ profile: "final-profile", budgetCapDollars: "95" });
    const ok = await store.saveCloudConfig();
    expect(ok).toBe(true);
    expect(saveCloudVmsConfig).toHaveBeenCalledWith(
      expect.objectContaining({
        profile: "final-profile",
        monthly_budget_cap_cents: 9500,
      }),
    );
    expect(setProvisionBudget).toHaveBeenCalledWith(9500);
    expect(store.savedCloudConfig?.profile).toBe("final-profile");
    expect(store.draftDirty).toBe(false);
    expect(store.hasRemoteConfigUpdate).toBe(false);

    // Invalid budget cap fails validation without calling IPC.
    store.updateDraftCloudConfig({ budgetCapDollars: "0" });
    expect(await store.saveCloudConfig()).toBe(false);
    expect(store.error).toContain("at least 1");
  });

  it("caches runner sessions per repository with independent generation guards and explicit repoPath mutations", async () => {
    const repoAGen1 = deferred<RunnerSession[]>();
    const repoAGen2 = deferred<RunnerSession[]>();
    const repoBReq = deferred<RunnerSession[]>();

    let aCalls = 0;
    const listRunnerSessions = vi.fn((repo?: string | null) => {
      if (repo === "/repo/a") return ++aCalls === 1 ? repoAGen1.promise : repoAGen2.promise;
      if (repo === "/repo/b") return repoBReq.promise;
      return Promise.resolve([]);
    });

    const review: SnapshotReview = {
      id: "rev-1",
      lane: "lane-1",
      quarantine_ref: "refs/quarantine/1",
      manifest: {
        format_version: 1,
        source_repo_fingerprint: "fp",
        lane: "lane-1",
        base_oid: "111",
        tip_oid: "222",
        created_at: "2026-12-09T00:00:00Z",
        files_changed: 1,
      },
      merge_base: "111",
      files: [],
      files_total: 1,
      files_truncated: false,
    };

    const store = createRunnersStore({
      listRunnerSessions,
      startRunnerSession: vi.fn(async (params) => ({
        session: makeSession(params.repoPath, "started-a"),
        terminal: { id: "term-1", shell: "ssh", cwd: params.repoPath },
      })),
      stopRunnerSession: vi.fn(async () => ({ result: "stopped", detail: "ok" })),
      bringBackRunnerSession: vi.fn(async () => review),
      cleanupRunnerSession: vi.fn(async () => {}),
      reconnectRunnerSession: vi.fn(async () => ({ id: "term-2", shell: "ssh", cwd: "/repo/a" })),
    });

    // Deduplicates concurrent non-forced refreshes for /repo/a.
    const g1a = store.refreshSessions("/repo/a");
    const g1b = store.refreshSessions("/repo/a");
    expect(listRunnerSessions).toHaveBeenCalledTimes(1);
    expect(store.getSessionsSlice("/repo/a").loading).toBe(true);

    // Forced refresh advances generation.
    const g2 = store.refreshSessions("/repo/a", { force: true });
    const b = store.refreshSessions("/repo/b");

    repoAGen2.resolve([makeSession("/repo/a", "fresh-a")]);
    await g2;
    repoBReq.resolve([makeSession("/repo/b", "only-b")]);
    await b;

    // Late gen1 response for /repo/a is ignored.
    repoAGen1.resolve([makeSession("/repo/a", "stale-a")]);
    await Promise.all([g1a, g1b]);

    expect(store.getSessionsSlice("/repo/a").sessions.map((s) => s.id)).toEqual(["fresh-a"]);
    expect(store.getSessionsSlice("/repo/b").sessions.map((s) => s.id)).toEqual(["only-b"]);

    // Session mutations target the explicit repoPath slice.
    const started = await store.startSession({
      repoPath: "/repo/a",
      runnerId: "r1",
      launcher: "claude",
      permissionMode: "ask",
      prompt: "hello",
      signinAccount: null,
    });
    expect(started?.session.id).toBe("started-a");
    expect(store.getSessionsSlice("/repo/a").sessions.map((s) => s.id)).toEqual(["started-a", "fresh-a"]);
    expect(store.getSessionsSlice("/repo/b").sessions.map((s) => s.id)).toEqual(["only-b"]);

    await store.reconnectSession("started-a");
    expect(store.notice).toContain("term-2");

    await store.cleanupSession("/repo/a", "started-a");
    expect(store.getSessionsSlice("/repo/a").sessions.map((s) => s.id)).toEqual(["fresh-a"]);

    await store.bringBackSession("/repo/a", "fresh-a");
    expect(store.getSessionsSlice("/repo/a").lastBringBack?.quarantine_ref).toBe("refs/quarantine/1");
    expect(store.getSessionsSlice("/repo/b").lastBringBack).toBeNull();

    await store.stopSession("/repo/a", "fresh-a");
    expect(store.notice).toContain("stopped");
  });

  it("handles runner lifecycle, approval actions, VM provisioning, and LRU cache eviction", async () => {
    const store = createRunnersStore({
      getRunnerStatus: vi.fn(async () => makeStatus()),
      listRunners: vi.fn(async () => []),
      listRunnerSessions: vi.fn(async () => []),
      getProvisionStatus: vi.fn(async () => makeBudget()),
      getCloudVmsConfig: vi.fn(async () => makeCloudConfig()),
      listRunnerApprovals: vi.fn(async () => makeApprovals(1)),
      addRunner: vi.fn(async () => makeRunner("r2")),
      probeRunner: vi.fn(async () => ({
        at: "2026-12-09T00:00:00Z",
        ready: true,
        checks: [],
        os: "linux",
        arch: "x86_64",
        free_bytes: 1024,
      })),
      removeRunner: vi.fn(async () => {}),
      grantRunnerApproval: vi.fn(async () => makeApprovals(1).approvals[0]!),
      revokeRunnerApproval: vi.fn(async () => {}),
      setRunnerMacSignin: vi.fn(async () => makeApprovals(1).approvals[0]!),
      saveRunnerMacSigninToken: vi.fn(async () => {}),
      removeRunnerMacSigninToken: vi.fn(async () => {}),
      createProvisionedVm: vi.fn(async () => makeRunner("vm1")),
      teardownProvisionedVm: vi.fn(async () => ({
        runner_id: "vm1",
        resource_id: "i-123",
        result: "terminated",
        detail: "done",
      })),
      maxCachedRepos: 2,
    });

    // Validation errors on addRunner
    expect(await store.addRunner("", "", "")).toBeNull();
    expect(store.error).toContain("Host alias");
    expect(await store.addRunner("devbox", "", "bad-key")).toBeNull();
    expect(store.error).toContain("no TOFU");

    const added = await store.addRunner("devbox", "Devbox", "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA");
    expect(added?.id).toBe("r2");
    expect(store.runners).toHaveLength(1);

    await store.probeRunner("r2");
    expect(store.runners[0]?.last_probe?.ready).toBe(true);

    expect(await store.removeRunner("r2")).toBe(true);
    expect(store.runners).toHaveLength(0);

    await store.grantApproval("r1", "host", null);
    await store.revokeApproval("ap-0");
    await store.toggleSignin("ap-0", true, "work");
    await store.toggleSignin("ap-0", false, null);
    await store.saveToken("tok", "work");
    await store.removeToken(null);
    expect(store.approvals?.approvals).toHaveLength(1);

    const vm = await store.provisionVm(
      {
        alias: "vm-a",
        label: "VM A",
        kind: "aws-ec2",
        size: "medium",
        region: "us-east-1",
        idle_destroy_after_s: 3600,
        estimated_hourly_cents: 0,
      },
      "/repo/1",
    );
    expect(vm?.id).toBe("vm1");

    expect(await store.teardownVm("vm1", true, "/repo/1")).toBe(true);

    // LRU cap eviction on sessions cache
    await store.refreshSessions("/repo/2");
    await store.refreshSessions("/repo/3");
    expect(store.cachedSessionsCount).toBe(2);
    expect(store.hasSessionsSlice("/repo/1")).toBe(false);
    expect(store.hasSessionsSlice("/repo/2")).toBe(true);
    expect(store.hasSessionsSlice("/repo/3")).toBe(true);

    store.evict("/repo/2");
    expect(store.hasSessionsSlice("/repo/2")).toBe(false);

    store.setError("custom error");
    expect(store.error).toBe("custom error");
    expect(store.notice).toBeNull();

    store.reset();
    expect(store.cachedSessionsCount).toBe(0);
    expect(store.globalLoaded).toBe(false);
    expect(store.approvalsPending).toBe(true);
  });

  it("handles global/session refresh errors, deduplication, and mutation failures cleanly", async () => {
    const statusDef = deferred<RunnerStatus>();
    const getRunnerStatus = vi.fn(() => statusDef.promise);
    const store = createRunnersStore({
      getRunnerStatus,
      listRunners: vi.fn(async () => []),
      listRunnerSessions: vi.fn(async () => {
        throw new Error("sessions boom");
      }),
      getProvisionStatus: vi.fn(async () => makeBudget()),
      getCloudVmsConfig: vi.fn(async () => makeCloudConfig()),
      listRunnerApprovals: vi.fn(async () => {
        throw new Error("approvals boom");
      }),
      addRunner: vi.fn(async () => {
        throw new Error("add boom");
      }),
      probeRunner: vi.fn(async () => {
        throw new Error("probe boom");
      }),
      removeRunner: vi.fn(async () => {
        throw new Error("remove boom");
      }),
      startRunnerSession: vi.fn(async () => {
        throw new Error("start boom");
      }),
      reconnectRunnerSession: vi.fn(async () => {
        throw new Error("reconnect boom");
      }),
      stopRunnerSession: vi.fn(async () => {
        throw new Error("stop boom");
      }),
      bringBackRunnerSession: vi.fn(async () => {
        throw new Error("bringback boom");
      }),
      cleanupRunnerSession: vi.fn(async () => {
        throw new Error("cleanup boom");
      }),
      grantRunnerApproval: vi.fn(async () => {
        throw new Error("grant boom");
      }),
      saveCloudVmsConfig: vi.fn(async () => {
        throw new Error("save config boom");
      }),
      createProvisionedVm: vi.fn(async () => {
        throw new Error("provision boom");
      }),
      teardownProvisionedVm: vi.fn(async () => {
        throw new Error("teardown boom");
      }),
    });

    // Deduplicates concurrent non-forced refreshGlobal calls.
    const g1 = store.refreshGlobal();
    const g2 = store.refreshGlobal();
    expect(getRunnerStatus).toHaveBeenCalledTimes(1);
    expect(store.syncing).toBe(false);
    statusDef.reject(new Error("status boom"));
    await Promise.all([g1, g2]);
    expect(store.error).toContain("status boom");
    expect(store.status).toBeNull();
    expect(store.budget).toBeNull();
    expect(store.busyId).toBeNull();

    // Failed approvals read sets approvals = null and approvalsPending = false.
    await store.refreshApprovals();
    expect(store.approvals).toBeNull();
    expect(store.approvalsPending).toBe(false);

    // Failed session refresh records slice error.
    await store.refreshSessions("/repo/err");
    expect(store.getSessionsSlice("/repo/err").error).toContain("sessions boom");

    // Mutation validation and failure paths.
    expect(await store.addRunner("devbox", "", "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA")).toBeNull();
    expect(store.error).toContain("add boom");

    await store.probeRunner("r1");
    expect(store.error).toContain("probe boom");

    expect(await store.removeRunner("r1")).toBe(false);
    expect(store.error).toContain("remove boom");

    expect(
      await store.startSession({
        repoPath: null,
        runnerId: "r1",
        launcher: "claude",
        permissionMode: "ask",
        prompt: "",
        signinAccount: null,
      }),
    ).toBeNull();
    expect(store.error).toContain("Open a repository");

    expect(
      await store.startSession({
        repoPath: "/repo/a",
        runnerId: "",
        launcher: "claude",
        permissionMode: "ask",
        prompt: "",
        signinAccount: null,
      }),
    ).toBeNull();
    expect(store.error).toContain("Select a runner");

    expect(
      await store.startSession({
        repoPath: "/repo/a",
        runnerId: "r1",
        launcher: "claude",
        permissionMode: "ask",
        prompt: "",
        signinAccount: null,
      }),
    ).toBeNull();
    expect(store.error).toContain("start boom");

    await store.reconnectSession("s1");
    expect(store.error).toContain("reconnect boom");

    await store.stopSession("/repo/a", "s1");
    expect(store.error).toContain("stop boom");

    await store.bringBackSession("/repo/a", "s1");
    expect(store.error).toContain("bringback boom");

    await store.cleanupSession("/repo/a", "s1");
    expect(store.error).toContain("cleanup boom");

    await store.grantApproval("r1", "host", null);
    expect(store.error).toContain("grant boom");

    expect(await store.saveCloudConfig()).toBe(false);
    expect(store.error).toContain("save config boom");

    expect(
      await store.provisionVm({
        alias: "a",
        label: "l",
        kind: "aws-ec2",
        size: "medium",
        region: "us-east-1",
        idle_destroy_after_s: 3600,
        estimated_hourly_cents: 0,
      }),
    ).toBeNull();
    expect(store.error).toContain("provision boom");

    expect(await store.teardownVm("vm1", true)).toBe(false);
    expect(store.error).toContain("teardown boom");

    // Discarding draft before any saved config falls back to defaults.
    store.updateDraftCloudConfig({ region: "eu-west-1" });
    store.discardDraftCloudConfig();
    expect(store.draftCloudConfig.region).toBe("us-east-1");

    // Invalid idleSeconds validation branch.
    store.updateDraftCloudConfig({ idleSeconds: "10" });
    expect(await store.saveCloudConfig()).toBe(false);
    expect(store.error).toContain("at least 60");

    // Empty evict is a no-op.
    store.evict("   ");
  });

  it("discards stale out-of-order refreshGlobal responses and formats truncated bring-back notices", async () => {
    const gen1Status = deferred<RunnerStatus>();
    const gen2Status = deferred<RunnerStatus>();
    let statusCalls = 0;

    const store = createRunnersStore({
      getRunnerStatus: vi.fn(() => (++statusCalls === 1 ? gen1Status.promise : gen2Status.promise)),
      listRunners: vi.fn(async () => []),
      getProvisionStatus: vi.fn(async () => makeBudget(0)),
      getCloudVmsConfig: vi.fn(async () =>
        makeCloudConfig({
          region: "",
          profile: "",
          owner_tag: "",
          monthly_budget_cap_cents: 0,
          instance_type: undefined,
          idle_destroy_after_s: undefined,
        }),
      ),
      listRunnerApprovals: vi.fn(async () => makeApprovals()),
      listRunnerSessions: vi.fn(async () => []),
      bringBackRunnerSession: vi.fn(async () => ({
        id: "rev-trunc",
        lane: "lane-1",
        quarantine_ref: "refs/quarantine/trunc",
        manifest: {
          format_version: 1,
          source_repo_fingerprint: "fp",
          lane: "lane-1",
          base_oid: "111",
          tip_oid: "222",
          created_at: "2026-12-09T00:00:00Z",
          files_changed: 100,
        },
        merge_base: "111",
        files: [],
        files_total: 100,
        files_truncated: true,
      })),
    });

    const p1 = store.refreshGlobal();
    const p2 = store.refreshGlobal({ force: true });

    gen2Status.resolve(makeStatus("newer"));
    await p2;

    gen1Status.resolve(makeStatus("stale"));
    await p1;

    expect(store.status?.build).toBe("newer");
    expect(store.draftCloudConfig.region).toBe("us-east-1");
    expect(store.draftCloudConfig.budgetCapDollars).toBe("50");

    await store.bringBackSession("/repo/a", "s1");
    expect(store.notice).toContain("(the list shown is partial)");
  });
});
