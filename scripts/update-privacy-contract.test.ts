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

  it("runs the signed HTTPS manifest check outside any repository with no ambient credentials", () => {
    // Phase 1 signed manifest check fetches the channel manifest directly over
    // HTTPS with no ambient tokens, repository paths, or git credential helpers.
    expect(entryBody).toContain("fetch_signed_manifest_https");
    expect(entryBody).toContain("parse_updater_config");
    expect(entryBody).toContain("check_for_update_with_fetcher");
    expect(updates).toContain("evaluate_signed_manifest_json");
    expect(entryBody).not.toContain("git_with_timeout(");
    expect(entryBody).not.toMatch(/repo_path|repo:/);
    expect(updates).toContain(".https_only(true)");
    expect(updates).toContain("SYNTHETIC_PLACEHOLDER_KEY_ID");
    // Legacy isolated git helpers remain hardened for regression coverage.
    expect(gitCmdWrapperBody).toContain("std::env::temp_dir()");
    expect(gitCmdBody).toContain('"GIT_CEILING_DIRECTORIES"');
    expect(gitCmdBody).toContain('"GIT_DISCOVERY_ACROSS_FILESYSTEM"');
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

  it("contacts only the project's own upstream, from a build-time constant or configured HTTPS endpoint", () => {
    expect(entryBody).toContain("parse_updater_config");
    // A URL assembled at runtime could carry something derived from the user.
    expect(updates).toContain('pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY")');
    expect(entryBody).not.toContain("format!");
    expect(probeBody).toContain("release_checksums_url");
  });

  it("sends no credential or identity flags on either HTTPS or legacy tag plumbing", () => {
    expect(lsRemoteBody).toContain('"ls-remote"');
    expect(lsRemoteBody).toContain('"--tags"');
    expect(lsRemoteBody).toContain('"--refs"');
    for (const leak of ["--upload-pack", "-c ", "Authorization", "token"]) {
      expect(lsRemoteBody, `argv must not carry ${leak}`).not.toContain(leak);
      expect(entryBody, `entry must not carry ${leak}`).not.toContain(leak);
    }
  });

  it("bounds the manifest check timeout", () => {
    expect(entryBody).toContain("CHECK_TIMEOUT");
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
});
