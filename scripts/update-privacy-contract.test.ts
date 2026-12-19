import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * SECURITY.md promises of the opt-in release check: "No user tokens,
 * repository paths, or hardware telemetry are ever sent."
 *
 * That is a claim about the check path, and it is checkable from the source:
 * the signed channel manifest fetch must disable `~/.curlrc`, confine every
 * hop to HTTPS, send no credentials or custom headers, contact only the
 * build-time upstream repository URL, and never run `git ls-remote` or touch
 * any user repository.
 */
const updates = readFileSync(new URL("../src-tauri/src/updates/mod.rs", import.meta.url), "utf8");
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
  const fetchBody = bodyOf(updates, "fn fetch_signed_channel_manifest(");
  const curlManifestBody = bodyOf(updates, "fn curl_manifest_args_with_timeout(");
  const curlHeadBody = bodyOf(release, "fn curl_head_args_with_timeout(");
  const httpHeadBody = bodyOf(release, "pub(crate) fn http_head_ok_with_timeout(");

  it("never runs git ls-remote or touches any user repository", () => {
    expect(entryBody).not.toContain("run_isolated_ls_remote");
    expect(entryBody).not.toContain("git_with_timeout(");
    expect(entryBody).not.toMatch(/repo_path|repo:/);
    expect(fetchBody).not.toMatch(/repo_path|repo:/);
  });

  it("contacts only the project's own upstream, from a build-time constant", () => {
    expect(updates).toContain('pub const REPOSITORY_URL: &str = env!("CARGO_PKG_REPOSITORY")');
    expect(entryBody).toContain("fetch_signed_channel_manifest");
  });

  it("hardens the curl manifest fetch against ~/.curlrc, protocol downgrade, redirect loops and credential leaks", () => {
    expect(curlManifestBody).toContain('"-q"');
    expect(curlManifestBody).toContain("CURL_HTTPS_ONLY");
    expect(curlManifestBody).toContain('"--max-redirs"');
    expect(curlManifestBody).toContain('"--connect-timeout"');
    expect(curlManifestBody).toContain('"--max-time"');
    expect(fetchBody).toContain('require_complete("curl manifest")');
    for (const leak of ["-H", "--header", "-u", "--user", "--netrc", "Authorization", "token"]) {
      expect(curlManifestBody, `curl manifest args must not carry ${leak}`).not.toContain(leak);
      expect(entryBody, `entry must not carry ${leak}`).not.toContain(leak);
    }
  });

  it("bounds both individual fetches and the shared total deadline", () => {
    expect(updates).toContain("CHECK_TIMEOUT");
    expect(updates).toContain("CHECK_TOTAL_TIMEOUT");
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
