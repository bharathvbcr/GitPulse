import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  addRunner,
  bringBackRunnerSession,
  checkRunnerTarget,
  cleanupRunnerSession,
  createProvisionedVm,
  discoverRunnerHosts,
  formatCentsUsd,
  formatRunnerBytes,
  getCloudVmsConfig,
  getProvisionStatus,
  getRunnerStatus,
  grantRunnerApproval,
  isApprovalRefusalError,
  isProxyScanRefusal,
  isValidHostCaLineFormat,
  isValidHostPublicKeyFormat,
  listRunnerApprovals,
  parseBudgetCapCents,
  parseHourlyEstimateCents,
  parseWholeNumber,
  prepareAddRunnerInput,
  preflightRunnerAlias,
  probeFindings,
  probeNotice,
  runnerApprovalState,
  tokenSavedLabel,
  truncationNotice,
  type ApprovalList,
  type ApprovalView,
  type ProbeCheck,
  type RunnerProbe,
  listRunnerSessions,
  listRunners,
  probeRunner,
  reconnectRunnerSession,
  removeRunner,
  removeRunnerMacSigninToken,
  revokeRunnerApproval,
  routeAddRunnerHostKey,
  saveCloudVmsConfig,
  saveRunnerMacSigninToken,
  setRunnerMacSignin,
  signinAccountNameError,
  startSigninChoices,
  setProvisionBudget,
  startRunnerSession,
  stopRunnerSession,
  teardownProvisionedVm,
} from "./client";

