import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  createCapabilityGrant,
  listCapabilityGrants,
  parseScopeList,
  revokeCapabilityGrant,
  simulatePolicyCommand,
} from "./policySimulator";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({
  invoke: mocks.invoke,
}));

beforeEach(() => {
  mocks.invoke.mockReset();
});

describe("policySimulator", () => {
  it("calls cmd_policy_dry_run with exact payload", async () => {
    mocks.invoke.mockResolvedValue({
      repo_path: "/repo",
      working_dir: "/repo",
      command: "git push --force",
      status: "blocked",
      matched_rule: "no-force-push",
      severity: "high",
      reason: "Force push requires capability grant",
      verdict: { status: "blocked", checked: true },
      active_grant: null,
      sandbox_eligible: true,
      sandbox_backend: "seatbelt",
      sandbox_detail: "Worktree write-confined",
    });

    const result = await simulatePolicyCommand("/repo", "git push --force", null);
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_policy_dry_run", {
      repoPath: "/repo",
      command: "git push --force",
      workingDir: null,
    });
    expect(result.status).toBe("blocked");
    expect(result.sandbox_backend).toBe("seatbelt");
  });

  it("surfaces a clear error when Wave-2 dry-run command is unregistered", async () => {
    mocks.invoke.mockRejectedValueOnce(new Error("Command cmd_policy_dry_run not found"));

    await expect(simulatePolicyCommand("/repo", "git status")).rejects.toThrow(
      "cmd_policy_dry_run",
    );
  });

  it("forwards capability grant create, list, and revoke IPCs", async () => {
    mocks.invoke.mockResolvedValueOnce({ id: "g1" });
    await createCapabilityGrant({
      repoPath: "/repo",
      ttlSecs: 900,
      pathGlobs: ["src/**"],
      argvPrefixes: ["git push"],
      reason: "Sync stack",
      oidcToken: "oidc.jwt.token",
      grantAssertionJwt: "authority.grant.jwt",
    });
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_create_capability_grant", {
      repoPath: "/repo",
      ttlSecs: 900,
      pathGlobs: ["src/**"],
      argvPrefixes: ["git push"],
      reason: "Sync stack",
      oidcToken: "oidc.jwt.token",
      grantAssertionJwt: "authority.grant.jwt",
    });

    mocks.invoke.mockResolvedValueOnce([]);
    await listCapabilityGrants("/repo");
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_list_capability_grants", {
      repoPath: "/repo",
    });

    mocks.invoke.mockResolvedValueOnce(true);
    await revokeCapabilityGrant("/repo", "g1");
    expect(mocks.invoke).toHaveBeenCalledWith("cmd_revoke_capability_grant", {
      repoPath: "/repo",
      grantId: "g1",
    });
  });

  it("parses comma and newline separated scope globs/prefixes", () => {
    expect(parseScopeList("src/**, Cargo.toml\ntests/**")).toEqual([
      "src/**",
      "Cargo.toml",
      "tests/**",
    ]);
  });
});
