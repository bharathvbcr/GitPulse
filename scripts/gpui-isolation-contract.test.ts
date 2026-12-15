/**
 * Stage 1 GPUI isolation contract:
 *
 * Until the owner signs off on the Stage 1 exit gate recorded in
 * `docs/GPUI_TRADEOFF_LEDGER.md`, the shipping Tauri desktop app and the four
 * headless binaries (`wayloded`, `waylode-mcp`, `waylode-hook`, `waylode-ptyd`)
 * must carry zero `gpui` or GPUI transitive crates in `src-tauri/Cargo.toml`
 * and `src-tauri/Cargo.lock`.
 *
 * All GPUI terminal spike work lives in the standalone Cargo workspace at
 * `experiments/gpui-terminal/` with its own `Cargo.lock` and optional scoped
 * `rust-toolchain.toml`.
 */
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const SRC_TAURI_CARGO_TOML = path.join(REPO_ROOT, "src-tauri", "Cargo.toml");
const SRC_TAURI_CARGO_LOCK = path.join(REPO_ROOT, "src-tauri", "Cargo.lock");
const EXPERIMENT_DIR = path.join(REPO_ROOT, "experiments", "gpui-terminal");
const EXPERIMENT_CARGO_TOML = path.join(EXPERIMENT_DIR, "Cargo.toml");
const EXPERIMENT_CARGO_LOCK = path.join(EXPERIMENT_DIR, "Cargo.lock");
const ROOT_TOOLCHAIN = path.join(REPO_ROOT, "rust-toolchain.toml");

const GPUI_CRATE_RE = /^gpui(?:$|[-_])/i;

/** Strip TOML `#` comments outside double- or single-quoted strings. */
function stripTomlComment(line: string): string {
  let inDouble = false;
  let inSingle = false;
  let escaped = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (inDouble) {
      if (ch === "\\") escaped = true;
      else if (ch === '"') inDouble = false;
      continue;
    }
    if (inSingle) {
      if (ch === "'") inSingle = false;
      continue;
    }
    if (ch === '"') inDouble = true;
    else if (ch === "'") inSingle = true;
    else if (ch === "#") return line.slice(0, i);
  }
  return line;
}

/**
 * Parses a Cargo.toml string and returns any `gpui` / `gpui_*` / `gpui-*`
 * crate references in dependency, patch, or feature tables.
 */
