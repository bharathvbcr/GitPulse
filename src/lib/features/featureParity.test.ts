import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { BACKGROUND_FEATURES, PINNED_FEATURES } from "./catalog";

/**
 * SC-005: Rust owns the background ids (`KNOWN_BACKGROUND_FEATURES` in
 * tool_config.rs); the TS catalog mirrors them. Either side gaining an id the
 * other lacks fails here.
 */
describe("background feature parity with Rust", () => {
  const source = readFileSync(
    new URL("../../../src-tauri/src/tool_config.rs", import.meta.url),
    "utf8",
  );
  const literal = /pub const KNOWN_BACKGROUND_FEATURES:\s*&\[&str\]\s*=\s*&\[([^\]]*)\]/.exec(source);

  it("finds the Rust constant", () => {
    expect(literal, "KNOWN_BACKGROUND_FEATURES is not in tool_config.rs").not.toBeNull();
  });

  const rust = [...(literal?.[1] ?? "").matchAll(/"([^"]+)"/g)].map((m) => m[1]);
  const ts = BACKGROUND_FEATURES.map((feature) => feature.id);

  it("lists every Rust id in the TS catalog", () => {
    expect(rust.length).toBeGreaterThan(0);
    expect(ts).toEqual(expect.arrayContaining(rust));
  });

  it("lists no TS id Rust does not know", () => {
    expect(rust).toEqual(expect.arrayContaining(ts));
    expect(new Set(ts).size).toBe(ts.length);
  });

  // Rust leaves pinned ids out of what cmd_features and waylode_status report.
  const pinned = /pub const PINNED_FEATURES:\s*&\[&str\]\s*=\s*&\[([^\]]*)\]/.exec(source);
  it("pins the same ids on both sides", () => {
    expect(pinned, "PINNED_FEATURES is not in tool_config.rs").not.toBeNull();
    const rustPinned = [...(pinned?.[1] ?? "").matchAll(/"([^"]+)"/g)].map((m) => m[1]);
    expect([...rustPinned].sort()).toEqual(PINNED_FEATURES.map((entry) => entry.id).sort());
  });
});
