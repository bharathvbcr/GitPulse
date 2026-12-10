import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * SECURITY.md promises of the opt-in release check: "No user tokens,
 * repository paths, or hardware telemetry are ever sent."
 *
 * That is a claim about the check path, and it is checkable from the source:
 * the git tag listing must be a repo-less, config-isolated invocation against
 * the project's own upstream URL, and the published-release HEAD probe must
 * disable `~/.curlrc` and confine every hop to HTTPS.
 */
const updates = readFileSync(new URL("../src-tauri/src/updates/mod.rs", import.meta.url), "utf8");
const processEnv = readFileSync(
  new URL("../src-tauri/src/engine/process/env.rs", import.meta.url),
  "utf8",
);
const release = readFileSync(
  new URL("../src-tauri/src/tool_install/release.rs", import.meta.url),
  "utf8",
);

function bodyOf(source: string, signaturePrefix: string): string {
  const start = source.indexOf(signaturePrefix);
  expect(start, `${signaturePrefix} must exist`).toBeGreaterThanOrEqual(0);
  const end = source.indexOf("\n}\n", start);
  expect(end, `${signaturePrefix} must be closed`).toBeGreaterThan(start);
  return source.slice(start, end);
}

describe("update check privacy contract", () => {
  const entryBody = bodyOf(updates, "pub fn check_for_update_with_options(");
  const lsRemoteBody = bodyOf(updates, "fn run_isolated_ls_remote(");
  const gitCmdWrapperBody = bodyOf(updates, "fn build_isolated_git_command(");
  const gitCmdBody = bodyOf(updates, "fn build_isolated_git_command_in(");
  const probeBody = bodyOf(updates, "fn release_is_published_with_timeout(");
  const seamBody = bodyOf(processEnv, "pub(crate) fn build_capture_command_in(");
  const curlHeadBody = bodyOf(release, "fn curl_head_args_with_timeout(");
  const httpHeadBody = bodyOf(release, "pub(crate) fn http_head_ok_with_timeout(");

  it("runs the check outside any repository", () => {
    // A repo-scoped invocation would put the user's repository path on the
    // command line or read `.git/config`. The isolated command runs in temp_dir
    // with GIT_CEILING_DIRECTORIES stopping upward `.git` discovery.
    expect(entryBody).toContain("run_isolated_ls_remote");
    expect(gitCmdWrapperBody).toContain("std::env::temp_dir()");
    expect(gitCmdBody).toContain('"GIT_CEILING_DIRECTORIES"');
    expect(gitCmdBody).toContain('"GIT_DISCOVERY_ACROSS_FILESYSTEM"');
    expect(entryBody).not.toContain("git_with_timeout(");
    expect(lsRemoteBody).not.toMatch(/repo_path|repo:/);
  });

  it("isolates git ls-remote from ambient user and system git configs", () => {
    // The pinned git environment comes either from a direct call or from the process
    // seam's build_capture_command, which applies pin_git_environment itself. When the
    // seam builds the command, the seam's own body is held to the same promise.
    if (gitCmdBody.includes("build_capture_command(")) {
      expect(seamBody).toContain("pin_git_environment(&mut cmd)");
    } else {
      expect(gitCmdBody).toContain("pin_git_environment");
    }
    expect(gitCmdBody).toContain('"GIT_CONFIG_GLOBAL"');
    expect(gitCmdBody).toContain('"GIT_CONFIG_NOSYSTEM"');
    expect(gitCmdBody).toContain('"GIT_CONFIG_COUNT"');
    expect(gitCmdBody).toContain('"credential.helper"');
    expect(gitCmdBody).toContain('"http.extraHeader"');
    expect(gitCmdBody).toContain('env_remove("SSH_ASKPASS")');
    expect(gitCmdBody).toContain('env_remove("GIT_HTTP_USER_AGENT")');
  });

  it("contacts only the project's own upstream, from a build-time constant", () => {
    expect(entryBody).toContain("REPOSITORY_URL");
    // A URL assembled at runtime could carry something derived from the user.
    expect(updates).toContain('pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY")');
    expect(entryBody).not.toContain("format!");
    expect(probeBody).toContain("release_checksums_url");
  });

  it("sends only tag plumbing, with no credential or identity flags", () => {
    expect(lsRemoteBody).toContain('"ls-remote"');
    expect(lsRemoteBody).toContain('"--tags"');
    expect(lsRemoteBody).toContain('"--refs"');
    for (const leak of ["--upload-pack", "-c ", "Authorization", "token"]) {
      expect(lsRemoteBody, `argv must not carry ${leak}`).not.toContain(leak);
      expect(entryBody, `entry must not carry ${leak}`).not.toContain(leak);
    }
  });

  it("bounds both git ls-remote and the shared total deadline", () => {
    expect(entryBody).toContain("CHECK_TIMEOUT");
    expect(entryBody).toContain("CHECK_TOTAL_TIMEOUT");
  });

  it("hardens the curl HEAD probe against ~/.curlrc, protocol downgrade, redirect loops and truncation", () => {
    expect(curlHeadBody).toContain('["-q", "-sI", "-L"]');
    expect(curlHeadBody).toContain("CURL_HTTPS_ONLY");
    expect(curlHeadBody).toContain('"--max-redirs"');
    expect(curlHeadBody).toContain('"--connect-timeout"');
    expect(curlHeadBody).toContain('"--max-time"');
    expect(httpHeadBody).toContain('require_complete("curl head")');
    for (const leak of ["-H", "--header", "-u", "--user", "--netrc", "Authorization", "token"]) {
      expect(curlHeadBody, `curl HEAD args must not carry ${leak}`).not.toContain(leak);
    }
  });

  it("matches the canonical privacy-data-flows.json manifest and keeps Primary free of metered flows", async () => {
    const { validateManifest } = await import("./sync-privacy-manifest.mjs");
    const manifest = JSON.parse(
      readFileSync(
        new URL("../specs/003-primary-and-labs-editions/contracts/privacy-data-flows.json", import.meta.url),
        "utf8",
      ),
    );
    const schema = JSON.parse(
      readFileSync(
        new URL("../specs/003-primary-and-labs-editions/contracts/privacy-data-flows.schema.json", import.meta.url),
        "utf8",
      ),
    );
    expect(validateManifest(manifest, schema)).toEqual([]);

    const releaseFlow = manifest.flows.find((f: { id: string }) => f.id === "release_update_check");
    expect(releaseFlow).toBeDefined();
    expect(releaseFlow.edition_tier).toBe("primary_local");
    expect(releaseFlow.opt_in_requirement).toBe("explicit_setting");

    const primaryFlows = manifest.flows.filter(
      (f: { edition_tier: string }) =>
        f.edition_tier === "primary_local" || f.edition_tier === "primary_byok",
    );
    for (const flow of primaryFlows) {
      expect(flow.opt_in_requirement).not.toBe("labs_metered_digest_consent");
      expect(flow.transport_security_class).not.toBe("tls_metered_no_e2ee");
    }
  });
});
