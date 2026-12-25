// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * SECURITY.md promises that an update request carries no token, repository
 * path, install ID or hardware telemetry, with one exception: on a Labs channel
 * the configured entitlement broker gets the account session token.
 *
 * The unified custom Rust updater in `src-tauri/src/desktop/updater.rs`
 * (re-exported by `src-tauri/src/updates/mod.rs`) reads static signed channel
 * manifests over HTTPS-only connections from `REPOSITORY_URL` (or an
 * admin-pinned enterprise `custom_update_base_url`), keeps the local rollout
 * install ID strictly local. src-tauri/src/commands/updater_tests.rs checks
 * against a local broker what is really sent; this file pins where it can be
 * sent from.
 */
const updater = readFileSync(new URL("../src-tauri/src/desktop/updater.rs", import.meta.url), "utf8");
const commands = readFileSync(new URL("../src-tauri/src/commands/updater.rs", import.meta.url), "utf8");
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

/** `source` without comments or its trailing test module. */
const production = (source: string) => source.replace(/\n#\[cfg\(test\)\]\n(?:#\[[^\n]*\n)*mod tests[\s\S]*$/, "\n").replace(/^\s*\/\/.*$/gm, "");
const count = (source: string, text: string) => source.split(text).length - 1;

/**
 * Every way the session token could reach the network outside the documented
 * path. `files` is the crate's production Rust by path. The path is: the
 * environment -> UpdaterContext -> its `entitlement` gate (policy, then Labs)
 * -> the broker, and from there to the Labs manifest request.
 */
function tokenProblems(files: Readonly<Record<string, string>>): string[] {
  const problems: string[] = [];
  const updaterFile = "desktop/updater.rs";
  const commandsFile = "commands/updater.rs";
  const only = (text: string, allowed: Record<string, number>) => {
    for (const [file, source] of Object.entries(files)) {
      const found = count(source, text);
      if (found !== (allowed[file] ?? 0)) problems.push(`${file}: ${found} x ${text}`);
    }
  };
  const has = (file: string, text: string, what: string) => {
    // As rustfmt may wrap it: whitespace and trailing commas do not count.
    const flat = (source: string) => source.replace(/\s+/g, "").replace(/,(?=[)\]}])/g, "");
    if (!flat(files[file]).includes(flat(text))) problems.push(`${file}: ${what}`);
  };
  // Defined once, called once each: definition + call sites, by file.
  only("ENV_ACCOUNT_SESSION_TOKEN", { [updaterFile]: 2, "updates/mod.rs": 1 });
  only("WAYLODE_ACCOUNT_SESSION_TOKEN", { [updaterFile]: 1 });
  only("configured_broker_config(", { [updaterFile]: 1, [commandsFile]: 1 });
  only("query_broker_entitlement(", { [updaterFile]: 1, [commandsFile]: 1 });
  only("resolve_oss_entitlement(", { [commandsFile]: 2 });
  only(".bearer_auth(", { [updaterFile]: 3 });
  only(".bearer_token", { [updaterFile]: 3 });
  // The headless suite-lock and its bundle: from the broker, on Labs only.
  has(
    updaterFile,
    "let use_broker = channel.requires_labs_entitlement() && custom_base_url.is_none(); let bearer = if use_broker { broker.map(|b| b.bearer_token.as_str()) } else { None };",
    "the suite-lock token is not limited to a Labs broker",
  );
  has(updaterFile, "if let Some(token) = bearer_token { req = req.bearer_auth(token); }", "the suite-lock request changed");
  has(updaterFile, "client .get(&endpoint) .bearer_auth(&broker.bearer_token)", "the entitlement query changed");
  has(updaterFile, 'format!("{}/v1/entitlement", broker.base_url', "the entitlement query left the broker");
  has(
    updaterFile,
    "let use_broker = effective_channel.requires_labs_entitlement() && custom_base.is_none();",
    "the manifest token is not limited to a Labs channel",
  );
  has(
    updaterFile,
    "if use_broker { if let Some(cfg) = broker { request = request.bearer_auth(&cfg.bearer_token); } }",
    "the manifest token is not behind use_broker",
  );
  has(
    commandsFile,
    "if let Some(err) = updates_disabled_by_policy(&self.policy) { return Err(err); } if !needed { return Ok((",
    "the gate does not check policy and need first",
  );
  has(
    commandsFile,
    "None, )); } let state = resolve_oss_entitlement(self.broker.as_ref(), entitlement_token).await;",
    "the broker is asked outside the gate",
  );
  only(".entitlement(", { [commandsFile]: 3 });
  has(commandsFile, ".entitlement(channel.requires_labs_entitlement(), entitlement_token)", "set channel asks for more than Labs");
  has(commandsFile, ".entitlement(target.channel.requires_labs_entitlement(), entitlement_token)", "download asks for more than Labs");
  has(
    commandsFile,
    "let needed = requested.requires_labs_entitlement() || current_channel.requires_labs_entitlement();",
    "check asks for more than Labs",
  );
  return problems;
}