export function findGpuiInCargoToml(manifest: string): string[] {
  const hits: string[] = [];
  const lines = manifest.split(/\r?\n/);
  let section = "";

  for (const rawLine of lines) {
    const line = stripTomlComment(rawLine).trim();
    if (!line) continue;

    const header = /^\[(.+)\]$/.exec(line);
    if (header) {
      section = header[1].trim();
      // Catch `[dependencies.gpui]`, `[target.'...'.dependencies.gpui_platform]`, etc.
      const subtableDep = /(?:^|\.)(?:dev-|build-)?dependencies\.([A-Za-z0-9_-]+)$/.exec(section);
      if (subtableDep && GPUI_CRATE_RE.test(subtableDep[1])) {
        hits.push(`${section}`);
      }
      continue;
    }

    const isDepOrPatch =
      /(?:^|\.)(?:dev-|build-)?dependencies(?:\.[^.]+)?$/.test(section) ||
      /^patch\./.test(section);
    const isFeatures = section === "features";

    if (isDepOrPatch) {
      // Key on LHS: `gpui = ...` or `"gpui_platform" = ...`
      const keyMatch = /^["']?([A-Za-z0-9_-]+)["']?\s*=/.exec(line);
      if (keyMatch && GPUI_CRATE_RE.test(keyMatch[1])) {
        hits.push(`${section}:${keyMatch[1]}`);
      }
      // Renamed package: `foo = { package = "gpui", ... }` or `package = "gpui"`
      const pkgMatch = /\bpackage\s*=\s*["']([^"']+)["']/.exec(line);
      if (pkgMatch && GPUI_CRATE_RE.test(pkgMatch[1])) {
        hits.push(`${section}:package=${pkgMatch[1]}`);
      }
    } else if (isFeatures) {
      const keyMatch = /^["']?([A-Za-z0-9_-]+)["']?\s*=/.exec(line);
      if (keyMatch && GPUI_CRATE_RE.test(keyMatch[1])) {
        hits.push(`features:${keyMatch[1]}`);
      }
      for (const depRef of line.matchAll(/["'](?:dep:)?(gpui(?:[-_][A-Za-z0-9_-]+)?)["']/gi)) {
        hits.push(`features:${depRef[1]}`);
      }
    }
  }

  return [...new Set(hits)];
}

/**
 * Parses a Cargo.lock string and returns every resolved `[[package]]` name
 * matching `gpui`, `gpui_*`, or `gpui-*`.
 */
export function findGpuiInCargoLock(lockfile: string): string[] {
  const hits: string[] = [];
  const blocks = lockfile.split(/^\[\[package\]\]/m).slice(1);
  for (const block of blocks) {
    const nameMatch = /^\s*name\s*=\s*"([^"]+)"/m.exec(block);
    if (nameMatch && GPUI_CRATE_RE.test(nameMatch[1])) {
      hits.push(nameMatch[1]);
    }
  }
  return [...new Set(hits)];
}

describe("Stage 1 GPUI isolation contract", () => {
  const cargoToml = readFileSync(SRC_TAURI_CARGO_TOML, "utf8");
  const cargoLock = readFileSync(SRC_TAURI_CARGO_LOCK, "utf8");

  it("rejects any gpui crate in src-tauri/Cargo.toml before Stage 1 sign-off", () => {
    expect(findGpuiInCargoToml(cargoToml)).toEqual([]);
  });

  it("rejects any direct or transitive gpui crate in src-tauri/Cargo.lock", () => {
    expect(findGpuiInCargoLock(cargoLock)).toEqual([]);
  });

  it("keeps experiments/gpui-terminal excluded from src-tauri/Cargo.toml", () => {
    expect(cargoToml).not.toContain("experiments/gpui-terminal");
    expect(cargoToml).not.toContain("gpui-terminal");
  });

  it("maintains a standalone Cargo workspace and Cargo.lock under experiments/gpui-terminal/", () => {
    expect(existsSync(EXPERIMENT_CARGO_TOML), "experiments/gpui-terminal/Cargo.toml must exist").toBe(
      true,
    );
    expect(existsSync(EXPERIMENT_CARGO_LOCK), "experiments/gpui-terminal/Cargo.lock must exist").toBe(
      true,
    );

    const experimentToml = readFileSync(EXPERIMENT_CARGO_TOML, "utf8");
    expect(experimentToml).toMatch(/^\[workspace\]/m);
    expect(experimentToml).toMatch(/waylode-vt\s*=\s*\{\s*path\s*=\s*"\.\.\/\.\.\/src-tauri\/crates\/waylode-vt"/);
  });

  it("keeps root rust-toolchain.toml pinned to 1.100.0 for src-tauri", () => {
    const toolchain = readFileSync(ROOT_TOOLCHAIN, "utf8");
    expect(toolchain).toMatch(/^\s*channel\s*=\s*"1\.100\.0"/m);
  });
});

describe("GPUI isolation parser fixtures", () => {
  it("fails when a fixture adds gpui to Cargo.toml [dependencies]", () => {
    const fixture = `
[package]
name = "waylode"

[dependencies]
serde = "1.0"
gpui = "0.2.2"
`;
    expect(findGpuiInCargoToml(fixture)).toEqual(["dependencies:gpui"]);
  });

  it("fails when a fixture adds gpui_platform, renamed package, or [patch.crates-io] entry", () => {
    const fixture = `
[target.'cfg(target_os = "macos")'.dependencies]
gpui_platform = "0.2"
ui_kit = { package = "gpui-component", version = "0.1" }

[patch.crates-io]
gpui = { git = "https://github.com/zed-industries/zed" }
`;
    expect(findGpuiInCargoToml(fixture)).toEqual([
      "target.'cfg(target_os = \"macos\")'.dependencies:gpui_platform",
      "target.'cfg(target_os = \"macos\")'.dependencies:package=gpui-component",
      "patch.crates-io:gpui",
    ]);
  });

  it("fails when a fixture adds gpui or transitive gpui_* packages to Cargo.lock", () => {
    const fixture = `
version = 4

[[package]]
name = "serde"
version = "1.0.219"

[[package]]
name = "gpui"
version = "0.2.2"

[[package]]
name = "gpui_macros"
version = "0.2.2"
`;
    expect(findGpuiInCargoLock(fixture)).toEqual(["gpui", "gpui_macros"]);
  });

  it("ignores comments that merely mention gpui", () => {
    const fixture = `
[dependencies]
# Do not add gpui here before Stage 1 sign-off
serde = "1.0" # gpui lives in experiments/gpui-terminal/
`;
    expect(findGpuiInCargoToml(fixture)).toEqual([]);
  });
});
