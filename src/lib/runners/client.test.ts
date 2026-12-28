// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const invokeMock = vi.fn();
vi.mock("../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  acceptRunnerQuarantine,
  addRunner,
  bringBackRunnerSession,
  cleanupRunnerSession,
  createProvisionedVm,
  discardRunnerQuarantine,
  formatCentsUsd,
  formatRunnerBytes,
  getCloudVmsConfig,
  getProvisionStatus,
  getRunnerStatus,
  grantRunnerApproval,
  isValidHostPublicKeyFormat,
  listRunnerApprovals,
  parseBudgetCapCents,
  parseHourlyEstimateCents,
  parseWholeNumber,
  probeFindings,
  probeNotice,
  tokenSavedLabel,
  truncationNotice,
  type ApprovalList,
  type ApprovalView,
  type ProbeCheck,
  type RunnerProbe,
  type SnapshotManifest,
  listRunnerQuarantine,
  listRunnerSessions,
  listRunners,
  probeRunner,
  reconnectRunnerSession,
  removeRunner,
  renameRunner,
  removeRunnerMacSigninToken,
  reviewBranchName,
  reviewRunnerQuarantine,
  revokeRunnerApproval,
  routeAddRunnerHostKey,
  saveCloudVmsConfig,
  saveRunnerMacSigninToken,
  setRunnerMacSignin,
  signinAccountNameError,
  startSigninChoices,
  setProvisionBudget,
  signinRunner,
  endRunnerSignin,
  startRunnerSession,
  stopRunnerSession,
  teardownProvisionedVm,
} from "./client";
import { harnessStore } from "../stores/harnessStore";

describe("runners/client — all 17 Wave-2 runner & cloud_vms IPCs", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("validates pinned host public key format and formatting helpers", () => {
    expect(isValidHostPublicKeyFormat("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(isValidHostPublicKeyFormat("ecdsa-sha2-nistp256 AAAAE2VjZHNh")).toBe(true);
    expect(isValidHostPublicKeyFormat("devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(isValidHostPublicKeyFormat("[devbox.example.com]:2222 ecdsa-sha2-nistp256 AAAAE2VjZHNh comment")).toBe(true);
    expect(isValidHostPublicKeyFormat("@cert-authority devbox ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMockKey")).toBe(true);
    expect(isValidHostPublicKeyFormat("@cert-authority *.example.com ssh-ed25519 AAAAC3Nza")).toBe(false);
    expect(isValidHostPublicKeyFormat("@cert-authority devbox ssh-ed25519-cert-v01@openssh.com AAAAC3Nza")).toBe(false);
    expect(isValidHostPublicKeyFormat("@cert-authority devbox ssh-ed25519")).toBe(false);
    expect(isValidHostPublicKeyFormat("ssh-ed25519-cert-v01@openssh.com AAAAC3Nza")).toBe(false);
    expect(isValidHostPublicKeyFormat("ssh-ed25519 not*base64")).toBe(false);
    expect(isValidHostPublicKeyFormat("")).toBe(false);
    expect(isValidHostPublicKeyFormat("   ")).toBe(false);
    expect(isValidHostPublicKeyFormat("ssh-ed25519")).toBe(false);
    expect(isValidHostPublicKeyFormat("rsa-only AAA\nBBB")).toBe(false);
    expect(routeAddRunnerHostKey("   ")).toEqual({ hostPublicKey: null, hostCaLine: null });
    expect(routeAddRunnerHostKey(" devbox ssh-ed25519 AAAAC3Nza ")).toEqual({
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

  it("invokes status, list, add, probe, and remove with exact Rust param names", async () => {
    invokeMock.mockResolvedValue({});
    await getRunnerStatus();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_status");

    await listRunners();
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_list");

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

    await renameRunner("r-1", " Lab Box ");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_rename", { id: "r-1", label: "Lab Box" });

    await removeRunner("r-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_remove", { runnerId: "r-1" });
  });

  it("binds OutputChannel on cmd_runner_start & cmd_runner_reconnect and releases on error", async () => {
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
      rows: 40,
      cols: 120,
      onOutput: channel,
    });
    expect(bind).toHaveBeenCalledWith("term-9");
    expect(release).not.toHaveBeenCalled();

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
    expect(release).toHaveBeenCalledTimes(1);
  });

  it("opens a sign-in terminal in the repository, and lets its output go when it is refused", async () => {
    const channel = { id: 8 };
    const bind = vi.fn();
    const release = vi.fn();
    const bus = { openOutput: () => ({ channel, bind, release }) } as never;
    invokeMock.mockResolvedValueOnce({ id: "term-4" });
    await expect(signinRunner({ runnerId: "r-1", repoPath: "/repo", bus })).resolves.toEqual({ id: "term-4" });
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_signin", {
      runnerId: "r-1",
      repoPath: "/repo",
      rows: 32,
      cols: 120,
      onOutput: channel,
    });
    expect(bind).toHaveBeenCalledWith("term-4");
    expect(release).not.toHaveBeenCalled();

    invokeMock.mockRejectedValueOnce(new Error("no tab was opened"));
    await expect(signinRunner({ runnerId: "r-1", repoPath: "/repo", bus })).rejects.toThrow("no tab was opened");
    expect(release).toHaveBeenCalledTimes(1);
  });

  it("ends a sign-in and says whether one was open", async () => {
    invokeMock.mockResolvedValueOnce(true);
    await expect(endRunnerSignin("r-1")).resolves.toBe(true);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_signin_end", { runnerId: "r-1" });
  });

  it("accepts brought-back work and files the gate's verdict once", async () => {
    const record = vi.spyOn(harnessStore, "recordVerdict").mockImplementation(() => {});
    const policy = { status: "allow" };
    const output = { branch: "runner/x", after_oid: "a", created: true };
    invokeMock.mockResolvedValueOnce({ policy, output });
    await expect(acceptRunnerQuarantine("/repo", "1-a", "runner/x")).resolves.toEqual(output);
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_quarantine_accept", {
      repoPath: "/repo",
      id: "1-a",
      branch: "runner/x",
    });
    expect(record).toHaveBeenCalledTimes(1);
    expect(record).toHaveBeenCalledWith(policy, "/repo");
    record.mockRestore();
  });

  it("offers a branch name for work from before entries had an id too", () => {
    const manifest = { tip_oid: "0123456789abcdef" } as SnapshotManifest;
    expect(reviewBranchName({ lane: "runners/mini/s1", manifest })).toBe("runner/s1-01234567");
  });

  it("invokes session lifecycle and Cloud VM provisioning commands with exact payloads", async () => {
    invokeMock.mockResolvedValue({});

    await listRunnerSessions("/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_sessions", { repoPath: "/repo" });

    await stopRunnerSession("s-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_stop", { sessionId: "s-1" });

    await bringBackRunnerSession("s-1");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_bring_back", { sessionId: "s-1" });

    await listRunnerQuarantine("/repo");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_quarantine_list", { repoPath: "/repo" });

    await reviewRunnerQuarantine("/repo", "1-a");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_quarantine_review", { repoPath: "/repo", id: "1-a" });

    await discardRunnerQuarantine("/repo", "1-a");
    expect(invokeMock).toHaveBeenLastCalledWith("cmd_runner_quarantine_reject", { repoPath: "/repo", id: "1-a" });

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