describe("runners/client — all 17 Wave-2 runner & cloud_vms IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("validates pinned host public key format (two-token and three-token), host CA lines, and formatting helpers", () => {
    // Two-token (<type> <base64> [comment])
    expect(isValidHostPublicKeyFormat("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(isValidHostPublicKeyFormat("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey root@devbox")).toBe(true);
    expect(isValidHostPublicKeyFormat("ecdsa-sha2-nistp256 AAAAE2VjZHNh")).toBe(true);
    expect(isValidHostPublicKeyFormat("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey root@devbox")).toBe(true);
    // Three-token (<host> <type> <base64> [comment]) from ssh-keyscan / known_hosts
    expect(isValidHostPublicKeyFormat("devbox.example.com ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(isValidHostPublicKeyFormat("[devbox.example.com]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh host-comment")).toBe(true);
    expect(isValidHostPublicKeyFormat("  devbox ssh-rsa AAAAB3NzaC1yc2E=\n")).toBe(true);
    expect(isValidHostPublicKeyFormat("10.0.0.1 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(isValidHostPublicKeyFormat("[dev.example]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh comment")).toBe(true);
    expect(isValidHostPublicKeyFormat("devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(isValidHostPublicKeyFormat("[devbox.example.com]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh comment")).toBe(true);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    // Rejections: empty, missing base64, control chars, too long, -cert- types, non-base64, @cert-authority lines
    expect(isValidHostPublicKeyFormat("")).toBe(false);
    expect(isValidHostPublicKeyFormat("ssh-ed25519")).toBe(false);
    expect(isValidHostPublicKeyFormat("devbox ssh-ed25519")).toBe(false);
    expect(isValidHostPublicKeyFormat("rsa-only AAA\nBBB")).toBe(false);
    expect(isValidHostPublicKeyFormat("ssh-ed25519 AAA\nBBB")).toBe(false);
    expect(isValidHostPublicKeyFormat("ssh-ed25519 AAA\tBBB")).toBe(false);
    expect(isValidHostPublicKeyFormat("ssh-ed25519-cert-v01@openssh.com AAAAC3Nza")).toBe(false);
    expect(isValidHostPublicKeyFormat("devbox ssh-ed25519-cert-v01@openssh.com AAAAC3Nza")).toBe(false);
    expect(isValidHostPublicKeyFormat("devbox ecdsa-sha2-nistp256-cert-v01@openssh.com AAAAE2VjZHNh")).toBe(false);
    expect(isValidHostPublicKeyFormat("devbox ssh-ed25519 not-valid!base64")).toBe(false);
    expect(isValidHostPublicKeyFormat(`ssh-ed25519 ${"A".repeat(4096)}`)).toBe(false);
    expect(isValidHostPublicKeyFormat("10.0.0.1 ssh-ed25519-cert-v01@openssh.com AAAAC3Nza")).toBe(false);
    expect(isValidHostPublicKeyFormat("@cert-authority devbox ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostPublicKeyFormat("@cert-authority ssh-ed25519 AAAAC3Nza")).toBe(false);

    // Literal-host @cert-authority lines
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519 AAAAC3Nza")).toBe(true);
    expect(isValidHostCaLineFormat("@cert-authority [dev.example]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh ca-comment")).toBe(true);
    expect(isValidHostCaLineFormat("@cert-authority *.example.com ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority a.example,b.example ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority !devbox ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority |1|hash ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519-cert-v01@openssh.com AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("cert-authority devbox ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519")).toBe(false);

    expect(routeAddRunnerHostKey("   ")).toEqual({ hostPublicKey: null, hostCaLine: null });
    expect(routeAddRunnerHostKey("ssh-ed25519 AAAAC3Nza")).toEqual({
      hostPublicKey: "ssh-ed25519 AAAAC3Nza",
      hostCaLine: null,
    });
    expect(routeAddRunnerHostKey("devbox ssh-ed25519 AAAAC3Nza")).toEqual({
      hostPublicKey: "devbox ssh-ed25519 AAAAC3Nza",
      hostCaLine: null,
    });
    expect(routeAddRunnerHostKey("  @cert-authority devbox ssh-ed25519 AAAAC3Nza  ")).toEqual({
      hostPublicKey: null,
      hostCaLine: "@cert-authority devbox ssh-ed25519 AAAAC3Nza",
    });
    expect(formatCentsUsd(0)).toBe("$0.00");
    expect(formatCentsUsd(2550)).toBe("$25.50");
    expect(formatRunnerBytes(null)).toBe("unknown");
    expect(formatRunnerBytes(2 * 1024 ** 3)).toBe("2.0 GiB");
  });

  it("validates literal-host @cert-authority lines and rejects wildcards, lists, negations, and hashed hosts", () => {
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(
      isValidHostCaLineFormat("@cert-authority [devbox.example.com]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh ca@corp"),
    ).toBe(true);
    expect(isValidHostCaLineFormat("@cert-authority host.internal ssh-rsa AAAAB3NzaC1yc2E=")).toBe(true);
    expect(isValidHostCaLineFormat("@cert-authority host.internal ecdsa-sha2-nistp384 AAAAE2VjZHNh")).toBe(true);
    expect(isValidHostCaLineFormat("@cert-authority host.internal ecdsa-sha2-nistp521 AAAAE2VjZHNh")).toBe(true);

    // Reject wildcards, lists, negations, hashed hosts
    expect(isValidHostCaLineFormat("@cert-authority *.example.com ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority dev?.example.com ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority a.example.com,b.example.com ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority !devbox ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority |1|abc=|def= ssh-ed25519 AAAAC3Nza")).toBe(false);

    // Reject wrong marker, missing tokens, cert/unknown key types, control chars, length > 2048
    expect(isValidHostCaLineFormat("devbox ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@revoked devbox ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519-cert-v01@openssh.com AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-dss AAAAC3Nza")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519 not_base64!")).toBe(false);
    expect(isValidHostCaLineFormat("@cert-authority devbox ssh-ed25519 AAA\nBBB")).toBe(false);
    expect(isValidHostCaLineFormat(`@cert-authority devbox ssh-ed25519 ${"A".repeat(2048)}`)).toBe(false);
  });

  it("detects ProxyJump/ProxyCommand scan refusals and enforces mutual exclusion in prepareAddRunnerInput", () => {
    expect(
      isProxyScanRefusal(
        "This host is reached through proxyjump, which a key scan cannot follow, so Waylode cannot fetch its key for you. Paste its public key when you add the runner.",
      ),
    ).toBe(true);
    expect(
      isProxyScanRefusal(
        "This host is reached through proxycommand, which a key scan cannot follow, so Waylode cannot fetch its key for you.",
      ),
    ).toBe(true);
    expect(isProxyScanRefusal("You declined the host key.")).toBe(false);
    expect(isProxyScanRefusal(null)).toBe(false);

    const key = "devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey";
    const ca = "@cert-authority devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey";

    // Auto-verify sends neither hostPublicKey nor hostCaLine even if both inputs have text
    expect(prepareAddRunnerInput({ alias: "devbox", label: "Dev", mode: "auto", hostKey: key, hostCaLine: ca })).toEqual({
      ok: true,
      alias: "devbox",
      label: "Dev",
      hostPublicKey: null,
      hostCaLine: null,
    });

    // Paste host key sends only hostPublicKey
    expect(prepareAddRunnerInput({ alias: "devbox", label: "", mode: "key", hostKey: key, hostCaLine: ca })).toEqual({
      ok: true,
      alias: "devbox",
      label: null,
      hostPublicKey: key,
      hostCaLine: null,
    });

    // Host CA pin sends only hostCaLine
    expect(prepareAddRunnerInput({ alias: "devbox", label: "", mode: "ca", hostKey: key, hostCaLine: ca })).toEqual({
      ok: true,
      alias: "devbox",
      label: null,
      hostPublicKey: null,
      hostCaLine: ca,
    });

    // Validation failures
    expect(prepareAddRunnerInput({ alias: "  ", label: "", mode: "auto", hostKey: "", hostCaLine: "" })).toMatchObject({
      ok: false,
    });
    expect(prepareAddRunnerInput({ alias: "devbox", label: "", mode: "key", hostKey: "", hostCaLine: ca })).toMatchObject({
      ok: false,
    });
    expect(
      prepareAddRunnerInput({ alias: "devbox", label: "", mode: "ca", hostKey: key, hostCaLine: "@cert-authority * ssh-ed25519 AAA" }),
    ).toMatchObject({ ok: false });
  });

  it("invokes status, list, preflight, add, probe, and remove with exact Rust param names", async () => {
    invokeMock.mockResolvedValue({});
    await getRunnerStatus();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_status");

    await listRunners();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_list");

    await addRunner("devbox", null, null, null);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_add", {
      alias: "devbox",
      label: null,
      hostPublicKey: null,
      hostCaLine: null,
    });
    await discoverRunnerHosts();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_discover_hosts");
    await preflightRunnerAlias(" devbox ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_preflight_alias", { alias: "devbox" });

    await addRunner(" devbox ", " Dev Box ", " ssh-ed25519 AAAAC3Nza ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_add", {
      alias: "devbox",
      label: "Dev Box",
      hostPublicKey: "ssh-ed25519 AAAAC3Nza",
      hostCaLine: null,
    });

    await addRunner("devbox", null, null, " @cert-authority devbox ssh-ed25519 AAAAC3Nza ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_add", {
      alias: "devbox",
      label: null,
      hostPublicKey: null,
      hostCaLine: "@cert-authority devbox ssh-ed25519 AAAAC3Nza",
    });

    await probeRunner("r-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_probe", { runnerId: "r-1" });

    await removeRunner("r-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_remove", { runnerId: "r-1" });
  });

  it("checks target readiness with cmd_runner_check_target", async () => {
    invokeMock.mockResolvedValueOnce("Dev Box");
    const label = await checkRunnerTarget("r-1", "claude", "ask");
    expect(label).toBe("Dev Box");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_check_target", {
      runnerId: "r-1",
      launcher: "claude",
      permissionMode: "ask",
    });
  });

  it("releases temporary OutputChannel on cmd_runner_start & cmd_runner_reconnect (both success and error) and forwards attemptId", async () => {
    const channel = { id: "chan" };
    const bind = vi.fn();
    const release = vi.fn();
    const bus = { openOutput: () => ({ channel, bind, release }) };

    invokeMock.mockResolvedValueOnce({
      session: { id: "s-1" },
      terminal: { id: "term-9", shell: "ssh", cwd: "/repo" },
    });
    const started = await startRunnerSession({
      repoPath: "/repo",
      runnerId: "r-1",
      launcher: "claude",
      permissionMode: "ask",
      acknowledged: false,
      prompt: " fix tests ",
      attemptId: " run-42 ",
      rows: 40,
      cols: 120,
      bus,
    });
    expect(started.terminal.id).toBe("term-9");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_start", {
      repoPath: "/repo",
      runnerId: "r-1",
      launcher: "claude",
      permissionMode: "ask",
      acknowledged: false,
      prompt: "fix tests",
      signinAccount: null,
      attemptId: "run-42",
      rows: 40,
      cols: 120,
      onOutput: channel,
    });
    expect(bind).not.toHaveBeenCalled();
    expect(release).toHaveBeenCalledTimes(1);

    invokeMock.mockRejectedValueOnce(new Error("ssh failed"));
    await expect(
      reconnectRunnerSession({ sessionId: "s-1", rows: 30, cols: 100, bus }),
    ).rejects.toThrow("ssh failed");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_reconnect", {
      sessionId: "s-1",
      rows: 30,
      cols: 100,
      onOutput: channel,
    });
    expect(bind).not.toHaveBeenCalled();
    expect(release).toHaveBeenCalledTimes(2);
  });

  it("invokes session lifecycle and Cloud VM provisioning commands with exact payloads", async () => {
    invokeMock.mockResolvedValue({});

    await listRunnerSessions("/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_sessions", { repoPath: "/repo" });

    await stopRunnerSession("s-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_stop", { sessionId: "s-1" });

    await bringBackRunnerSession("s-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_bring_back", { sessionId: "s-1" });

    await cleanupRunnerSession("s-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_cleanup", { sessionId: "s-1" });

    await getProvisionStatus();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_provision_status");

    await setProvisionBudget(5000);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_provision_budget_set", { monthlyCapCents: 5000 });

    const req = {
      alias: "vm-1",
      label: "GPU Box",
      kind: "aws-ec2",
      size: "g5.xlarge",
      region: "us-east-1",
      idle_destroy_after_s: 3600,
      estimated_hourly_cents: 100,
    };
    await createProvisionedVm(req);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_provision_create", { req });

    await teardownProvisionedVm("r-vm", true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_provision_teardown", {
      runnerId: "r-vm",
      confirmed: true,
    });

    await getCloudVmsConfig();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_get_cloud_vms_config");

    const config = {
      provider: "aws",
      region: "us-east-1",
      profile: "byok",
      owner_tag: "solo",
      monthly_budget_cap_cents: 5000,
    };
    await saveCloudVmsConfig(config);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_save_cloud_vms_config", { config });
  });
  it("approves hosts and folders and the Mac sign-in with the exact Rust param names", async () => {
    invokeMock.mockResolvedValue({});
    await listRunnerApprovals();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_list", { runnerId: null });
    await listRunnerApprovals("r-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_list", { runnerId: "r-1" });

    // A folder names its path; a host never does, whatever was passed.
    await grantRunnerApproval("r-1", "folder", " /home/dev/work ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_grant", {
      runnerId: "r-1",
      tier: "folder",
      remotePath: "/home/dev/work",
    });
    await grantRunnerApproval("r-1", "host", "/ignored");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_grant", {
      runnerId: "r-1",
      tier: "host",
      remotePath: null,
    });

    await revokeRunnerApproval("abc");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_revoke", { approvalId: "abc" });
    await setRunnerMacSignin("abc", true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_set_mac_signin", {
      approvalId: "abc",
      enabled: true,
      account: null,
    });
    await setRunnerMacSignin("abc", true, " work ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_set_mac_signin", {
      approvalId: "abc",
      enabled: true,
      account: "work",
    });
    await setRunnerMacSignin("abc", false, "work");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_approval_set_mac_signin", {
      approvalId: "abc",
      enabled: false,
      account: null,
    });
    await saveRunnerMacSigninToken("  test-token-not-real-0123456789  ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_mac_signin_token_save", {
      token: "test-token-not-real-0123456789",
      account: null,
    });
    await saveRunnerMacSigninToken("test-token-not-real-0123456789", "work");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_mac_signin_token_save", {
      token: "test-token-not-real-0123456789",
      account: "work",
    });
    await removeRunnerMacSigninToken();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_mac_signin_token_remove", { account: null });
    await removeRunnerMacSigninToken("alt");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_mac_signin_token_remove", { account: "alt" });
  });

  it("signinAccountNameError matches the backend's rule", () => {
    for (const ok of ["work", "alt-2", "0team", " work ", "a".repeat(32)]) {
      expect(signinAccountNameError(ok), ok).toBeNull();
    }
    for (const bad of ["", "-work", "Work", "a b", "a.b", "default", "a".repeat(33)]) {
      expect(signinAccountNameError(bad), bad).not.toBeNull();
    }
  });

  it("startSigninChoices offers accounts only where the backend would take one", () => {
    const approval = (runner_id: string, use_mac_signin: boolean): ApprovalView => ({
      id: `a-${runner_id}`,
      runner_id,
      runner_label: runner_id,
      tier: "host",
      remote_path: "/",
      granted_at: "",
      last_used_at: "",
      expires_at: "",
      status: "valid",
      use_mac_signin,
      mac_signin_label: null,
      mac_signin_account: null,
    });
    const list = (accounts: string[] | null, ...approvals: ApprovalView[]): ApprovalList => ({
      approvals,
      ended: [],
      refused: 0,
      truncated: false,
      mac_signin_token_saved: true,
      signin_accounts: accounts?.map((name) => ({ name, saved: true })) ?? null,
    });
    const on = list(["alt", "work"], approval("vm", true), approval("mini", false));
    expect(startSigninChoices(on, "vm", "claude")).toEqual(["alt", "work"]);
    expect(startSigninChoices(on, "vm", "codex")).toEqual([]);
    expect(startSigninChoices(on, "mini", "claude")).toEqual([]);
    expect(startSigninChoices(on, "other", "claude")).toEqual([]);
    expect(startSigninChoices(on, "", "claude")).toEqual([]);
    expect(startSigninChoices(list([], approval("vm", true)), "vm", "claude")).toEqual([]);
    expect(startSigninChoices(list(null, approval("vm", true)), "vm", "claude")).toEqual([]);
    expect(startSigninChoices(null, "vm", "claude")).toEqual([]);
  });

  it("runnerApprovalState distinguishes approved, unverified, unapproved, pending, and unavailable", () => {
    const approval = (runner_id: string, status: "valid" | "unverified"): ApprovalView => ({
      id: `a-${runner_id}-${status}`,
      runner_id,
      runner_label: runner_id,
      tier: "host",
      remote_path: "/",
      granted_at: "",
      last_used_at: "",
      expires_at: "",
      status,
      use_mac_signin: false,
      mac_signin_label: null,
      mac_signin_account: null,
    });
    const list = (...approvals: ApprovalView[]): ApprovalList => ({
      approvals,
      ended: [],
      refused: 0,
      truncated: false,
      mac_signin_token_saved: false,
      signin_accounts: [],
    });

    expect(runnerApprovalState(null, true, "")).toBeNull();
    expect(runnerApprovalState(null, true, "r1")).toBe("pending");
    expect(runnerApprovalState(null, false, "r1")).toBe("unavailable");
    expect(runnerApprovalState(list(), false, "r1")).toBe("unapproved");
    expect(runnerApprovalState(list(approval("r2", "valid")), false, "r1")).toBe("unapproved");
    expect(runnerApprovalState(list(approval("r1", "unverified")), false, "r1")).toBe("unverified");
    expect(runnerApprovalState(list(approval("r1", "unverified"), approval("r1", "valid")), false, "r1")).toBe("approved");
  });

  it("isApprovalRefusalError matches backend approval refusal codes only", () => {
    expect(isApprovalRefusalError("[approval_required] Cannot launch without approval.")).toBe(true);
    expect(isApprovalRefusalError("[approval_reask] Folder changed.")).toBe(true);
    expect(isApprovalRefusalError("[host_key_changed] Host key changed.")).toBe(true);
    expect(isApprovalRefusalError("[runner_unreachable] Connection refused.")).toBe(false);
  });
});

