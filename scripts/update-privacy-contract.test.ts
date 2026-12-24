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
  // `check_channel_manifest_with_options_async` only forwards to the broker
  // variant with no broker, so the fetch itself — URL check, request, status
  // handling — lives in `check_channel_manifest_with_broker_async`. Pin both:
  // the work where it happens, and the forwarding that keeps the OSS path
  // broker-free.
  const optionsBody = bodyOf(updater, "pub async fn check_channel_manifest_with_options_async(");
  const fetchBody = bodyOf(updater, "pub async fn check_channel_manifest_with_broker_async(");
  const urlCheckBody = bodyOf(updater, "pub fn validate_updater_url(");
  const notFoundBody = bodyOf(updater, "pub fn map_manifest_http_404(");
  const clientBody = bodyOf(updater, "pub fn updater_http_client(");
  const curlHeadBody = bodyOf(release, "fn curl_head_args_with_timeout(");
  const httpHeadBody = bodyOf(release, "pub(crate) fn http_head_ok_with_timeout(");
  // Everything the fetch does before the manifest body is evaluated locally.
  const requestPart = fetchBody.slice(0, fetchBody.indexOf("let install_id"));

  it("forwards the plain options check with no broker", () => {
    expect(optionsBody).toMatch(
      /check_channel_manifest_with_broker_async\([^)]*downgrade_policy,\s*None,\s*\)/,
    );
    expect(fetchBody.indexOf("let install_id"), "the request part must be findable").toBeGreaterThan(0);
  });

  it("contacts only the project's own upstream or enterprise HTTPS base, with HTTPS-only enforced", () => {
    expect(updater).toContain('pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY")');
    // The URL is checked before any request is built from it.
    const check = fetchBody.indexOf("validate_updater_url(&manifest_url");
    expect(check, "the manifest URL must be validated").toBeGreaterThanOrEqual(0);
    expect(check).toBeLessThan(fetchBody.indexOf("client.get(&manifest_url)"));
    // ...and that check is HTTPS-only first, then an origin allowlist.
    expect(urlCheckBody).toMatch(/^[^{]*\{\s*let url = validate_https_url\(raw\)\?;/);
    expect(urlCheckBody).toContain("enforce_custom_base_url(&url, custom_base_url)");
    expect(urlCheckBody).toContain("REPOSITORY_URL");
    expect(urlCheckBody).toContain("Err(UpdaterError::InsecureUrl(");
    expect(clientBody).toContain(".https_only(true)");
    expect(fetchBody).toContain("MANIFEST_FETCH_TIMEOUT");
  });

  it("never sends user tokens, repository paths, or local install IDs over the network", () => {
    // The one credential on the wire is the Labs broker's bearer, sent only to
    // the configured broker for an entitlement channel with no enterprise base.
    const brokerAuth =
      /if use_broker \{\s*if let Some\(cfg\) = broker \{\s*request = request\.bearer_auth\(&cfg\.bearer_token\);\s*\}\s*\}/;
    expect(requestPart).toMatch(brokerAuth);
    expect(fetchBody).toMatch(
      /let use_broker = effective_channel\.requires_labs_entitlement\(\) && custom_base\.is_none\(\);/,
    );
    const rest = requestPart.replace(brokerAuth, "");
    for (const leak of ["Authorization", "token", "repo_path", "bearer", "install_id"]) {
      expect(rest, `HTTP fetch must not carry ${leak}`).not.toContain(leak);
    }
    expect(fetchBody).not.toContain(".header(");
  });

  it("treats HTTP 404 on channel manifests as no-update rather than an error", () => {
    expect(fetchBody).toMatch(
      /if response\.status\(\)\.as_u16\(\) == 404 \{\s*return map_manifest_http_404\(effective_channel\);/,
    );
    expect(notFoundBody).toContain("update_available: false");
    expect(notFoundBody).toContain("error: None");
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
