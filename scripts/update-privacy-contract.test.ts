import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * SECURITY.md promises of the opt-in release check: "No user tokens,
 * repository paths, or hardware telemetry are ever sent."
 *
 * That is a claim about the check path, and it is checkable from the source:
 * the git tag listing must be a repo-less, config-isolated invocation against
 * the project's own upstream URL, and the published-release HTTP probes must
 * run in-process through `reqwest` with the shared `rustls` config, HTTPS-only
 * transport, bounded redirects and timeouts, and no credential headers.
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
  const releaseClientBody = bodyOf(release, "fn release_http_client(");
  const httpHeadBody = bodyOf(release, "pub(crate) fn http_head_ok_with_timeout(");
  const httpGetBody = bodyOf(release, "pub(crate) fn http_get_bytes_with_timeout(");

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

  it("hardens the in-process reqwest release probe against protocol downgrade, redirect loops, timeouts, and credential leaks", () => {
    expect(releaseClientBody).toContain("relay_tls_client_config()");
    expect(releaseClientBody).toContain(".use_preconfigured_tls(");
    expect(releaseClientBody).toContain(".https_only(true)");
    expect(releaseClientBody).toContain(".redirect(reqwest::redirect::Policy::limited(");
    expect(releaseClientBody).toContain(".timeout(timeout)");
    expect(releaseClientBody).toContain(".connect_timeout(connect_timeout)");
    expect(httpHeadBody).toContain("release_http_client(timeout)");
    expect(httpHeadBody).toContain('starts_with("https://")');
    expect(httpGetBody).toContain("release_http_client(timeout)");
    expect(httpGetBody).toContain('starts_with("https://")');
    expect(probeBody).toContain("http_head_ok_with_timeout");
    expect(probeBody).toContain("http_get_bytes_with_timeout");
    for (const body of [releaseClientBody, httpHeadBody, httpGetBody]) {
      for (const leak of ["curl", "Authorization", "bearer_auth", "basic_auth", "default_headers", "token"]) {
        expect(body, `reqwest release probe must not carry ${leak}`).not.toContain(leak);
      }
    }
  });
});
