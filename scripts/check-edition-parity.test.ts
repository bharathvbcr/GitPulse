// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  buildDenylistJson,
  checkLabsDenylistCoverage,
  checkLicenseBoundary,
  checkLocalContractChecksum,
  checkLocalDcStoreSchemaVersion,
  checkPrimaryLabsSymbolScan,
  checkPublicBoundaryDenylist,
  checkRelayCapabilityParity,
  checkSharedSvelteParity,
  checkSiblingContractParity,
  checkSiblingDcStoreParity,
  checkSiblingInstallerParity,
  collect,
  computeLabsOnlyPaths,
  deniedPathsIn,
  hashBoundaryPath,
  parseArgs,
  readDenylist,
  summarize,
} from "./check-edition-parity.mjs";
import {
  checkoutsPersistingCredentials,
  hasWorkflowLevelPermissions,
  unpinnedActions,
} from "./check-workflows.mjs";

const tempDirs: string[] = [];

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

function writeFile(root: string, rel: string, content: string): void {
  const full = path.join(root, rel);
  mkdirSync(path.dirname(full), { recursive: true });
  writeFileSync(full, content, "utf8");
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("check-edition-parity (GitPulse Primary)", () => {
  // Reads and scans every source file in the checkout: 5.4 s on a Windows
  // runner, past the 5 s default.
  it("passes on the current GitPulse checkout in --mode primary with zero absent rows", { timeout: 60_000 }, () => {
    const result = collect({ mode: "primary" });
    const { ok, summary } = summarize(result.rows);
    expect(ok, summary).toBe(true);
    expect(result.rows.length).toBeGreaterThanOrEqual(3);
    for (const row of result.rows) {
      expect(row.verdict, `${row.reader}: ${row.detail}`).toBe("match");
    }
  });

  it("fails in --mode primary when a denylisted Labs path is introduced", () => {
    const repo = makeTempDir("primary-deny-");
    writeFile(
      repo,
      "contracts/public-boundary-denylist.json",
      buildDenylistJson(["cloud", "src-tauri/src/commands/labs.rs"]),
    );
    writeFile(repo, "src-tauri/src/commands/labs.rs", "// leaked labs command\n");

    const row = checkPublicBoundaryDenylist(repo);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("src-tauri/src/commands/labs.rs");
  });

  it("passes denylist check when all denylisted Labs paths are absent", () => {
    const repo = makeTempDir("primary-clean-");
    writeFile(
      repo,
      "contracts/public-boundary-denylist.json",
      buildDenylistJson(["cloud", "src-tauri/src/commands/labs.rs"]),
    );

    const row = checkPublicBoundaryDenylist(repo);
    expect(row.verdict).toBe("match");
  });

  it("fails unverifiable when public-boundary-denylist.json is missing", () => {
    const repo = makeTempDir("primary-missing-deny-");
    const row = checkPublicBoundaryDenylist(repo);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("public-boundary-denylist.json");
  });

  it("fails when public-boundary-denylist.json checksum mismatches contracts/CHECKSUMS", () => {
    const repo = makeTempDir("primary-deny-sum-");
    const contract = '{"schema_version":1}\n';
    const denylist = buildDenylistJson(["cloud"]);
    writeFile(repo, "contracts/edition-boundary.schema.json", contract);
    writeFile(repo, "specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json", contract);
    writeFile(repo, "contracts/public-boundary-denylist.json", denylist);
    const contractHash = createHash("sha256").update(contract).digest("hex");
    const wrongDenyHash = createHash("sha256").update("tampered").digest("hex");
    writeFile(
      repo,
      "contracts/CHECKSUMS",
      `${contractHash}  edition-boundary.schema.json\n${wrongDenyHash}  public-boundary-denylist.json\n`,
    );

    const row = checkLocalContractChecksum(repo);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("public-boundary-denylist.json");
  });

  it("enforces local-only Tier::Free in Primary and full Tier::as_str parity in Labs", () => {
    const repo = makeTempDir("primary-tier-");
    writeFile(
      repo,
      "contracts/edition-boundary.schema.json",
      JSON.stringify({
        examples: [
          {
            wire_tiers: [
              { tier_id: "free", capabilities: ["share_receiving_inbox"] },
              { tier_id: "pro", capabilities: ["device_sync"] },
            ],
          },
        ],
      }),
    );
    writeFile(
      repo,
      "src-tauri/src/remote/config.rs",
      `
      pub enum Tier { Free }
      impl Tier {
        pub fn as_str(self) -> &'static str {
          match self {
            Tier::Free => "free",
          }
        }
      }
      `,
    );

    const primaryRow = checkRelayCapabilityParity(repo, "primary");
    expect(primaryRow.verdict).toBe("match");

    const labsRow = checkRelayCapabilityParity(repo, "labs");
    expect(labsRow.verdict).toBe("stale");
    expect(labsRow.detail).toContain("pro");

    writeFile(
      repo,
      "src-tauri/src/remote/config.rs",
      `
      pub enum Tier { Free, Pro }
      impl Tier {
        pub fn as_str(self) -> &'static str {
          match self {
            Tier::Free => "free",
            Tier::Pro => "pro",
          }
        }
      }
      `,
    );
    const leakedPrimary = checkRelayCapabilityParity(repo, "primary");
    expect(leakedPrimary.verdict).toBe("stale");
    expect(leakedPrimary.detail).toContain("pro");
  });

  it("fails closed under --mode labs --require-sibling when sibling checkout is missing", () => {
    const repo = makeTempDir("labs-req-sibling-");
    const contract = JSON.stringify({
      examples: [{ wire_tiers: [{ tier_id: "free", capabilities: ["share_receiving_inbox"] }] }],
    });
    const hash = createHash("sha256").update(contract).digest("hex");
    writeFile(repo, "contracts/edition-boundary.schema.json", contract);
    writeFile(repo, "specs/003-primary-and-labs-editions/contracts/edition-boundary.schema.json", contract);
    writeFile(repo, "contracts/CHECKSUMS", `${hash}  edition-boundary.schema.json\n`);
    writeFile(
      repo,
      "src-tauri/src/remote/config.rs",
      `
      pub enum Tier { Free }
      impl Tier {
        pub fn as_str(self) -> &'static str {
          match self { Tier::Free => "free" }
        }
      }
      `,
    );

    const result = collect({
      repoRoot: repo,
      mode: "labs",
      sibling: "/nonexistent/waylode-sibling-checkout",
      requireSibling: true,
    });
    const { ok, summary } = summarize(result.rows, { requireSibling: true });
    expect(ok, summary).toBe(false);
    expect(checkSiblingContractParity(repo, null, { requireSibling: true }).verdict).toBe("unverifiable");
    expect(checkSharedSvelteParity(repo, null, { requireSibling: true }).verdict).toBe("unverifiable");
  });

  it("parses --mode, --sibling, --require-sibling, and rejects invalid modes", () => {
    expect(parseArgs(["--mode", "primary"])).toEqual({
      mode: "primary",
      sibling: undefined,
      requireSibling: false,
      json: false,
    });
    expect(parseArgs(["--mode=labs", "--sibling", "../GitPulse", "--require-sibling", "--json"])).toEqual({
      mode: "labs",
      sibling: "../GitPulse",
      requireSibling: true,
      json: true,
    });
    expect(parseArgs(["--mode", "invalid"])).toHaveProperty("error");
  });

  it("wires check:edition-parity -- --mode primary into GitPulse ci.yml frontend job with read-only permissions", () => {
    const ci = readFileSync(fileURLToPath(new URL("../.github/workflows/ci.yml", import.meta.url)), "utf8");
    expect(ci).toMatch(/^permissions:\n  contents: read$/m);
    const frontendStart = ci.indexOf("\n  frontend:\n");
    const rustLintStart = ci.indexOf("\n  rust-lint:\n");
    expect(frontendStart).toBeGreaterThan(-1);
    expect(rustLintStart).toBeGreaterThan(frontendStart);
    const frontendJob = ci.slice(frontendStart, rustLintStart);
    expect(frontendJob).toContain("run: bun run check:edition-parity -- --mode primary");
  });

  describe("checkLicenseBoundary", () => {
    function makeCleanPrimaryRepo(): string {
      const repo = makeTempDir("primary-license-clean-");
      writeFile(repo, "LICENSE", "Dual-licensed under MIT OR Apache-2.0\n");
      writeFile(repo, "LICENSE-MIT", "MIT License\n");
      writeFile(repo, "LICENSE-APACHE", "Apache License 2.0\n");
      return repo;
    }

    function makeCleanLabsRepo(): string {
      const repo = makeTempDir("labs-license-clean-");
      writeFile(repo, "LICENSE", "Waylode Labs Proprietary License. All rights reserved.\n");
      writeFile(repo, "package.json", JSON.stringify({ name: "waylode", private: true, license: "UNLICENSED" }));
      writeFile(
        repo,
        "src-tauri/Cargo.toml",
        '[package]\nname = "waylode"\npublish = false\nlicense-file = "../LICENSE"\n',
      );
      return repo;
    }

    it("passes on clean Primary and Labs trees", () => {
      expect(checkLicenseBoundary(makeCleanPrimaryRepo(), "primary").verdict).toBe("match");
      expect(checkLicenseBoundary(makeCleanLabsRepo(), "labs").verdict).toBe("match");
    });

    it("fails in --mode primary when proprietary Labs directories appear", () => {
      for (const dir of ["cloud", "src-tauri/src/account", "src-tauri/src/team"]) {
        const repo = makeCleanPrimaryRepo();
        writeFile(repo, `${dir}/mod.rs`, "// proprietary\n");
        const row = checkLicenseBoundary(repo, "primary");
        expect(row.verdict).toBe("stale");
        expect(row.detail).toContain(dir);
      }
    });

    it("fails in --mode labs when root OSS license files or MIT OR Apache-2.0 manifests are injected", () => {
      const repoMit = makeCleanLabsRepo();
      writeFile(repoMit, "LICENSE-MIT", "MIT\n");
      expect(checkLicenseBoundary(repoMit, "labs").verdict).toBe("stale");

      const repoPkg = makeCleanLabsRepo();
      writeFile(repoPkg, "package.json", JSON.stringify({ name: "waylode", license: "MIT OR Apache-2.0" }));
      const pkgRow = checkLicenseBoundary(repoPkg, "labs");
      expect(pkgRow.verdict).toBe("stale");
      expect(pkgRow.detail).toContain("package.json");

      const repoCargo = makeCleanLabsRepo();
      writeFile(
        repoCargo,
        "src-tauri/Cargo.toml",
        '[package]\nname = "waylode"\nlicense = "MIT OR Apache-2.0"\n',
      );
      const cargoRow = checkLicenseBoundary(repoCargo, "labs");
      expect(cargoRow.verdict).toBe("stale");
      expect(cargoRow.detail).toContain("src-tauri/Cargo.toml");
    });
  });

  it("covers everything under labs/ and the proprietary license, and omits the nonexistent commands/labs.rs", () => {
    const list = readDenylist(fileURLToPath(new URL("..", import.meta.url)));
    if (!("denied" in list)) throw new Error(list.detail);
    expect(deniedPathsIn(["src-tauri/src/commands/labs.rs"], list.denied)).toEqual([]);
    expect(deniedPathsIn(["labs/crates/any/src/lib.rs", "labs/src/any.svelte"], list.denied)).toEqual(["labs"]);
    expect(deniedPathsIn(["LICENSES/LicenseRef-Waylode-Proprietary.txt"], list.denied)).toHaveLength(1);
  });

  it("publishes no path name: the committed denylist holds sorted, unique hashes and prose that names no file", () => {
    const raw = readFileSync(fileURLToPath(new URL("../contracts/public-boundary-denylist.json", import.meta.url)), "utf8");
    const doc = JSON.parse(raw) as Record<string, unknown>;
    expect(Object.keys(doc)).toEqual(["$schema", "schema_version", "description", "denied_path_sha256"]);
    const hashes = doc.denied_path_sha256 as string[];
    expect(hashes.length).toBeGreaterThan(0);
    for (const hash of hashes) expect(hash).toMatch(/^[0-9a-f]{64}$/);
    expect(hashes).toEqual([...new Set(hashes)].sort());
    expect(doc.description).toBe(JSON.parse(buildDenylistJson(["x"])).description);
  });

  it("refuses a denylist it cannot check instead of reporting its paths absent", () => {
    const repo = makeTempDir("primary-deny-shape-");
    writeFile(repo, "src/main.ts", "export {};\n");
    const verdict = (doc: unknown) => {
      writeFile(repo, "contracts/public-boundary-denylist.json", typeof doc === "string" ? doc : JSON.stringify(doc));
      return checkPublicBoundaryDenylist(repo).verdict;
    };
    const hash = hashBoundaryPath("cloud");
    // The old shape, alone or beside the hashes, would publish the names again.
    expect(verdict({ schema_version: 1, denied_paths: ["cloud"] })).toBe("stale");
    expect(verdict({ schema_version: 2, denied_path_sha256: [hash], denied_paths: ["cloud"] })).toBe("stale");
    expect(verdict({ schema_version: 2, denied_path_sha256: [hash, hash] })).toBe("stale");
    expect(verdict({ schema_version: 2, denied_path_sha256: ["cloud"] })).toBe("unverifiable");
    expect(verdict({ schema_version: 2, denied_path_sha256: [hash.toUpperCase()] })).toBe("unverifiable");
    expect(verdict({ schema_version: 2, denied_path_sha256: [] })).toBe("unverifiable");
    expect(verdict({ schema_version: 3, denied_path_sha256: [hash] })).toBe("unverifiable");
    expect(verdict("null")).toBe("unverifiable");
    expect(verdict("{")).toBe("unverifiable");
    expect(verdict({ schema_version: 2, denied_path_sha256: [hash] })).toBe("match");
  });

  it("finds a denied file, a file below a denied directory, and not a path that only starts with the same letters", () => {
    const denied = new Set(["cloud", "src/a.ts"].map(hashBoundaryPath));
    expect(deniedPathsIn(["cloud/x/y.go", "cloud/z.go", "src/a.ts"], denied)).toEqual(["cloud", "src/a.ts"]);
    expect(deniedPathsIn(["cloudy/x.go", "docs/cloud/x.md", "src/a.tsx", "src/b.ts"], denied)).toEqual([]);
    expect(deniedPathsIn(["Cloud/x.go", "src/A.ts"], denied)).toEqual(["Cloud", "src/A.ts"]);
  });

  it("finds a denied directory that holds only build output when the tree has no Git to ignore it", () => {
    const repo = makeTempDir("primary-deny-dist-");
    writeFile(repo, "contracts/public-boundary-denylist.json", buildDenylistJson(["cloud"]));
    writeFile(repo, "cloud/dist/a.js", "export {};\n");
    expect(checkPublicBoundaryDenylist(repo)).toMatchObject({ verdict: "stale", detail: expect.stringContaining("cloud") });
  });

  it("fails closed when a new Labs-only source file or crate is placed outside labs/ even if listed in denylist", () => {
    const primary = makeTempDir("iso-primary-");
    const labs = makeTempDir("iso-labs-");
    writeFile(primary, "src-tauri/src/remote/config.rs", "pub struct Config;\n");
    writeFile(primary, "src-tauri/src/commands/mod.rs", "pub mod shared;\n");
    writeFile(primary, "crates/waylode-worktree/Cargo.toml", '[package]\nname = "waylode-worktree"\n');
    writeFile(labs, "src-tauri/src/remote/config.rs", "pub struct Config;\n");
    writeFile(labs, "src-tauri/src/commands/mod.rs", "pub mod shared;\n");
    writeFile(labs, "crates/waylode-worktree/Cargo.toml", '[package]\nname = "waylode-worktree"\n');
    writeFile(labs, "labs/src-tauri/src/remote/tunnel.rs", "// properly isolated\n");
    writeFile(labs, "src-tauri/src/remote/leaked_remote.rs", "// should live under labs/\n");
    writeFile(labs, "crates/waylode-secret-crate/Cargo.toml", '[package]\nname = "waylode-secret-crate"\n');
    writeFile(
      labs,
      "contracts/public-boundary-denylist.json",
      buildDenylistJson(["crates/waylode-secret-crate", "labs", "src-tauri/src/remote/leaked_remote.rs"]),
    );

    const row = checkLabsDenylistCoverage(labs, primary, { requireSibling: true });
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("Labs-only source files outside labs/");
    expect(row.detail).toContain("src-tauri/src/remote/leaked_remote.rs");
    expect(row.detail).toContain("crates/waylode-secret-crate");
  });

  it("fails checkPrimaryLabsSymbolScan on leaked Labs crates, Tauri commands, and internal domains while ignoring fixtures", () => {
    const repo = makeTempDir("primary-sym-");
    writeFile(repo, "src/lib/app.ts", "export const ok = true;\n");
    writeFile(repo, "contracts/edition-boundary.schema.json", '{"domain":"relay.waylode.dev"}\n');
    writeFile(repo, "specs/003-primary-and-labs-editions/spec.md", "cmd_account_status waylode-mobile-ssh\n");
    writeFile(repo, "src-tauri/src/fixtures/example.rs", 'const _D: &str = "labs.waylode.dev";\n');
    expect(checkPrimaryLabsSymbolScan(repo).verdict).toBe("match");

    writeFile(repo, "src-tauri/Cargo.toml", '[dependencies]\nwaylode-mobile-ssh = { path = "../crates/waylode-mobile-ssh" }\n');
    const crateRow = checkPrimaryLabsSymbolScan(repo);
    expect(crateRow.verdict).toBe("stale");
    expect(crateRow.detail).toContain("labs-crate");

    writeFile(repo, "src-tauri/Cargo.toml", "[package]\nname = \"waylode\"\n");
    writeFile(repo, "src/lib/leak.ts", 'invoke("cmd_team_list_spaces");\n');
    const cmdRow = checkPrimaryLabsSymbolScan(repo);
    expect(cmdRow.verdict).toBe("stale");
    expect(cmdRow.detail).toContain("labs-tauri-cmd");

    writeFile(repo, "src/lib/leak.ts", 'export const URL = "https://relay.waylode.dev";\n');
    const domainRow = checkPrimaryLabsSymbolScan(repo);
    expect(domainRow.verdict).toBe("stale");
    expect(domainRow.detail).toContain("labs-domain");
  });

  it("fails the primary run on a Labs tree moved to a new parent or an unreviewed top-level directory", () => {
    const layout = (repo: string) =>
      collect({ repoRoot: repo, mode: "primary" }).rows.find((row) => row.reader === "Primary directory layout");
    const repo = makeTempDir("primary-layout-");
    writeFile(repo, "src/lib/app.ts", "export const ok = true;\n");
    writeFile(repo, "scripts/cloud/setup.sh", "true\n");
    // This repository is its own Homebrew tap, and a tap keeps its casks here.
    writeFile(repo, "Casks/waylode.rb", 'cask "waylode" do\nend\n');
    expect(layout(repo)?.verdict).toBe("match");

    writeFile(repo, "src/vendor/portal/index.html", "<p>x</p>\n");
    expect(layout(repo)?.verdict).toBe("stale");
    expect(layout(repo)?.detail).toContain("src/vendor/portal (Labs directory name)");

    rmSync(path.join(repo, "src/vendor"), { recursive: true });
    writeFile(repo, "internal/server/x.go", "package server\n");
    expect(layout(repo)?.verdict).toBe("stale");
    expect(layout(repo)?.detail).toContain("internal (unreviewed top-level directory)");
  });

  it("scans Go, script and packaged sources for Labs symbols, not only the app's Rust and TypeScript", () => {
    for (const rel of ["go/tool/main.go", "packages/x/index.tsx", "plugins/x/run.py", "src-tauri/tests/x.rs"]) {
      const repo = makeTempDir("primary-sym-ext-");
      writeFile(repo, rel, "// https://relay.waylode.dev\n");
      expect(checkPrimaryLabsSymbolScan(repo).verdict, rel).toBe("stale");
    }
  });

  it("detects unlisted Labs-only paths and stale denylist entries in checkLabsDenylistCoverage", () => {
    const primary = makeTempDir("cov-primary-");
    const labs = makeTempDir("cov-labs-");
    writeFile(primary, "src/main.ts", "export {};\n");
    writeFile(labs, "src/main.ts", "export {};\n");
    writeFile(labs, "cloud/relay.go", "package main\n");
    writeFile(labs, "src/labs-only.ts", "export {};\n");

    const computed = computeLabsOnlyPaths(labs, primary);
    expect(computed).toEqual(["cloud", "src/labs-only.ts"]);

    writeFile(
      labs,
      "contracts/public-boundary-denylist.json",
      buildDenylistJson(["cloud", "src/labs-only.ts", "contracts/public-boundary-denylist.json"]),
    );
    writeFile(primary, "contracts/public-boundary-denylist.json", "{}");
    // Now contracts/public-boundary-denylist.json is shared -> stale (exists in Primary)
    expect(checkLabsDenylistCoverage(labs, primary).verdict).toBe("stale");

    // Clean match
    writeFile(
      labs,
      "contracts/public-boundary-denylist.json",
      buildDenylistJson(["cloud", "src/labs-only.ts"]),
    );
    expect(checkLabsDenylistCoverage(labs, primary).verdict).toBe("match");

    // An entry for a path Labs no longer has cannot be named, only shown by its hash
    writeFile(labs, "contracts/public-boundary-denylist.json", buildDenylistJson(["cloud", "src/labs-only.ts", "src/gone.ts"]));
    const goneRow = checkLabsDenylistCoverage(labs, primary);
    expect(goneRow.verdict).toBe("stale");
    expect(goneRow.detail).toContain(`${hashBoundaryPath("src/gone.ts").slice(0, 12)} (missing in Labs)`);
    writeFile(labs, "contracts/public-boundary-denylist.json", buildDenylistJson(["cloud", "src/labs-only.ts"]));

    // Unlisted new Labs-only file causes stale verdict
    writeFile(labs, "src/unlisted.ts", "export {};\n");
    const uncoveredRow = checkLabsDenylistCoverage(labs, primary);
    expect(uncoveredRow.verdict).toBe("stale");
    expect(uncoveredRow.detail).toContain("src/unlisted.ts");
  });

  it("wires check:edition-parity -- --mode primary into GitPulse release.yml tests job before build", () => {
    const release = readFileSync(fileURLToPath(new URL("../.github/workflows/release.yml", import.meta.url)), "utf8");
    const testsStart = release.indexOf("\n  tests:\n");
    expect(testsStart).toBeGreaterThan(-1);
    const brandIdx = release.indexOf("run: bun run check:brand-assets", testsStart);
    const parityIdx = release.indexOf("run: bun run check:edition-parity -- --mode primary", testsStart);
    const buildIdx = release.indexOf("run: bun run build", testsStart);
    expect(brandIdx).toBeGreaterThan(testsStart);
    expect(parityIdx).toBeGreaterThan(brandIdx);
    expect(buildIdx).toBeGreaterThan(parityIdx);
  });

  it("enforces SHA pinning and read-only permissions in secret-scan.yml", () => {
    const wf = readFileSync(fileURLToPath(new URL("../.github/workflows/secret-scan.yml", import.meta.url)), "utf8");
    expect(hasWorkflowLevelPermissions(wf)).toBe(true);
    expect(wf).toMatch(/^permissions:\n  contents: read$/m);
    expect(unpinnedActions(wf)).toEqual([]);
    expect(checkoutsPersistingCredentials(wf)).toEqual([]);
    expect(wf).toContain("pull_request:");
    expect(wf).toContain("push:");
    expect(wf).toContain("fetch-depth: 0");
    expect(wf).toContain("gitleaks/gitleaks-action@");
  });

  it("wires check:edition-parity -- --mode primary into GitPulse release.yml tests job", () => {
    const release = readFileSync(fileURLToPath(new URL("../.github/workflows/release.yml", import.meta.url)), "utf8");
    const testsStart = release.indexOf("\n  tests:\n");
    expect(testsStart).toBeGreaterThan(-1);
    const nextJob = release.indexOf("\n  build-", testsStart);
    const testsJob = nextJob > testsStart ? release.slice(testsStart, nextJob) : release.slice(testsStart);
    expect(testsJob).toContain("run: bun run check:edition-parity -- --mode primary");
  });

  it("rejects any file placed under labs/ using the repository denylist", () => {
    const raw = readFileSync(fileURLToPath(new URL("../contracts/public-boundary-denylist.json", import.meta.url)), "utf8");
    const repo = makeTempDir("primary-labs-prefix-");
    writeFile(repo, "contracts/public-boundary-denylist.json", raw);
    writeFile(repo, "labs/src/lib/secret.ts", "export const secret = true;\n");
    const row = checkPublicBoundaryDenylist(repo);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("labs");
  });

  it("excludes labs/ from shared Svelte parity and flags Labs-only Svelte files left under src/", () => {
    const labsRepo = makeTempDir("labs-svelte-");
    const primaryRepo = makeTempDir("primary-svelte-");
    writeFile(labsRepo, "contracts/svelte-parity-allowlist.json", JSON.stringify({ allowlist: {} }));
    writeFile(labsRepo, "src/App.svelte", "<main>shared</main>\n");
    writeFile(primaryRepo, "src/App.svelte", "<main>shared</main>\n");
    writeFile(labsRepo, "labs/src/lib/components/LabsOnly.svelte", "<div>labs</div>\n");

    expect(checkSharedSvelteParity(labsRepo, primaryRepo).verdict).toBe("match");

    writeFile(labsRepo, "src/lib/components/LeakedLabs.svelte", "<div>leaked</div>\n");
    const leaked = checkSharedSvelteParity(labsRepo, primaryRepo);
    expect(leaked.verdict).toBe("stale");
    expect(leaked.detail).toContain("Labs-only Svelte files outside labs/");
    expect(leaked.detail).toContain("src/lib/components/LeakedLabs.svelte");
  });

  it("detects unversioned dc-store schema drift and version mismatches across editions", () => {
    const oss = makeTempDir("dcstore-oss-");
    const labs = makeTempDir("dcstore-labs-");
    const seed = (root: string, version: string, schema: number) => {
      writeFile(root, "src-tauri/vendored/dc-store/Cargo.toml", `[package]\nname = "dc-store"\nversion = "${version}"\n`);
      writeFile(
        root,
        "src-tauri/vendored/dc-store/src/workbench/mod.rs",
        `pub const WORKBENCH_SCHEMA: i64 = ${schema};\n`,
      );
    };

    seed(oss, "0.2.6", 19);
    seed(labs, "0.2.6", 19);
    expect(checkSiblingDcStoreParity(oss, labs).verdict).toBe("match");

    // Unversioned schema drift: schemas diverge while Cargo.toml version is unchanged.
    seed(oss, "0.2.5", 19);
    seed(labs, "0.2.5", 17);
    const drift = checkSiblingDcStoreParity(oss, labs);
    expect(drift.verdict).toBe("stale");
    expect(drift.detail).toContain("unversioned dc-store schema drift");

    // Matching schemas with mismatched crate versions also fail.
    seed(oss, "0.2.6", 19);
    seed(labs, "0.2.7", 19);
    const verMismatch = checkSiblingDcStoreParity(oss, labs);
    expect(verMismatch.verdict).toBe("stale");
    expect(verMismatch.detail).toContain("version mismatch");
  });

  // DevCouncil versions the dc-store schema by the constants themselves and
  // declares them in protocols/schema-versions/v1.json; every crate in its
  // workspace stays at the workspace version (0.2.5 at schema 12 / workbench
  // 20). So the vendored constants are held to that declaration, and the crate
  // version plays no part.
  describe("vendored dc-store constants against schema-versions/v1.json", () => {
    // Fixed on purpose: the crate and the declaration are both invented here and
    // compared only with each other.
    const seed = (
      root: string,
      opts: { version?: string; schema?: string | null; workbench?: string | null; manifest?: string | null },
    ) => {
      writeFile(root, "src-tauri/vendored/dc-store/Cargo.toml", `[package]\nname = "dc-store"\nversion = "${opts.version ?? "0.2.5"}"\n`);
      if (opts.schema !== null) {
        writeFile(root, "src-tauri/vendored/dc-store/src/lib.rs", opts.schema ?? "pub const SCHEMA_VERSION: u32 = 12;\n");
      }
      if (opts.workbench !== null) {
        writeFile(root, "src-tauri/vendored/dc-store/src/workbench/mod.rs", opts.workbench ?? "pub const WORKBENCH_SCHEMA: i64 = 20;\n");
      }
      if (opts.manifest !== null) {
        writeFile(
          root,
          "protocols/schema-versions/v1.json",
          opts.manifest ?? JSON.stringify({ dc_store: { schema_version: 12, workbench_schema: 20 } }),
        );
      }
    };

    it("matches when the constants equal the declared numbers, whatever the crate version", () => {
      const root = makeTempDir("dcstore-decl-match-");
      seed(root, { version: "0.2.5" });
      const row = checkLocalDcStoreSchemaVersion(root);
      expect(row.verdict).toBe("match");
      expect(row.detail).toContain("SCHEMA_VERSION=12");
      expect(row.detail).toContain("WORKBENCH_SCHEMA=20");
    });

    it("is stale when a vendored constant differs from the declaration", () => {
      const root = makeTempDir("dcstore-decl-stale-");
      seed(root, { version: "0.2.6", workbench: "pub const WORKBENCH_SCHEMA: i64 = 19;\n" });
      const row = checkLocalDcStoreSchemaVersion(root);
      expect(row.verdict).toBe("stale");
      expect(row.detail).toContain("WORKBENCH_SCHEMA=19");
      expect(row.detail).toContain("declares 20");

      const schemaRoot = makeTempDir("dcstore-decl-stale-schema-");
      seed(schemaRoot, { schema: "pub const SCHEMA_VERSION: u32 = 11;\n" });
      expect(checkLocalDcStoreSchemaVersion(schemaRoot).verdict).toBe("stale");
    });

    it("fails closed when the declaration or a constant cannot be read", () => {
      const noManifest = makeTempDir("dcstore-decl-nomanifest-");
      seed(noManifest, { manifest: null });
      expect(checkLocalDcStoreSchemaVersion(noManifest).verdict).toBe("unverifiable");

      const badJson = makeTempDir("dcstore-decl-badjson-");
      seed(badJson, { manifest: "{ not json" });
      expect(checkLocalDcStoreSchemaVersion(badJson).verdict).toBe("unverifiable");

      const noKeys = makeTempDir("dcstore-decl-nokeys-");
      seed(noKeys, { manifest: JSON.stringify({ dc_store: { schema_version: "12" } }) });
      expect(checkLocalDcStoreSchemaVersion(noKeys).verdict).toBe("unverifiable");

      const noLib = makeTempDir("dcstore-decl-nolib-");
      seed(noLib, { schema: null });
      expect(checkLocalDcStoreSchemaVersion(noLib).verdict).toBe("unverifiable");

      const unparsable = makeTempDir("dcstore-decl-unparsable-");
      seed(unparsable, { workbench: "pub const WORKBENCH_SCHEMA: i64 = next();\n" });
      expect(checkLocalDcStoreSchemaVersion(unparsable).verdict).toBe("unverifiable");
    });

    it("is absent only when neither the vendored crate nor the declaration exists", () => {
      const empty = makeTempDir("dcstore-decl-empty-");
      expect(checkLocalDcStoreSchemaVersion(empty).verdict).toBe("absent");

      const declOnly = makeTempDir("dcstore-decl-only-");
      writeFile(declOnly, "protocols/schema-versions/v1.json", JSON.stringify({ dc_store: { schema_version: 12, workbench_schema: 20 } }));
      expect(checkLocalDcStoreSchemaVersion(declOnly).verdict).toBe("unverifiable");
    });
  });

  it("enforces byte-for-byte sibling parity for distribution/install.sh and distribution/install.ps1", () => {
    const oss = makeTempDir("installer-oss-");
    const labs = makeTempDir("installer-labs-");
    const shContent = '#!/bin/sh\nVERSION=""\n';
    const ps1Content = 'param([string]$Version = "")\r\n';

    writeFile(oss, "distribution/install.sh", shContent);
    writeFile(oss, "distribution/install.ps1", ps1Content);
    writeFile(labs, "distribution/install.sh", shContent);
    writeFile(labs, "distribution/install.ps1", ps1Content);

    // Matching installers report match.
    const matchRow = checkSiblingInstallerParity(oss, labs, { requireSibling: true });
    expect(matchRow.verdict).toBe("match");

    // Differing install.sh reports stale.
    writeFile(labs, "distribution/install.sh", '#!/bin/sh\nVERSION="v0.2.0-beta.2"\n');
    const shDrift = checkSiblingInstallerParity(oss, labs, { requireSibling: true });
    expect(shDrift.verdict).toBe("stale");
    expect(shDrift.detail).toContain("distribution/install.sh");

    // Differing install.ps1 reports stale.
    writeFile(labs, "distribution/install.sh", shContent);
    writeFile(labs, "distribution/install.ps1", 'param([string]$Version = "v0.2.0-beta.2")\r\n');
    const ps1Drift = checkSiblingInstallerParity(oss, labs, { requireSibling: true });
    expect(ps1Drift.verdict).toBe("stale");
    expect(ps1Drift.detail).toContain("distribution/install.ps1");

    // Missing installer file fails closed as unverifiable.
    rmSync(path.join(labs, "distribution/install.ps1"));
    const missingFile = checkSiblingInstallerParity(oss, labs, { requireSibling: true });
    expect(missingFile.verdict).toBe("unverifiable");
    expect(missingFile.detail).toContain("distribution/install.ps1");

    // Missing sibling checkout fails closed with --require-sibling, absent otherwise.
    expect(checkSiblingInstallerParity(oss, null, { requireSibling: true }).verdict).toBe("unverifiable");
    expect(checkSiblingInstallerParity(oss, null, { requireSibling: false }).verdict).toBe("absent");

    // Wired into collect() for both --mode labs and --mode primary when sibling is supplied.
    writeFile(labs, "distribution/install.ps1", ps1Content);
    const primaryResult = collect({ repoRoot: oss, mode: "primary", sibling: labs, requireSibling: true });
    const primaryInstallerRow = primaryResult.rows.find((r) => r.reader === "Sibling distribution/install.{sh,ps1}");
    expect(primaryInstallerRow?.verdict).toBe("match");

    const labsResult = collect({ repoRoot: labs, mode: "labs", sibling: oss, requireSibling: true });
    const labsInstallerRow = labsResult.rows.find((r) => r.reader === "Sibling distribution/install.{sh,ps1}");
    expect(labsInstallerRow?.verdict).toBe("match");
  });
});
