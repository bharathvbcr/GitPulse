import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { beforeAll, describe, expect, it } from "vitest";
import {
  compileWireSchemaBundle,
  loadWireSchemaBundleFromCargo,
  runGenerateWireSchemas,
} from "./generate-wire-schemas.mjs";

const GENERATED_DIR = path.resolve(
  import.meta.dirname,
  "../packages/waylode-core/src/protocol/generated",
);

// Cold Cargo builds of `waylode-protocol --features schema-export` (e.g. in
// coverage.yml or frontend-only CI jobs where waylode-protocol/target is not
// cached) take ~20-60s, exceeding Vitest's default 5s test timeout.
const CARGO_SCHEMA_LOAD_TIMEOUT_MS = 180_000;

describe("generate-wire-schemas.mjs", { timeout: 30_000 }, () => {
  let bundle: ReturnType<typeof loadWireSchemaBundleFromCargo>;

  beforeAll(() => {
    bundle = loadWireSchemaBundleFromCargo();
  }, CARGO_SCHEMA_LOAD_TIMEOUT_MS);

  it("matches checked-in generated files deterministically with zero drift", () => {
    const first = compileWireSchemaBundle(bundle);
    const second = compileWireSchemaBundle(bundle);
    expect(first).toEqual(second);

    const check = runGenerateWireSchemas({ check: true, bundle });
    expect(check.ok).toBe(true);
    expect(check.drifted).toEqual([]);
  });

  it("emits pure TypeScript with zero DOM, Svelte, React Native, or Tauri imports", () => {
    const wireTs = readFileSync(path.join(GENERATED_DIR, "wire.ts"), "utf8");
    const indexTs = readFileSync(path.join(GENERATED_DIR, "index.ts"), "utf8");
    for (const content of [wireTs, indexTs]) {
      expect(content).not.toMatch(/from\s+["'](?:react-native|svelte|@tauri-apps|expo)/);
      expect(content).not.toMatch(/\b(?:window|document|navigator)\b/);
    }
  });

  it("detects schema drift when a Rust wire field name diverges from generated files", () => {
    const tempDir = mkdtempSync(path.join(tmpdir(), "waylode-wire-drift-"));
    try {
      const generated = runGenerateWireSchemas({ check: false, outputDir: tempDir, bundle });
      expect(generated.ok).toBe(false); // newly written into empty dir

      const cleanCheck = runGenerateWireSchemas({ check: true, outputDir: tempDir, bundle });
      expect(cleanCheck.ok).toBe(true);
      expect(cleanCheck.drifted).toEqual([]);

      // Simulate a Rust schema rename without regenerating TypeScript bindings.
      const mutated = structuredClone(bundle);
      const inboxVariant = mutated.schemas.ControlPlaneEvent.oneOf.find(
        (variant: { properties?: { type?: { const?: string } } }) =>
          variant?.properties?.type?.const === "inbox_snapshot",
      );
      expect(inboxVariant).toBeDefined();
      inboxVariant.properties.open_tickets = inboxVariant.properties.open_approvals;
      delete inboxVariant.properties.open_approvals;
      inboxVariant.required = inboxVariant.required.map((key: string) =>
        key === "open_approvals" ? "open_tickets" : key,
      );

      const driftCheck = runGenerateWireSchemas({
        check: true,
        outputDir: tempDir,
        bundle: mutated,
      });
      expect(driftCheck.ok).toBe(false);
      expect(driftCheck.drifted.length).toBeGreaterThan(0);

      // Also verify hand-editing a generated file triggers drift detection.
      const wirePath = path.join(tempDir, "wire.ts");
      writeFileSync(wirePath, readFileSync(wirePath, "utf8") + "\n// manual drift\n", "utf8");
      const manualDrift = runGenerateWireSchemas({ check: true, outputDir: tempDir, bundle });
      expect(manualDrift.ok).toBe(false);
    } finally {
      rmSync(tempDir, { recursive: true, force: true });
    }
  });
});
