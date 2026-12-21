// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * SECURITY.md promises of the opt-in release check: "No user tokens,
 * repository paths, or hardware telemetry are ever sent."
 *
 * The unified custom Rust updater in `src-tauri/src/desktop/updater.rs`
 * (re-exported by `src-tauri/src/updates/mod.rs`) reads static signed channel
 * manifests over HTTPS-only connections from `REPOSITORY_URL` (or an
 * admin-pinned enterprise `custom_update_base_url`), keeps the local rollout
 * install ID strictly local, and never transmits user tokens, repository paths,
 * or hardware telemetry.
 */
const updater = readFileSync(new URL("../src-tauri/src/desktop/updater.rs", import.meta.url), "utf8");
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
  // The one function that fetches a channel manifest; the other entry points
  // delegate to it.
  const fetchBody = bodyOf(updater, "pub async fn check_channel_manifest_with_broker_async(");
  const urlBody = bodyOf(updater, "pub fn validate_updater_url(");
  const clientBody = bodyOf(updater, "pub fn updater_http_client(");
  const curlHeadBody = bodyOf(release, "fn curl_head_args_with_timeout(");
  const httpHeadBody = bodyOf(release, "pub(crate) fn http_head_ok_with_timeout(");

  it("contacts only the project's own upstream or enterprise HTTPS base, with HTTPS-only enforced", () => {
    expect(updater).toContain('pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY")');
    // Every manifest URL passes the origin allowlist, whose first step refuses
    // anything but HTTPS, and passes it before the request is built.
    expect(fetchBody).toContain("validate_updater_url(&manifest_url, effective_channel, custom_base, broker_origin)");
    expect(fetchBody.indexOf("validate_updater_url(&manifest_url")).toBeLessThan(fetchBody.indexOf("client.get("));
    expect(urlBody).toMatch(/\) -> Result<String, UpdaterError> \{\n\s+let url = validate_https_url\(raw\)\?;/);
    expect(bodyOf(updater, "pub async fn check_channel_manifest_with_options_async(")).toMatch(
      /check_channel_manifest_with_broker_async\([\s\S]*None,\s*\)/,
    );
    expect(clientBody).toContain(".https_only(true)");
    expect(fetchBody).toContain("MANIFEST_FETCH_TIMEOUT");
  });

  it("never sends user tokens, repository paths, or local install IDs over the network", () => {
    // One exception, pinned to its exact text: a Labs channel with a configured
    // entitlement broker sends that broker the account session token. No OSS
    // channel can reach it, because `use_broker` requires a Labs channel.
    const brokerAuth = /    if use_broker \{\s+if let Some\(cfg\) = broker \{\s+request = request\.bearer_auth\(&cfg\.bearer_token\);\s+\}\s+\}\n/;
    expect(fetchBody).toContain("let use_broker = effective_channel.requires_labs_entitlement() && custom_base.is_none();");
    expect(fetchBody).toMatch(brokerAuth);
    for (const leak of ["Authorization", "token", "repo_path", "bearer", "install_id"]) {
      const requestPart = fetchBody.slice(0, fetchBody.indexOf("let install_id")).replace(brokerAuth, "");
      expect(requestPart, `HTTP fetch must not carry ${leak}`).not.toContain(leak);
    }
    expect(fetchBody).not.toContain(".header(");
  });

  it("treats HTTP 404 on channel manifests as no-update rather than an error", () => {
    expect(fetchBody).toContain("map_manifest_http_404");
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