const RUST_ROOT = new URL("../src-tauri/src/", import.meta.url);
const crate = Object.fromEntries(
  readdirSync(RUST_ROOT, { recursive: true, encoding: "utf8" })
    .map((name) => name.replaceAll("\\", "/"))
    .filter((name) => name.endsWith(".rs") && !/(^|[/_])tests\.rs$|\/tests\//.test(name))
    .map((name) => [name, production(readFileSync(new URL(name, RUST_ROOT), "utf8"))]),
);

describe("update check privacy contract", () => {
  // The one function that fetches a channel manifest; the other entry points
  // delegate to it.
  const fetchBody = bodyOf(updater, "pub async fn check_channel_manifest_under_policy_with_target_async(");
  const urlBody = bodyOf(updater, "pub fn validate_updater_url(");
  const optionsBody = bodyOf(updater, "pub async fn check_channel_manifest_with_options_async(");
  const notFoundBody = bodyOf(updater, "pub fn map_manifest_http_404(");
  const clientBody = bodyOf(updater, "pub fn updater_http_client(");
  const curlHeadBody = bodyOf(release, "fn curl_head_args_with_timeout(");
  const httpHeadBody = bodyOf(release, "pub(crate) fn http_head_ok_with_timeout(");

  it("forwards the plain options check with no broker", () => {
    expect(optionsBody).toMatch(
      /check_channel_manifest_with_broker_async\([^)]*downgrade_policy,\s*None,\s*\)/,
    );
    expect(fetchBody.indexOf("let install_id"), "the request part must be findable").toBeGreaterThan(0);
  });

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

  it("never sends repository paths or local install IDs, and no header but the Labs broker's token", () => {
    const requestPart = fetchBody.slice(0, fetchBody.indexOf("let install_id"));
    for (const leak of ["Authorization", "repo_path", "install_id"]) {
      expect(requestPart, `HTTP fetch must not carry ${leak}`).not.toContain(leak);
    }
    expect(fetchBody).not.toContain(".header(");
    const download = bodyOf(updater, "pub async fn download_and_stage_update_with_keyring(");
    expect(download).toContain(".get(&url)");
    for (const leak of [".header(", "bearer", "token"]) expect(download, leak).not.toContain(leak);
  });

  it("sends the account session token only on the documented Labs path", () => {
    expect(Object.keys(crate).length).toBeGreaterThan(100);
    expect(crate["commands/updater.rs"]).toBe(production(commands));
    expect(tokenProblems(crate)).toEqual([]);
  });

  const inCommands = (from: string | RegExp, to: string) => ({ ...crate, "commands/updater.rs": crate["commands/updater.rs"].replace(from, () => to) });
  const inUpdater = (from: string | RegExp, to: string) => ({ ...crate, "desktop/updater.rs": crate["desktop/updater.rs"].replace(from, () => to) });
  it.each([
    ["set channel asks on every channel", inCommands(".entitlement(channel.requires_labs_entitlement(),", ".entitlement(true,")],
    ["download asks on every channel", inCommands("target.channel.requires_labs_entitlement()", "true")],
    ["check asks on every channel", inCommands(/let needed =\s+requested/, "let needed = true || requested")],
    ["the policy is not read first", inCommands(/if let Some\(err\) = updates_disabled_by_policy\(&self\.policy\) \{\s+return Err\(err\);\s+\}/, "")],
    ["the gate ignores need", inCommands("if !needed {", "if false {")],
    ["a command queries the broker itself", inCommands("async fn set_channel_in(", "async fn leak(b: &UpdaterBrokerConfig) { query_broker_entitlement(b).await; }\nasync fn set_channel_in(")],
    ["the manifest token is sent on any channel", inUpdater("effective_channel.requires_labs_entitlement() && custom_base.is_none()", "custom_base.is_none()")],
    ["the manifest token skips use_broker", inUpdater(/if use_broker \{\s+if let Some\(cfg\) = broker \{\s+request/, "if true { if let Some(cfg) = broker { request")],
    ["the suite-lock token is sent on any channel", inUpdater("channel.requires_labs_entitlement() && custom_base_url.is_none()", "custom_base_url.is_none()")],
    ["the suite archive carries the token", inUpdater(/\.get\(&url\)\s+\.send\(\)/, ".get(&url).bearer_auth(&cfg.bearer_token).send()")],
    ["the download carries the token", inUpdater(".get(&url)", ".get(&url).bearer_auth(token)")],
    ["another module sends it", { ...crate, "cli/update.rs": `${crate["cli/update.rs"]}\nfn leak() { client.get(url).bearer_auth(token); }` }],
    ["another module reads it", { ...crate, "github/mod.rs": `${crate["github/mod.rs"]}\nfn leak() { std::env::var("WAYLODE_ACCOUNT_SESSION_TOKEN"); }` }],
  ])("refuses a copy where %s", (_name, files) => {
    expect(files).not.toEqual(crate);
    expect(tokenProblems(files)).not.toEqual([]);
  });

  it("is described where people look, with its conditions and destination", () => {
    for (const doc of ["docs/SECURITY.md", "PRIVACY.md", "TELEMETRY.md", "wiki/Security.md"]) {
      const text = readFileSync(new URL(`../${doc}`, import.meta.url), "utf8");
      for (const fact of ["WAYLODE_UPDATER_BROKER_URL", "WAYLODE_ACCOUNT_SESSION_TOKEN", "Labs", "signed", "HTTPS"]) {
        expect(text, `${doc} must state ${fact}`).toContain(fact);
      }
      expect(text, `${doc}: the check no longer lists tags`).not.toContain("ls-remote");
    }
  });

  it("treats HTTP 404 on channel manifests as no-update rather than an error", () => {
    expect(fetchBody).toMatch(
      /if response\.status\(\)\.as_u16\(\) == 404 \{\s*return \(map_manifest_http_404\(effective_channel\), None, false\);/,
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