describe("runner panel helpers", () => {
  const probe = (checks: ProbeCheck[], ready = true): RunnerProbe => ({
    at: "t",
    ready,
    checks,
    os: "Linux",
    arch: "x86_64",
    free_bytes: null,
  });

  it("probeFindings lists non-passing checks and never calls a not_run check a failure", () => {
    const found = probeFindings(
      probe([
        { id: "git", status: "pass", detail: "ok", required: true },
        { id: "tmux", status: "fail", detail: "x", required: true },
        { id: "claude_signin", status: "fail", detail: "y", required: false },
        { id: "load", status: "not_run", detail: "z", required: false },
        { id: "disk", status: "not_run", detail: "w", required: true },
      ]),
    );
    expect(found.map((f) => [f.id, f.kind])).toEqual([
      ["tmux", "blocking"],
      ["claude_signin", "advisory"],
      ["load", "not_run"],
      ["disk", "not_run"],
    ]);
  });

  it("probeNotice names the required checks that did not pass, and advisory ones on a Ready host", () => {
    const failing = probeNotice(
      probe([{ id: "tmux", status: "fail", detail: "x", required: true }, { id: "disk", status: "not_run", detail: "", required: true }], false),
    );
    expect(failing).toContain("tmux, disk");
    const ready = probeNotice(probe([{ id: "claude_signin", status: "fail", detail: "y", required: false }]));
    expect(ready).toContain("Advisory: claude_signin");
  });

  it("truncationNotice carries both numbers and the command, and is null for a whole list", () => {
    const base = { files: [{ path: "a", status: "M", old_mode: "", new_mode: "" }], files_total: 900, merge_base: "m", quarantine_ref: "q" };
    expect(truncationNotice({ ...base, files_truncated: true })).toBe(
      "Showing first 1 of 900 files. Inspect the rest with git diff m..q",
    );
    expect(truncationNotice({ ...base, files_truncated: false })).toBeNull();
  });

  it("the hourly estimate takes what a number input hands back: a number, null once cleared, or text", () => {
    // Svelte binds <input type="number"> to a number, then to null when it is cleared.
    expect(parseHourlyEstimateCents(null)).toEqual({ ok: true, value: 0 });
    expect(parseHourlyEstimateCents(undefined)).toEqual({ ok: true, value: 0 });
    expect(parseHourlyEstimateCents("")).toEqual({ ok: true, value: 0 });
    expect(parseHourlyEstimateCents("  ")).toEqual({ ok: true, value: 0 });
    expect(parseHourlyEstimateCents(12)).toEqual({ ok: true, value: 12 });
    expect(parseHourlyEstimateCents("7")).toEqual({ ok: true, value: 7 });
    expect(parseHourlyEstimateCents(0)).toMatchObject({ ok: false });
    expect(parseHourlyEstimateCents(1.5)).toMatchObject({ ok: false });
    expect(parseHourlyEstimateCents("abc")).toMatchObject({ ok: false });
  });

  it("numeric input is never substituted: blank, fractional or too small is an error", () => {
    expect(parseBudgetCapCents("")).toMatchObject({ ok: false });
    expect(parseBudgetCapCents("0")).toMatchObject({ ok: false });
    expect(parseBudgetCapCents("1.5")).toMatchObject({ ok: false });
    expect(parseBudgetCapCents("abc")).toMatchObject({ ok: false });
    expect(parseBudgetCapCents("50")).toEqual({ ok: true, value: 5000 });
    expect(parseWholeNumber("59", "an idle time", 60)).toMatchObject({ ok: false });
    expect(parseWholeNumber(3600, "an idle time", 60)).toEqual({ ok: true, value: 3600 });
  });

  it("tokenSavedLabel keeps unknown apart from no", () => {
    expect(tokenSavedLabel(true)).toContain("yes");
    expect(tokenSavedLabel(false)).toContain("no");
    expect(tokenSavedLabel(null)).toContain("unknown");
  });
});
