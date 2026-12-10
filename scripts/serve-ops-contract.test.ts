import { execFileSync } from "node:child_process";
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * GitPulse (Waylode) is a consumer of Manvi's `manvi serve` seam; Manvi owns
 * the canonical OpenRPC IDL (`contracts/serve.openrpc.json`).
 *
 * Instead of scraping Rust structs with regular expressions, Waylode consumes
 * the generated `manvi-serve-sdk` crate (`src-tauri/crates/manvi-serve-sdk`),
 * re-exports it from `src-tauri/src/harness/protocol.rs`, and verifies wire
 * conformance by executing the Rust SDK's black-box NDJSON fixture suite
 * (`contracts/serve.conformance.ndjson`).
 */

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const read = (...parts: string[]) => readFileSync(path.join(REPO, ...parts), "utf8");

interface OpenRPCSpec {
  openrpc: string;
  info: { "x-manvi-protocol": number };
  methods: Array<{
    name: string;
    "x-availability": "always" | "optional";
  }>;
  "x-error-codes": Array<{ code: string; go_name: string; rust_name: string }>;
}

const openrpc: OpenRPCSpec = JSON.parse(read("contracts", "serve.openrpc.json"));
const protocolRs = read("src-tauri", "src", "harness", "protocol.rs");
const hostedRs = read("src-tauri", "src", "harness", "hosted.rs");
const sidecarRs = read("src-tauri", "src", "harness", "sidecar.rs");

function findManviRoot(): string | undefined {
  const roots = [
    process.env.GITPULSE_MANVI_ROOT,
    path.resolve(REPO, "..", "Manvi"),
    path.resolve(REPO, "..", "..", "..", "..", "Manvi"),
  ];
  return roots.find(
    (root) => root && existsSync(path.join(root, "contracts", "serve.openrpc.json")),
  );
}

describe("schema-first serve IDL and generated Rust SDK", () => {
  it("carries the v1 OpenRPC IDL covering all 91 operations and 21 error codes", () => {
    expect(openrpc.info["x-manvi-protocol"]).toBe(1);
    expect(openrpc.methods.length).toBe(91);
    const always = openrpc.methods.filter((m) => m["x-availability"] === "always");
    const optional = openrpc.methods.filter((m) => m["x-availability"] === "optional");
    expect(always.length).toBe(8);
    expect(optional.length).toBe(83);
    expect(openrpc["x-error-codes"].length).toBe(21);
  });

  it("matches Manvi's canonical IDL, fixtures, and generated Rust SDK when Manvi is checked out beside this repo", () => {
    const manvi = findManviRoot();
    if (!manvi) return;
    for (const rel of [
      "contracts/serve.openrpc.json",
      "contracts/serve.ops.schema.json",
      "contracts/serve.conformance.ndjson",
    ]) {
      expect(read(rel), `${rel} drifted from Manvi`).toBe(
        readFileSync(path.join(manvi, rel), "utf8"),
      );
    }
    expect(
      read("src-tauri", "crates", "manvi-serve-sdk", "src", "lib.rs"),
      "generated manvi-serve-sdk drifted from Manvi",
    ).toBe(readFileSync(path.join(manvi, "contracts", "gen", "rust", "lib.rs"), "utf8"));
  });

  it("re-exports the generated SDK from harness/protocol.rs with no hand-maintained wire structs", () => {
    expect(protocolRs).toContain("pub use manvi_serve_sdk::*;");
    expect(protocolRs).not.toMatch(/\bpub struct\s+(?:Request|Response|WireError|HelloResult|OpLimit|RawDecision|ProbeResult|PrepareResult|SettleResult|ScanResult)\b/);
    expect(protocolRs).not.toMatch(/\bpub const OP_/);
  });

  it("probes socket serving via structured VersionCapabilities instead of CLI --help scraping", () => {
    expect(hostedRs).toContain("caps.supports_socket_serve()");
    expect(hostedRs).toContain("pub(crate) type ServeStatus = super::protocol::ServeStatusResult;");
    expect(hostedRs).toContain("pub(crate) use super::protocol::ServeJob;");
    expect(hostedRs).not.toContain('"--listen"');
    expect(hostedRs).not.toContain("serve --help");
    expect(sidecarRs).toContain('command.args(["version", "--json"])');
    expect(sidecarRs).toContain("serde_json::from_slice::<VersionCapabilities>");
    expect(sidecarRs).not.toContain('"serve", "--help"');
  });

  it("only allows IDL-declared operations in the profile worker allowlist", () => {
    const served = new Set(openrpc.methods.map((m) => m.name));
    const allow =
      /matches!\(\s*op,([\s\S]*?)\)\s*\{\s*return Err\(HarnessError::Protocol\(\s*"unsupported profile worker operation"/.exec(
        sidecarRs,
      );
    expect(allow, "profile worker allowlist not found").not.toBeNull();
    const ops = [...allow![1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    expect(ops.length).toBeGreaterThan(0);
    expect(ops.filter((op) => !served.has(op))).toEqual([]);
  });

  it("passes the Rust SDK black-box NDJSON wire conformance suite", () => {
    const manifest = path.join(REPO, "src-tauri", "crates", "manvi-serve-sdk", "Cargo.toml");
    const output = execFileSync("cargo", ["test", "--manifest-path", manifest], {
      cwd: REPO,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    expect(output).toContain("test result: ok.");
  });
});
