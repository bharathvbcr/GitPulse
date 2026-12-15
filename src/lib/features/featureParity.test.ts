import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  BACKGROUND_FEATURES,
  FEATURE_CATALOG,
  HIDE_FEATURES,
  MODULE_CAPABILITY_REGISTRY,
  PINNED_FEATURES,
  REGISTERED_MODULES,
  SURFACE_FEATURES,
  WORKER_MODULE_DEPENDENCIES,
  isWorkerActive,
  type NamedFeature,
} from "./catalog";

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

/** The id list Rust declares as `pub const <name>: &[&str]`, or null when it is missing. */
function rustIds(name: string): string[] | null {
  const source = readFileSync(
    new URL("../../../src-tauri/src/tool_config.rs", import.meta.url),
    "utf8",
  );
  const found = new RegExp(`pub const ${name}:\\s*&\\[&str\\]\\s*=\\s*&\\[([^\\]]*)\\]`).exec(source);
  return found === null ? null : [...found[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

describe.each([
  ["KNOWN_SURFACE_FEATURES", SURFACE_FEATURES],
  ["KNOWN_HIDE_FEATURES", HIDE_FEATURES],
] as [string, readonly NamedFeature[]][])("%s parity with Rust", (name, catalog) => {
  it("lists exactly the TS catalog's ids", () => {
    const rust = rustIds(name);
    expect(rust, `${name} is not in tool_config.rs`).not.toBeNull();
    expect([...(rust ?? [])].sort()).toEqual(catalog.map((feature) => feature.id).sort());
  });
});

/** Rust's `validate_feature_id` shape, as the contract schema states it. */
const ID_SHAPE = /^(view:[a-z]+|section:[a-z]+:[a-z]+|(bg|surface|hide):-*[a-z][a-z-]*)$/;

describe("the one feature id grammar", () => {
  it("gives every catalog id a shape Rust accepts and the schema states", () => {
    for (const entry of FEATURE_CATALOG) {
      expect(entry.id, entry.id).toMatch(ID_SHAPE);
      expect(entry.id.length).toBeLessThanOrEqual(64);
    }
    const schema = JSON.parse(
      readFileSync(
        new URL(
          "../../../specs/005-feature-enablement-and-mods/contracts/feature-settings.schema.json",
          import.meta.url,
        ),
        "utf8",
      ),
    ) as { properties: { disabled: { items: { pattern: string } } } };
    expect(schema.properties.disabled.items.pattern).toBe(ID_SHAPE.source);
  });

  it("needs a letter after bg:, surface: and hide:", () => {
    for (const bad of ["hide:-", "surface:--", "bg:-", "hide:", "hide:1"]) {
      expect(bad, bad).not.toMatch(ID_SHAPE);
    }
    for (const good of ["hide:host-load", "surface:fleet", "bg:ci-watch", "bg:-a"]) {
      expect(good, good).toMatch(ID_SHAPE);
    }
  });

  it("lists each id once", () => {
    const ids = FEATURE_CATALOG.map((entry) => entry.id);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it("labels every hide:* id as a hide and says what keeps running", () => {
    for (const entry of HIDE_FEATURES) {
      expect(entry.id.startsWith("hide:")).toBe(true);
      expect(entry.label.startsWith("Hide")).toBe(true);
      expect(entry.summary).toMatch(/keeps? /);
    }
  });
});

describe("module capability registry parity with Rust", () => {
  const source = readFileSync(
    new URL("../../../src-tauri/src/tool_config.rs", import.meta.url),
    "utf8",
  );

  function parseRustWorkerDeps(): Record<string, string[]> | null {
    const block = /pub const WORKER_MODULE_DEPENDENCIES:\s*&\[\(&str,\s*&\[&str\]\)\]\s*=\s*&\[([\s\S]*?)\];/.exec(
      source,
    );
    if (!block) return null;
    const result: Record<string, string[]> = {};
    for (const match of block[1].matchAll(/\(\s*"([^"]+)"\s*,\s*&\[([^\]]*)\]\s*\)/g)) {
      const workerId = match[1];
      const deps = [...match[2].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
      result[workerId] = deps;
    }
    return result;
  }

  it("registers every background worker in MODULE_CAPABILITY_REGISTRY", () => {
    const registeredWorkers = new Set(REGISTERED_MODULES.flatMap((m) => m.workerIds));
    for (const bg of BACKGROUND_FEATURES) {
      expect(
        registeredWorkers.has(bg.id as never),
        `background worker ${bg.id} has no MODULE_CAPABILITY_REGISTRY entry`,
      ).toBe(true);
    }
    for (const workerId of registeredWorkers) {
      expect(
        BACKGROUND_FEATURES.some((bg) => bg.id === workerId),
        `registry worker ${workerId} is missing from BACKGROUND_FEATURES`,
      ).toBe(true);
    }
  });

  it("never registers a pinned core feature as an optional module", () => {
    const pinned = new Set(PINNED_FEATURES.map((entry) => entry.id));
    for (const mod of REGISTERED_MODULES) {
      for (const featureId of mod.featureIds) {
        expect(pinned.has(featureId), `pinned feature ${featureId} in module ${mod.id}`).toBe(
          false,
        );
      }
    }
  });

  it("mirrors worker-to-module dependencies identically in Rust tool_config.rs", () => {
    const rust = parseRustWorkerDeps();
    expect(rust, "WORKER_MODULE_DEPENDENCIES is not in tool_config.rs").not.toBeNull();
    const tsKeys = Object.keys(WORKER_MODULE_DEPENDENCIES).sort();
    const rustKeys = Object.keys(rust ?? {}).sort();
    expect(rustKeys).toEqual(tsKeys);
    for (const workerId of tsKeys) {
      expect([...(rust?.[workerId] ?? [])].sort(), workerId).toEqual(
        [...WORKER_MODULE_DEPENDENCIES[workerId as keyof typeof WORKER_MODULE_DEPENDENCIES]].sort(),
      );
    }
  });

  it("marks a worker inactive when either the worker or any owning module feature is disabled", () => {
    expect(isWorkerActive("bg:devmap-live-refresh", [])).toBe(true);
    expect(isWorkerActive("bg:devmap-live-refresh", ["bg:devmap-live-refresh"])).toBe(false);
    expect(isWorkerActive("bg:devmap-live-refresh", ["section:code:map"])).toBe(false);
    expect(isWorkerActive("bg:devmap-live-refresh", ["view:code"])).toBe(false);
    expect(isWorkerActive("bg:docs-live-refresh", ["section:code:map"])).toBe(false);
    expect(isWorkerActive("bg:docs-live-refresh", ["view:code"])).toBe(false);
    expect(isWorkerActive("bg:metrics-refresh", ["view:insights"])).toBe(false);
    expect(isWorkerActive("bg:ci-watch", ["surface:fleet"])).toBe(false);
    expect(isWorkerActive("bg:ci-watch", ["surface:tasks"])).toBe(false);
    expect(MODULE_CAPABILITY_REGISTRY.mavi.workerIds).toEqual([]);
  });
});
