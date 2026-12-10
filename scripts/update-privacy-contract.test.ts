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
const tauriConf = JSON.parse(
  readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"),
);
const defaultCapability = JSON.parse(
  readFileSync(new URL("../src-tauri/capabilities/default.json", import.meta.url), "utf8"),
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
  const updaterUrlBody = bodyOf(updates, "pub fn updater_manifest_url(");
  const seamBody = bodyOf(processEnv, "pub(crate) fn build_capture_command_in(");
  const httpHeadClientBody = bodyOf(release, "fn build_http_head_client(");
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

  it("uses in-process reqwest for HEAD probes with HTTPS-only, bounded redirects/timeouts, and no user credentials", () => {
    expect(httpHeadBody).toContain("build_http_head_client(");
    expect(httpHeadClientBody).toContain("reqwest::Client::builder()");
    expect(httpHeadClientBody).toContain("https_only(true)");
    expect(httpHeadClientBody).toContain("reqwest::redirect::Policy::limited(");
    expect(httpHeadClientBody).toContain("connect_timeout(");
    expect(httpHeadClientBody).toContain("timeout(");
    expect(httpHeadBody).not.toContain('"curl"');
    expect(httpHeadClientBody).not.toContain('"curl"');
    for (const leak of ["Authorization", "token", "bearer", "netrc", "cookie"]) {
      expect(httpHeadBody.toLowerCase(), `HEAD probe must not carry ${leak}`).not.toContain(
        leak.toLowerCase(),
      );
      expect(httpHeadClientBody.toLowerCase(), `HEAD client must not carry ${leak}`).not.toContain(
        leak.toLowerCase(),
      );
    }
  });

  it("pins tauri-plugin-updater channel endpoints at build time without exposing raw updater permissions or user telemetry", () => {
    const updaterCfg = tauriConf.plugins?.updater;
    expect(updaterCfg).toBeDefined();
    expect(typeof updaterCfg.pubkey).toBe("string");
    expect(updaterCfg.pubkey.trim().length).toBeGreaterThan(20);
    expect(Array.isArray(updaterCfg.endpoints)).toBe(true);
    expect(updaterCfg.endpoints).toEqual([
      "https://github.com/bharathvbcr/GitPulse/releases/latest/download/latest.json",
      "https://github.com/bharathvbcr/GitPulse/releases/download/beta/beta.json",
    ]);
    for (const endpoint of updaterCfg.endpoints) {
      expect(endpoint.startsWith("https://")).toBe(true);
      expect(endpoint).not.toMatch(/token|auth|user|repo_path/i);
    }

    expect(updaterUrlBody).toContain("REPOSITORY_URL");
    expect(updaterUrlBody).toContain("latest.json");
    expect(updaterUrlBody).toContain("beta.json");
    for (const leak of ["Authorization", "token", "repo_path", "bearer"]) {
      expect(updaterUrlBody, `updater_manifest_url must not carry ${leak}`).not.toContain(leak);
    }

    // Webviews must invoke our opt-in Rust commands, never raw updater:default.
    expect(defaultCapability.permissions).toContain("allow-cmd-check-app-update");
    expect(defaultCapability.permissions).toContain("allow-cmd-install-app-update");
    expect(defaultCapability.permissions).not.toContain("updater:default");
  });
});
