// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

/**
 * Local-first is a promise about what the app does not do, so nothing breaks
 * when it stops being true: a usage ping would compile, pass every test and
 * ship. This lists every place in our Rust that opens a network connection
 * itself. A new one fails here until a person adds it, and the reason, below.
 *
 * Not covered: programs we start that use the network themselves (`git`, `gh`,
 * an agent CLI), and a new caller of a function already listed. The web view's
 * own connections are pinned by its content security policy
 * (scripts/dev-port.test.ts), and what an update request carries by
 * scripts/update-privacy-contract.test.ts.
 */
const EGRESS: Readonly<Record<string, readonly [count: number, why: string]>> = {
  "src-tauri/src/ai/http.rs TcpStream::connect": [1, "the local model server the person confirmed"],
  "src-tauri/src/browser/local_servers.rs TcpStream::connect": [1, "is a dev server listening on this machine"],
  "src-tauri/src/engine/portless.rs TcpStream::connect": [1, "is a local proxy listening on this machine"],
  "src-tauri/src/isolation/egress_proxy.rs TcpStream::connect": [2, "the sandbox's proxy, forwarding what the session's rules allow"],
  "src-tauri/src/isolation/git_signing_broker.rs TcpStream::connect": [1, "a sandbox asking this machine's signing broker"],
  "src-tauri/src/isolation/os_sandbox.rs TcpStream::connect": [1, "a sandbox reaching the proxy above"],
  "src-tauri/src/runner/ptyd.rs TcpStream::connect": [1, "loopback-only TCP bridge for a remote waylode-ptyd session"],
  "src-tauri/src/github/forge/mod.rs forge_http_client": [2, "defined and used: the forge host the person set up"],
  "src-tauri/src/github/forge/mod.rs reqwest client": [1, "the client the line above builds"],
  "src-tauri/src/tls.rs reqwest client": [1, "the shared client builder"],
  "src-tauri/src/tls.rs rustls_http_client_builder": [1, "its definition"],
  "src-tauri/src/desktop/updater.rs rustls_http_client_builder": [1, "the updater's client"],
  "src-tauri/src/desktop/updater.rs updater_http_client": [6, "defined, then update checks and downloads: opt-in, or asked for"],
  "src-tauri/src/cli/update.rs updater_http_client": [2, "the update command, run by a person"],
  "src-tauri/src/tool_install/mod.rs curl or wget": [2, "looks for curl on this machine; sends nothing"],
  "src-tauri/src/tool_install/release.rs curl or wget": [3, "installing a helper tool the person chose"],
};

const NEEDLES: Readonly<Record<string, RegExp>> = {
  "reqwest client": /\breqwest::(?:blocking::)?(?:(?:Client|ClientBuilder)::(?:new|builder|default)|get)\b/g,
  "reqwest client by import": /\buse reqwest::[^;]*\b(?:Client|ClientBuilder|get)\b/g,
  "rustls_http_client_builder": /\brustls_http_client_builder\(/g,
  "updater_http_client": /\bupdater_http_client\(/g,
  "forge_http_client": /\bforge_http_client\(/g,
  "TcpStream::connect": /\bTcpStream::connect\w*\(/g,
  "UdpSocket::bind": /\bUdpSocket::bind\(/g,
  "curl or wget": /"(?:curl|wget)(?:\.exe)?"/g,
  "another HTTP or mail crate": /\b(?:ureq|hyper|hyper_util|isahc|attohttpc|minreq|surf|tungstenite|tokio_tungstenite|lettre)::/g,
};

/** Without `//` lines and the test modules, each up to the first `}` that starts a line. */
const production = (source: string) =>
  source
    .replace(/\n#\[cfg\((?:test|all\(test,[^\n]*\))\)\]\n(?:#\[[^\n]*\n)*(?:pub(?:\(crate\))? )?mod \w+ \{[\s\S]*?\n\}(?=\n|$)/g, "\n")
    .replace(/^\s*\/\/.*$/gm, "");

function egress(files: Readonly<Record<string, string>>): Record<string, number> {
  const found: Record<string, number> = {};
  for (const [file, source] of Object.entries(files)) {
    for (const [name, needle] of Object.entries(NEEDLES)) {
      const count = source.match(needle)?.length ?? 0;
      if (count > 0) found[`${file} ${name}`] = count;
    }
  }
  return found;
}

const REPO = new URL("../", import.meta.url);
/** The helper module `lib.rs` compiles only for tests. */
const TEST_ONLY = "src-tauri/src/test_support.rs";
const sources = Object.fromEntries(
  ["src-tauri/src", "src-tauri/crates", "crates"].flatMap((root) =>
    readdirSync(new URL(root, REPO), { recursive: true, encoding: "utf8" })
      .map((name) => `${root}/${name.replaceAll("\\", "/")}`)
      .filter((name) => name.endsWith(".rs") && name !== TEST_ONLY && !/\/(?:target|tests|benches|examples)\/|[/_]tests\.rs$/.test(name))
      .map((name) => [name, production(readFileSync(new URL(name, REPO), "utf8"))]),
  ),
);

const allowed = Object.fromEntries(Object.entries(EGRESS).map(([site, [count]]) => [site, count]));

describe("network egress contract", () => {
  it("opens a connection only where this list says, for the reason it gives", () => {
    expect(Object.keys(sources).length).toBeGreaterThan(200);
    expect(readFileSync(new URL("src-tauri/src/lib.rs", REPO), "utf8")).toMatch(/#\[cfg\(test\)\]\n(?:pub(?:\(crate\))? )?mod test_support;/);
    expect(egress(sources)).toEqual(allowed);
  });

  const LIB = "src-tauri/src/lib.rs";
  const added = (line: string) => ({ ...sources, [LIB]: `${sources[LIB]}\nfn ping() { ${line} }\n` });
  it.each([
    ["a ping through the shared client", 'crate::supervisor::spawn_once("ping", "ping", || { crate::tls::rustls_http_client_builder() });'],
    ["a client of its own", "reqwest::Client::new().post(url);"],
    ["an imported client", "use reqwest::Client; Client::new().post(url);"],
    ["the updater's client borrowed", "crate::desktop::updater::updater_http_client(timeout)?;"],
    ["a raw socket", "std::net::TcpStream::connect((host, 443))?;"],
    ["a datagram", 'std::net::UdpSocket::bind("0.0.0.0:0")?;'],
    ["curl by name", 'Command::new("curl").arg(url);'],
    ["a new HTTP crate", "ureq::post(url).call()?;"],
  ])("refuses %s added at startup", (_name, line) => {
    expect(egress(added(line))).not.toEqual(allowed);
  });

  it("reads the code that follows a test module, and not the module", () => {
    const connect = "std::net::TcpStream::connect(address);";
    const module = `#[cfg(test)]\nmod tests {\n    fn probe() { ${connect} }\n}\n`;
    expect(egress({ [LIB]: production(`fn a() {}\n${module}`) })).toEqual({});
    expect(egress({ [LIB]: production(`fn a() {}\n${module}fn ping() { ${connect} }\n`) })).toEqual({ [`${LIB} TcpStream::connect`]: 1 });
  });
});
