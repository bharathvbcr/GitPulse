import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { RUN_KINDS } from "../src/lib/workbench/vocabulary";
import { isRunKind } from "../src/lib/workbench/taskHandoff";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEVCOUNCIL_ROOT = process.env.GITPULSE_DEVCOUNCIL_ROOT || path.join(ROOT, "..", "DevCouncil");

function rustRunKinds(filePath: string): string[] {
  const source = readFileSync(filePath, "utf8");
  const match = source.match(/pub const RUN_KINDS:\s*&\[&str\]\s*=\s*&\[([^\]]+)\]/);
  if (!match) throw new Error(`RUN_KINDS constant not found in ${filePath}`);
  return [...match[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]).sort();
}

describe("RunKind parity contract", () => {
  it("matches vendored dc-store RUN_KINDS and isRunKind guard", () => {
    const tsKinds = [...RUN_KINDS].sort();
    const vendoredKinds = rustRunKinds(
      path.join(ROOT, "src-tauri/vendored/dc-store/src/workbench/runs.rs"),
    );
    expect(tsKinds).toEqual(vendoredKinds);
    expect(tsKinds).toContain("mavi");

    for (const kind of RUN_KINDS) {
      expect(isRunKind(kind)).toBe(true);
    }
    expect(isRunKind("unknown_kind")).toBe(false);
  });

  it("matches sibling DevCouncil dc-store RUN_KINDS when checked out", () => {
    const upstream = path.join(DEVCOUNCIL_ROOT, "rust/dc-store/src/workbench/runs.rs");
    if (!existsSync(upstream)) return;
    expect([...RUN_KINDS].sort()).toEqual(rustRunKinds(upstream));
  });
});
