/**
 * Contract test for the opt-in `remote-relay` Cargo feature gate:
 * - Default (`gui`) and `--no-default-features` headless OSS builds must not
 *   enable `remote-relay` or link `tokio-tungstenite`.
 * - `src-tauri/src/lib.rs` must gate `pub mod remote;` behind
 *   `#[cfg(feature = "remote-relay")]`.
 * - Hosted relay integration tests (`cred_broker_integration`,
 *   `remote_relay_e2e`) must declare `required-features = ["remote-relay"]`.
 * - No production source file in `src-tauri/src/remote/` or `apps/mobile/src/`
 *   may hardcode `wss://relay.gitpulse.dev`.
 */
import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
const libRs = readFileSync(path.join(REPO_ROOT, "src-tauri", "src", "lib.rs"), "utf8");
const waylodedRs = readFileSync(
  path.join(REPO_ROOT, "src-tauri", "src", "bin", "wayloded.rs"),
  "utf8",
);

function table(name: string): string {
  const header = `[${name}]`;
  const lines = cargo.split("\n");
  const start = lines.findIndex((line) => line.trim() === header);
  if (start < 0) return "";
  const body: string[] = [];
  for (const line of lines.slice(start + 1)) {
    if (/^\s*\[/.test(line)) break;
    if (!line.trim().startsWith("#")) body.push(line);
  }
  return body.join("\n");
}

function collectFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = path.join(dir, entry);
    const stat = statSync(full);
    if (stat.isDirectory()) {
      out.push(...collectFiles(full));
    } else {
      out.push(full);
    }
  }
  return out;
}

describe("remote-relay Cargo feature gate", () => {
  const features = table("features");
  const deps = table("dependencies");

  it("defines remote-relay with dep:tokio-tungstenite and keeps it off in default", () => {
    const defaultLine = /^\s*default\s*=\s*\[([^\]]*)\]/ms.exec(features)?.[1] ?? "";
    expect(defaultLine).not.toContain("remote-relay");

    const relayFeature = /^\s*remote-relay\s*=\s*\[([^\]]*)\]/ms.exec(features)?.[1] ?? "";
    expect(relayFeature).toContain('"dep:tokio-tungstenite"');
  });

  it("marks tokio-tungstenite optional and enables it only under remote-relay", () => {
    const entry = /^\s*tokio-tungstenite\s*=\s*(.+)$/m.exec(deps)?.[1] ?? "";
    expect(entry, "tokio-tungstenite must be declared in [dependencies]").not.toBe("");
    expect(entry).toMatch(/optional\s*=\s*true/);

    const otherFeatures = features.replace(/^\s*remote-relay\s*=\s*\[[^\]]*\]/ms, "");
    expect(otherFeatures).not.toContain("dep:tokio-tungstenite");
  });

  it("gates pub mod remote behind #[cfg(feature = \"remote-relay\")] in src-tauri/src/lib.rs", () => {
    expect(libRs).toMatch(/#\[cfg\(feature = "remote-relay"\)\]\s*pub mod remote;/);
  });

  it("gates wayloded --relay dispatch behind #[cfg(feature = \"remote-relay\")]", () => {
    expect(waylodedRs).toMatch(/#\[cfg\(feature = "remote-relay"\)\]\s*fn run_relay_command/);
    expect(waylodedRs).toMatch(/#\[cfg\(not\(feature = "remote-relay"\)\)\]\s*fn run_relay_command/);
  });

  it("gates relay integration tests behind required-features = [\"remote-relay\"]", () => {
    for (const testName of ["cred_broker_integration", "remote_relay_e2e"]) {
      const block =
        new RegExp(`\\[\\[test\\]\\]\\s*name = "${testName}"([\\s\\S]*?)(?=\\n\\[|$)`).exec(
          cargo,
        )?.[1] ?? "";
      expect(block, `${testName} must be declared in Cargo.toml`).not.toBe("");
      expect(block).toMatch(/required-features\s*=\s*\["remote-relay"\]/);
    }
  });

  it("contains no hardcoded wss://relay.gitpulse.dev URL in remote or mobile production sources", () => {
    const dirs = [
      path.join(REPO_ROOT, "src-tauri", "src", "remote"),
      path.join(REPO_ROOT, "apps", "mobile", "src"),
    ];
    const offenders: string[] = [];
    for (const dir of dirs) {
      for (const file of collectFiles(dir)) {
        if (file.endsWith("tests.rs") || file.includes("__tests__")) continue;
        const content = readFileSync(file, "utf8");
        if (content.includes("wss://relay.gitpulse.dev")) {
          offenders.push(path.relative(REPO_ROOT, file));
        }
      }
    }
    expect(offenders).toEqual([]);
  });
});
