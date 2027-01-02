// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import { wallClockBudget } from "../src/lib/testing/wallClock";
import { readCliSchema } from "./check-vendor-schema.mjs";
import {
  CONTRACT_OWNERSHIP,
  SCHEMAS,
  SERVE_CONTRACT,
  SIDECAR_MANIFEST_GOLDEN,
  compareDevmapInputSchemas,
  contractRow,
  devmapInputSchemasRow,
  devmapReading,
  gitpulseToolNames,
  jarvisPin,
  judge,
  localChecksumsRow,
  manifestFormatsRow,
  manviPin,
  parseArgs,
  pinReading,
  pinnedContractRow,
  pinnedContractRows,
  protocolManifestReading,
  readSchemas,
  rustConstant,
  schemasAt,
  serverReading,
  sharedContractRows,
  summarize,
  toolNamesRow,
  toolNamesRowAt,
  upstreamToolNames,
} from "./check-schema-parity.mjs";

const owner = { store: 27, dcStore: 9, workbench: 13, extract: 94, lease: 2 };
const ALL = ["store", "dcStore", "workbench", "extract", "lease"] as const;

const tempDirs: string[] = [];
afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

/**
 * Identity and signing come from the environment so a fixture repository
 * needs no `git config` spawns: these tests' cost is serial process spawns.
 */
const FIXTURE_GIT_ENV = {
  ...process.env,
  GIT_AUTHOR_NAME: "fixture",
  GIT_AUTHOR_EMAIL: "fixture@example.invalid",
  GIT_COMMITTER_NAME: "fixture",
  GIT_COMMITTER_EMAIL: "fixture@example.invalid",
  GIT_CONFIG_COUNT: "1",
  GIT_CONFIG_KEY_0: "commit.gpgsign",
  GIT_CONFIG_VALUE_0: "false",
};

/**
 * What one serial `git` spawn may cost before a test is called hung. The pin
 * tests below do 10 to 30 spawns and no CPU work, so their time is the host's
 * process-spawn cost: about 55 ms here, and about 470 ms on the Windows runner
 * (a 22-spawn test took 8.9 s there against vitest's flat 5 s). The budget is
 * per spawn, the way `SHELL_CASE_BUDGET_MS` is in agentCommit.stress.test.ts, so
 * a hung `git` still fails the test by name, just not before it could finish.
 */
const GIT_SPAWN_BUDGET_MS = 1_500;
/** `git init`, then add + commit + rev-parse three times, in `devcouncilFixture`. */
const FIXTURE_SPAWNS = 10;
/** `schemasAt` is one `cat-file` and one `show` per schema; a test may call it a few times. */
const PIN_TEST_TIMEOUT_MS = wallClockBudget((FIXTURE_SPAWNS + 20) * GIT_SPAWN_BUDGET_MS);

function git(cwd: string, ...args: string[]): string {
  const out = spawnSync("git", args, { cwd, encoding: "utf8", env: FIXTURE_GIT_ENV });
  if (out.status !== 0) throw new Error(`git ${args.join(" ")}: ${out.stderr}`);
  return out.stdout.trim();
}

/** An executable that answers `--version` with this line and refuses every other argument. */
function fakeDevmap(versionLine: string): string {
  const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-fake-devmap-"));
  tempDirs.push(dir);
  const bin = path.join(dir, "devmap");
  writeFileSync(bin, `#!/bin/sh\n[ "$1" = "--version" ] && { echo '${versionLine}'; exit 0; }\nexit 1\n`);
  chmodSync(bin, 0o755);
  return bin;
}

/** Writes DevCouncil's three schema files at these numbers under `rust/`. */
function writeOwner(root: string, schemas: { store: number; dcStore: number; workbench: number; extract: number; lease?: number }) {
  const files: Record<string, string> = {
    [SCHEMAS.store.file]: `pub const CURRENT_SCHEMA_VERSION: i32 = ${schemas.store};\npub const MIN_READER_SCHEMA_VERSION: i32 = 25;\n`,
    [SCHEMAS.dcStore.file]: `pub const SCHEMA_VERSION: u32 = ${schemas.dcStore};\n`,
    [SCHEMAS.workbench.file]: `pub const WORKBENCH_SCHEMA: i64 = ${schemas.workbench};\n`,
    [SCHEMAS.extract.file]: `pub const EXTRACTION_SCHEMA_VERSION: &str = "${schemas.extract}";\n`,
    [SCHEMAS.lease.file]: `pub const STACK_FORMAT_VERSION: u32 = ${schemas.lease ?? owner.lease};\n`,
  };
  for (const [file, text] of Object.entries(files)) {
    const full = path.join(root, "rust", file);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, text);
  }
}

/** A DevCouncil-shaped repository with three commits; returns their shas. */
function devcouncilFixture() {
  const root = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-parity-"));
  tempDirs.push(root);
  git(root, "init", "-q");
  writeOwner(root, { ...owner, store: 26 });
  git(root, "add", "-A");
  git(root, "commit", "-q", "-m", "store 26");
  const old = git(root, "rev-parse", "HEAD");
  writeOwner(root, owner);
  git(root, "add", "-A");
  git(root, "commit", "-q", "-m", "store 27");
  const bump = git(root, "rev-parse", "HEAD");
  writeFileSync(path.join(root, "README.md"), "unrelated\n");
  git(root, "add", "-A");
  git(root, "commit", "-q", "-m", "docs only");
  const head = git(root, "rev-parse", "HEAD");
  return { root, old, bump, head };
}

describe("rustConstant", () => {
  it("reads the integer constant whatever its integer type", () => {
    expect(rustConstant("pub const CURRENT_SCHEMA_VERSION: i32 = 27;", "CURRENT_SCHEMA_VERSION")).toBe(27);
    expect(rustConstant("pub const SCHEMA_VERSION: u32 = 9;", "SCHEMA_VERSION")).toBe(9);
    expect(rustConstant("pub const WORKBENCH_SCHEMA: i64 = 13;", "WORKBENCH_SCHEMA")).toBe(13);
  });

  it("does not read one constant as another whose name it ends with", () => {
    expect(rustConstant("pub const MIN_READER_SCHEMA_VERSION: i32 = 25;", "SCHEMA_VERSION")).toBeNull();
    expect(rustConstant("pub const DC_SCHEMA_VERSION: u32 = 4;", "SCHEMA_VERSION")).toBeNull();
  });

  it("reads devmap-extract's string constant as the number it names", () => {
    expect(rustConstant('pub const EXTRACTION_SCHEMA_VERSION: &str = "94";', "EXTRACTION_SCHEMA_VERSION")).toBe(94);
    expect(rustConstant("pub const EXTRACTION_SCHEMA_VERSION: &'static str = \"7\" ;", "EXTRACTION_SCHEMA_VERSION")).toBe(7);
  });

  it("does not find a string constant that is not a whole number", () => {
    for (const bad of ['"94a"', '""', '"-1"', '"9.4"', '" 94"', '"0x5e"']) {
      expect(rustConstant(`pub const EXTRACTION_SCHEMA_VERSION: &str = ${bad};`, "EXTRACTION_SCHEMA_VERSION")).toBeNull();
    }
  });

  it("counts only live declarations: comments are blanked, string contents are not", () => {
    const C = "EXTRACTION_SCHEMA_VERSION";
    expect(rustConstant(`/* old\npub const ${C}: &str = "1";\nstill comment */\npub const ${C}: &str = "2";`, C)).toBe(2);
    expect(rustConstant(`/* a /* nested */ pub const ${C}: &str = "1"; */\npub const ${C}: &str = "3";`, C)).toBe(3);
    expect(rustConstant(`pub const ${C}: &str = "4"; // pub const ${C}: &str = "9";`, C)).toBe(4);
    expect(rustConstant(`const URL: &str = "http://x/*";\npub const ${C}: &str = "5";\n// */`, C)).toBe(5);
    expect(rustConstant(`const Q: char = '"';\npub const ${C}: &str = "6";`, C)).toBe(6);
  });

  it("refuses an owner whose extract constant is not a number rather than leaving it undefined", () => {
    const read = (file: string) =>
      file === SCHEMAS.extract.file
        ? 'pub const EXTRACTION_SCHEMA_VERSION: &str = "94a";'
        : "pub const CURRENT_SCHEMA_VERSION: i32 = 1;\npub const SCHEMA_VERSION: u32 = 1;\npub const WORKBENCH_SCHEMA: i64 = 1;";
    expect(() => readSchemas(read)).toThrow(/EXTRACTION_SCHEMA_VERSION not found/);
  });

  it("refuses an owner file without the constant rather than leaving it undefined", () => {
    expect(() => readSchemas(() => "// nothing here")).toThrow(/CURRENT_SCHEMA_VERSION not found/);
  });
});

describe("judge", () => {
  it("matches a reader that reports what the owner writes", () => {
    expect(judge(owner, { reader: "r", keys: [...ALL], schemas: { ...owner } }).verdict).toBe("match");
  });

  it("calls a reader one schema behind stale and names both numbers", () => {
    const row = judge(owner, { reader: "waylode-mcp", keys: [...ALL], schemas: { ...owner, store: 26 } });
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap store 26, DevCouncil writes 27");
  });

  it("calls a reader ahead of the owner stale too: it is not reading what is written", () => {
    expect(judge(owner, { reader: "r", keys: ["workbench"], schemas: { workbench: 14 } }).verdict).toBe("stale");
  });

  it("never reads a schema the reader did not report as a match", () => {
    const row = judge(owner, { reader: "old waylode-mcp", keys: [...ALL], schemas: { store: 27 } });
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("dc-store, workbench, devmap-extract");
  });

  it("calls a reader stale when one schema is behind even if another went unreported", () => {
    const row = judge(owner, { reader: "old pin", keys: [...ALL], schemas: { store: 23, dcStore: 9 } });
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap store 23, DevCouncil writes 27");
    expect(row.detail).toContain("does not report workbench");
  });

  it("calls a vendored extractor at 87 stale against DevCouncil's 94, and a match at 94", () => {
    const stale = judge(owner, { reader: "Waylode vendored crates", keys: [...ALL], schemas: { ...owner, extract: 87 } });
    expect(stale.verdict).toBe("stale");
    expect(stale.detail).toContain("devmap-extract 87, DevCouncil writes 94");
    expect(judge(owner, { reader: "Waylode vendored crates", keys: [...ALL], schemas: { ...owner } }).verdict).toBe("match");
  });

  it("calls a consumer that cannot report its extract version unverifiable, and the summary fails", () => {
    const { extract: _omitted, ...withoutExtract } = owner;
    const row = judge(owner, { reader: "old waylode-mcp", keys: [...ALL], schemas: withoutExtract });
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("does not report devmap-extract");
    expect(summarize([judge(owner, { reader: "ok", keys: [...ALL], schemas: { ...owner } }), row]).ok).toBe(false);
  });

  it("keeps a probe that failed apart from one that is not installed", () => {
    expect(judge(owner, { reader: "r", keys: [...ALL], error: "no handshake" }).verdict).toBe("unverifiable");
    expect(judge(owner, { reader: "r", keys: [...ALL], absent: "not on PATH" }).verdict).toBe("absent");
  });

  it("compares only the keys a reader is asked for", () => {
    expect(judge(owner, { reader: "dcstore", keys: ["workbench"], schemas: { workbench: 13 } }).verdict).toBe("match");
  });
});

describe("devmapReading", () => {
  const cli = (extract: number | null, lease: number | null = owner.lease) => ({ available: true as const, expected: 27, versionLine: "devmap 0.2.4", source: "version", extract, lease });

  it("is unverifiable for extract while devmap --version does not print it, and says what to change", () => {
    const row = judge(owner, devmapReading(cli(null)));
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("does not report devmap-extract");
    expect(row.detail).toContain("DevCouncil must add it");
  });

  it("matches once devmap prints the extraction schema, and is stale when it is behind", () => {
    expect(judge(owner, devmapReading(cli(94))).verdict).toBe("match");
    expect(judge(owner, devmapReading(cli(93))).verdict).toBe("stale");
  });
});

describe("stack-lease format", () => {
  const cli = (lease: number | null) => ({ available: true as const, expected: 27, versionLine: "devmap 0.2.5", source: "version", extract: 94, lease });

  it("reads the vendored writer's STACK_FORMAT_VERSION from source", () => {
    expect(rustConstant("pub const STACK_FORMAT_VERSION: u32 = 2;", "STACK_FORMAT_VERSION")).toBe(2);
  });

  it("calls a devmap that reads only lease format 1 stale against a writer of format 2", () => {
    const row = judge(owner, devmapReading(cli(1)));
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("stack lease 1, DevCouncil writes 2");
  });

  it("matches a devmap that reads format 2", () => {
    expect(judge(owner, devmapReading(cli(2))).verdict).toBe("match");
  });

  it("is unverifiable, not skipped, for a devmap that cannot report its lease format, and says what to print", () => {
    const row = judge(owner, devmapReading(cli(null)));
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("does not report stack lease");
    expect(row.detail).toContain("stack lease format N");
    expect(summarize([row]).ok).toBe(false);
  });

  // The fake devmap is a `#!/bin/sh` script, which Windows cannot execute.
  it.skipIf(process.platform === "win32")("asks an installed devmap through its --version line", () => {
    const bin = fakeDevmap("devmap 0.2.5 (store schema 27, code graph schema 2, extract schema 94, stack lease format 1, build abc)");
    expect(readCliSchema(bin).lease).toBe(1);
    expect(readCliSchema(fakeDevmap("devmap 0.2.5 (store schema 27, extract schema 94, build abc)")).lease).toBeNull();
  });
});

describe("summarize", () => {
  const row = (verdict: "match" | "stale" | "unverifiable" | "absent") => ({ reader: verdict, verdict, detail: "" });

  it("passes only when every present reader matches", () => {
    expect(summarize([row("match"), row("absent")])).toEqual({ ok: true, summary: "OK: 1 match · 1 absent (not checked)" });
    expect(summarize([row("match"), row("stale")]).ok).toBe(false);
  });

  it("fails a reader that could not be checked: it never exits like one that matched", () => {
    expect(summarize([row("match"), row("unverifiable")]).ok).toBe(false);
  });

  it("fails a run in which nothing was actually checked", () => {
    expect(summarize([row("absent"), row("absent")]).ok).toBe(false);
    expect(summarize([]).summary).toBe("FAIL: nothing checked");
  });
});

describe("pins", () => {
  const sha = "a".repeat(40);

  it("reads Manvi's DevCouncil pin from its tab-separated pins file", () => {
    const text = `# comment\nDevCouncil\thttps://x/DevCouncil.git\t${sha}\ngusset\thttps://x/gusset.git\t${"b".repeat(40)}\n`;
    expect(manviPin(text)).toBe(sha);
    expect(manviPin("gusset\tu\t" + sha)).toBeNull();
  });

  it("reads Jarvis's DevCouncil pin and refuses anything that is not a full sha", () => {
    expect(jarvisPin(JSON.stringify({ devcouncil: { revision: sha } }))).toBe(sha);
    expect(jarvisPin(JSON.stringify({ devcouncil: { revision: "main" } }))).toBeNull();
  });

  it("reads the constants at the pinned commit, not at HEAD", () => {
    const { root, old, bump } = devcouncilFixture();
    expect(schemasAt(root, old)).toEqual({ ...owner, store: 26 });
    expect(schemasAt(root, bump)).toEqual(owner);
  }, PIN_TEST_TIMEOUT_MS);

  it("calls a pin whose schemas DevCouncil has since moved stale", () => {
    const { root, old, head } = devcouncilFixture();
    const consumer = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-consumer-"));
    tempDirs.push(consumer);
    writeFileSync(path.join(consumer, "upstream.lock.json"), JSON.stringify({ devcouncil: { revision: old } }));
    const row = judge(owner, pinReading("Jarvis pin", root, head, consumer, "upstream.lock.json", jarvisPin));
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap store 26, DevCouncil writes 27");
  }, PIN_TEST_TIMEOUT_MS);

  it("calls a pin behind HEAD with the same schemas a match, and says it is behind", () => {
    const { root, bump, head } = devcouncilFixture();
    const consumer = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-consumer-"));
    tempDirs.push(consumer);
    writeFileSync(path.join(consumer, "upstream.lock.json"), JSON.stringify({ devcouncil: { revision: bump } }));
    const row = judge(owner, pinReading("Jarvis pin", root, head, consumer, "upstream.lock.json", jarvisPin));
    expect(row.verdict).toBe("match");
    expect(row.detail).toContain(`pins ${bump.slice(0, 8)}, DevCouncil HEAD is ${head.slice(0, 8)}`);
  }, PIN_TEST_TIMEOUT_MS);

  it("reports a pin the local clone does not have as unverifiable, not stale or matching", () => {
    const { root, head } = devcouncilFixture();
    const consumer = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-consumer-"));
    tempDirs.push(consumer);
    writeFileSync(path.join(consumer, "upstream.lock.json"), JSON.stringify({ devcouncil: { revision: "c".repeat(40) } }));
    const row = judge(owner, pinReading("Jarvis pin", root, head, consumer, "upstream.lock.json", jarvisPin));
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toMatch(/fetch it/);
  }, PIN_TEST_TIMEOUT_MS);

  it("reads a pin from before the extract constant existed as unverifiable for it, not a crash", () => {
    const { root, old } = devcouncilFixture();
    writeFileSync(path.join(root, "rust", SCHEMAS.extract.file), "// no constant yet\n");
    git(root, "add", "-A");
    git(root, "commit", "-q", "-m", "drop extract");
    const row = judge(owner, { reader: "Manvi pin", keys: [...ALL], schemas: schemasAt(root, git(root, "rev-parse", "HEAD")) });
    expect(row.verdict).toBe("unverifiable");
    expect(schemasAt(root, old)).toHaveProperty("extract", 94);
  }, PIN_TEST_TIMEOUT_MS);

  it("reads a pin from before a schema was versioned as stale on what it did declare", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-early-"));
    tempDirs.push(root);
    git(root, "init", "-q");
    writeOwner(root, { store: 23, dcStore: 9, workbench: 0, extract: 94 });
    // Before the workbench schema existed: no constant in its file.
    writeFileSync(path.join(root, "rust", SCHEMAS.workbench.file), "const SCHEMA: &str = \"\";\n");
    git(root, "add", "-A");
    git(root, "commit", "-q", "-m", "early");
    const early = git(root, "rev-parse", "HEAD");
    expect(schemasAt(root, early)).toEqual({ store: 23, dcStore: 9, extract: 94, lease: 2 });
    const row = judge(owner, { reader: "Jarvis pin", keys: [...ALL], schemas: schemasAt(root, early) });
    expect(row.verdict).toBe("stale");
  }, PIN_TEST_TIMEOUT_MS);

  it("reports a consumer that is not checked out here as absent", () => {
    const row = judge(owner, pinReading("Jarvis pin", "/nowhere", "", null, "upstream.lock.json", jarvisPin));
    expect(row.verdict).toBe("absent");
  });
});

describe("contractRow", () => {
  function fixture(ours: string, theirs: string | null) {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-contract-"));
    tempDirs.push(root);
    const copy = path.join(root, "ours.json");
    writeFileSync(copy, ours);
    const owner = path.join(root, "manvi");
    mkdirSync(path.join(owner, "contracts"), { recursive: true });
    if (theirs !== null) writeFileSync(path.join(owner, SERVE_CONTRACT), theirs);
    return { copy, owner };
  }

  it("matches an identical copy", () => {
    const { copy, owner } = fixture("{}\n", "{}\n");
    expect(contractRow("serve", copy, owner).verdict).toBe("match");
  });

  it("calls a copy the owner has moved past stale", () => {
    const { copy, owner } = fixture("{}\n", '{"withholds_provider_credentials":true}\n');
    expect(contractRow("serve", copy, owner).verdict).toBe("stale");
  });

  it("keeps a missing owner file apart from a missing owner checkout", () => {
    const { copy, owner } = fixture("{}\n", null);
    expect(contractRow("serve", copy, owner).verdict).toBe("unverifiable");
    expect(contractRow("serve", copy, null).verdict).toBe("absent");
  });

  it("checks DevCouncil's sidecar manifest golden fixture byte for byte", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-sidecar-golden-"));
    tempDirs.push(root);
    const copy = path.join(root, "ours.json");
    writeFileSync(copy, '{"schema_version":1}\n');
    const dc = path.join(root, "DevCouncil");
    const owned = path.join(dc, SIDECAR_MANIFEST_GOLDEN);
    mkdirSync(path.dirname(owned), { recursive: true });
    writeFileSync(owned, '{"schema_version":1}\n');
    expect(contractRow("sidecar golden", copy, dc, SIDECAR_MANIFEST_GOLDEN).verdict).toBe("match");
    writeFileSync(owned, '{"schema_version":2}\n');
    expect(contractRow("sidecar golden", copy, dc, SIDECAR_MANIFEST_GOLDEN).verdict).toBe("stale");
  });
});

describe("sharedContractRows and CONTRACT_OWNERSHIP", () => {
  it("declares one canonical owner per shared contract and covers all required contracts", () => {
    const byId = new Map(CONTRACT_OWNERSHIP.contracts.map((c) => [c.id, c]));
    expect(byId.size).toBe(CONTRACT_OWNERSHIP.contracts.length);
    expect(byId.get("serve.ops.schema.json")?.owner).toEqual({ repo: "Manvi", path: "contracts/serve.ops.schema.json" });
    expect(byId.get("devmap.mcp.schema.json")?.owner).toEqual({ repo: "DevCouncil", path: "backend/contracts/devmap.mcp.schema.json" });
    expect(byId.get("protocols/isolation/v1.schema.json")?.owner).toEqual({ repo: "DevCouncil", path: "protocols/isolation/v1.schema.json" });
    expect(byId.get("protocols/test-paths/v1.json")?.owner).toEqual({ repo: "DevCouncil", path: "protocols/test-paths/v1.json" });
  });

  it("reports match when all copies are byte-identical and stale for each drifted copy", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-shared-contracts-"));
    tempDirs.push(root);
    const dc = path.join(root, "DevCouncil");
    const manvi = path.join(root, "Manvi");
    const gp = path.join(root, "GitPulse");
    const checkouts = { DevCouncil: dc, Manvi: manvi, GitPulse: gp };
    const write = (base: string, rel: string, body: string) => {
      const full = path.join(base, rel);
      mkdirSync(path.dirname(full), { recursive: true });
      writeFileSync(full, body);
    };
    for (const entry of CONTRACT_OWNERSHIP.contracts) {
      const body = `canonical:${entry.id}\n`;
      write(checkouts[entry.owner.repo], entry.owner.path, body);
      for (const consumer of entry.consumers) {
        write(checkouts[consumer.repo], consumer.path, body);
      }
    }
    const clean = sharedContractRows(checkouts);
    expect(clean.every((r) => r.verdict === "match")).toBe(true);

    // Drift two copies (one in Manvi, one in GitPulse) and confirm both report stale.
    write(manvi, "contracts/devmap.mcp.schema.json", "stale-manvi\n");
    write(gp, "src-tauri/src/isolation/v1.schema.json", "stale-isolation\n");
    const drifted = sharedContractRows(checkouts);
    const staleReaders = drifted.filter((r) => r.verdict === "stale").map((r) => r.reader);
    expect(staleReaders).toEqual([
      "Manvi copy of DevCouncil devmap.mcp.schema.json",
      "Waylode copy of DevCouncil protocols/isolation/v1.schema.json",
    ]);
    expect(summarize(drifted).ok).toBe(false);
  });

  it("reports absent (never match) when a sibling checkout is missing", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-shared-absent-"));
    tempDirs.push(root);
    const rows = sharedContractRows({ DevCouncil: null, Manvi: null, GitPulse: root });
    expect(rows.length).toBeGreaterThan(0);
    expect(rows.every((r) => r.verdict === "absent")).toBe(true);
  });
});

describe("GITPULSE_VENDOR_GIT_TIMEOUT_MS", () => {
  // Both checkouts point at directories that do not exist, so a run that is not
  // refused for the bound ends at "no DevCouncil checkout" without touching git.
  function run(bound: string) {
    const missing = path.join(tmpdir(), "gitpulse-no-such-checkout");
    return spawnSync(process.execPath, [fileURLToPath(new URL("./check-schema-parity.mjs", import.meta.url))], {
      encoding: "utf8",
      timeout: wallClockBudget(30_000),
      env: { ...process.env, GITPULSE_VENDOR_GIT_TIMEOUT_MS: bound, GITPULSE_DEVCOUNCIL_ROOT: missing },
    });
  }

  it.each(["0", "abc", "-5", "600001", "1.5", ""])("refuses %j with a FAIL line that names it, and exits 2", (bound) => {
    const result = run(bound);
    expect(result.stderr).toContain("FAIL: GITPULSE_VENDOR_GIT_TIMEOUT_MS=");
    expect(result.status).toBe(2);
  });

  it("does not refuse a usable bound", () => {
    const result = run("5000");
    expect(result.stderr).not.toContain("GITPULSE_VENDOR_GIT_TIMEOUT_MS");
    expect(result.stderr).toContain("no DevCouncil checkout");
    expect(result.status).toBe(1);
  });
});

describe("parseArgs", () => {
  it("accepts the documented flags and refuses anything else", () => {
    expect(parseArgs(["--json", "--app", "/x/Waylode.app", "--timeout", "500"])).toEqual({ app: "/x/Waylode.app", timeoutMs: 500, json: true, sourceOnly: false });
    expect(parseArgs(["--timeout", "0"])).toHaveProperty("error");
    expect(parseArgs(["--bogus"])).toHaveProperty("error");
  });
});

describe("devmap tool-list row", () => {
  const UPSTREAM_SCHEMA = JSON.stringify({
    schema_version: 1,
    tools: [
      { name: "devmap_status", inputSchema: { type: "object", properties: {} } },
      { name: "devmap_search", inputSchema: { type: "object", properties: {} } },
      { name: "devmap_ask", inputSchema: { type: "object", properties: {} } },
    ],
  });
  const GITPULSE_SRC = `
/// "devmap_doc" is prose.
pub const TOOL_NAMES: &[&str] = &[
    "devmap_search",
    "devmap_status",
];
`;
  const upstream = { names: ["devmap_status", "devmap_search", "devmap_ask"] };
  const REV = "a".repeat(40);
  const shown = (stdout: string) => ((..._a: unknown[]) => ({ status: 0, stdout, stderr: "" }) as never) as never;

  // The real list, parsed from the file GitPulse serves it from. Properties
  // only: a legitimate tool addition must not turn these red.
  const realNames = gitpulseToolNames(
    readFileSync(fileURLToPath(new URL("../src-tauri/src/mcp/devmap_parity.rs", import.meta.url)), "utf8"),
  );
  // A fixture upstream built from the real list plus tools GitPulse does not serve.
  const upstreamFixture = JSON.stringify({
    schema_version: 1,
    tools: [...(realNames ?? []), "devmap_not_served_here"].map((name) => ({ name })),
  });

  it("parses upstream's devmap.mcp.schema.json tools array", () => {
    expect(upstreamToolNames(UPSTREAM_SCHEMA)).toEqual(["devmap_status", "devmap_search", "devmap_ask"]);
  });
  it("parses Waylode's vendored contracts/devmap.mcp.schema.json cleanly", () => {
    const vendored = readFileSync(fileURLToPath(new URL("../contracts/devmap.mcp.schema.json", import.meta.url)), "utf8");
    const names = upstreamToolNames(vendored);
    expect(names).not.toBeNull();
    expect(names?.length).toBeGreaterThanOrEqual(39);
  });
  it("parses GitPulse's TOOL_NAMES and skips doc comments", () => {
    expect(gitpulseToolNames(GITPULSE_SRC)).toEqual(["devmap_search", "devmap_status"]);
  });
  it("returns null when JSON is invalid or has no tools array", () => {
    expect(upstreamToolNames("not json")).toBeNull();
    expect(upstreamToolNames(JSON.stringify({ tools: [] }))).toBeNull();
    expect(upstreamToolNames(JSON.stringify({ tools: [{ name: "" }] }))).toBeNull();
    expect(gitpulseToolNames("const TOOL_NAMES: &[&str] = &[];")).toBeNull();
  });

  it("GitPulse's real list is non-empty, unique and devmap_-prefixed", () => {
    expect(realNames).not.toBeNull();
    const names = realNames ?? [];
    expect(names.length).toBeGreaterThan(0);
    expect(new Set(names).size).toBe(names.length);
    for (const name of names) {
      expect(name.startsWith("devmap_"), name).toBe(true);
    }
  });
  it("matches GitPulse's real list against the fixture upstream", () => {
    const row = toolNamesRowAt("/nowhere", REV, shown(upstreamFixture));
    expect(row.verdict).toBe("match");
    expect(row.detail).toContain(`${(realNames ?? []).length} of upstream's ${(realNames ?? []).length + 1} tools`);
  });

  it("passes a subset, whatever the order", () => {
    expect(toolNamesRow(["devmap_search", "devmap_status"], upstream).verdict).toBe("match");
  });
  it("fails a GitPulse name upstream does not publish, and names it", () => {
    const row = toolNamesRow(["devmap_status", "devmap_invented"], upstream);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap_invented");
    expect(summarize([row]).ok).toBe(false);
  });
  it("fails distinctly, as unverifiable, when upstream is unreadable", () => {
    const row = toolNamesRow(["devmap_status"], { error: "no commit" });
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("unreadable");
    expect(summarize([row]).ok).toBe(false);
  });
  it("is unverifiable when GitPulse's own list could not be read", () => {
    expect(toolNamesRow(null, upstream).verdict).toBe("unverifiable");
  });

  it("is unverifiable when the vendored rev names no commit", () => {
    expect(toolNamesRowAt("/nowhere", null, shown(UPSTREAM_SCHEMA)).verdict).toBe("unverifiable");
  });
  it("is unverifiable when git cannot show the file at the rev", () => {
    const fail = ((..._a: unknown[]) => ({ status: 128, stdout: "", stderr: "fatal: bad object" }) as never) as never;
    const row = toolNamesRowAt("/nowhere", REV, fail);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("bad object");
  });
  it("is unverifiable when the file at the rev has no tools array", () => {
    expect(toolNamesRowAt("/nowhere", REV, shown("{}")).verdict).toBe("unverifiable");
  });
});

describe("devmap_* input schema parity", () => {
  const sampleContract = {
    schema_version: 1,
    tools: [
      {
        name: "devmap_clones",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          properties: {
            budget: { type: "integer", minimum: 1, maximum: 100000 },
            clone_kind: { type: "string", enum: ["exact", "renamed", "near", "all"] },
            min_similarity: { type: "number", exclusiveMinimum: 0, maximum: 1 },
          },
          required: [],
        },
      },
      {
        name: "devmap_trace",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          properties: {
            from: { type: "string", maxLength: 512 },
            to: { type: "string", maxLength: 512 },
          },
          required: ["from"],
        },
      },
      {
        name: "devmap_affected_tests",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          properties: {
            targets: { type: "array", items: { type: "string", maxLength: 1024 }, minItems: 1, maxItems: 512 },
          },
          required: ["targets"],
        },
      },
    ],
  };

  function alignedSnapshot() {
    return {
      devmap_clones: {
        type: "object",
        additionalProperties: false,
        properties: {
          repo_path: { type: "string", maxLength: 4096 },
          budget: { type: "integer", minimum: 1, maximum: 100000 },
          clone_kind: { type: "string", enum: ["exact", "renamed", "near", "all"], maxLength: 7 },
          min_similarity: { type: "number", minimum: 0, maximum: 1 },
        },
        required: ["repo_path"],
      },
      devmap_trace: {
        type: "object",
        additionalProperties: false,
        properties: {
          repo_path: { type: "string", maxLength: 4096 },
          from: { type: "string", maxLength: 512 },
          to: { type: "string", maxLength: 512 },
        },
        required: ["repo_path", "from"],
      },
      devmap_affected_tests: {
        type: "object",
        additionalProperties: false,
        properties: {
          repo_path: { type: "string", maxLength: 4096 },
          targets: { type: "array", items: { type: "string", maxLength: 1024 }, minItems: 1, maxItems: 512 },
        },
        required: ["repo_path", "targets"],
      },
      non_devmap_tool: {
        type: "object",
        additionalProperties: false,
        properties: { budget: { type: "integer", minimum: 1, maximum: 200000 } },
        required: [],
      },
    };
  }

  it("matches when all devmap_* input schemas align with canonical contract", () => {
    expect(compareDevmapInputSchemas(alignedSnapshot(), sampleContract)).toEqual([]);
  });

  it("flags a renamed property such as clone_kind -> kind", () => {
    const snap = alignedSnapshot();
    const { clone_kind, ...rest } = snap.devmap_clones.properties;
    snap.devmap_clones.properties = { ...rest, kind: clone_kind } as never;
    const diffs = compareDevmapInputSchemas(snap, sampleContract);
    expect(diffs.some((d) => d.includes("devmap_clones: missing property clone_kind"))).toBe(true);
    expect(diffs.some((d) => d.includes("devmap_clones: unexpected property kind"))).toBe(true);
  });

  it("flags enum drift, required drift, budget.maximum drift, and targets.maxItems drift", () => {
    const snap = alignedSnapshot();
    snap.devmap_clones.properties.clone_kind.enum = ["exact", "near"];
    snap.devmap_clones.properties.budget.maximum = 200000;
    snap.devmap_trace.required = ["repo_path", "from", "to"];
    snap.devmap_affected_tests.properties.targets.maxItems = 16;
    const diffs = compareDevmapInputSchemas(snap, sampleContract);
    expect(diffs.some((d) => d.includes("devmap_clones.clone_kind: enum"))).toBe(true);
    expect(diffs.some((d) => d.includes("devmap_clones.budget: maximum"))).toBe(true);
    expect(diffs.some((d) => d.includes("devmap_trace: required"))).toBe(true);
    expect(diffs.some((d) => d.includes("devmap_affected_tests.targets: maxItems"))).toBe(true);
  });

  it("devmapInputSchemasRow returns match on aligned files, stale on drift, and absent when contractPath is null", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-devmap-schemas-"));
    tempDirs.push(dir);
    const snapPath = path.join(dir, "snapshot.json");
    const contractPath = path.join(dir, "devmap.mcp.schema.json");
    writeFileSync(snapPath, JSON.stringify(alignedSnapshot()));
    writeFileSync(contractPath, JSON.stringify(sampleContract));

    expect(devmapInputSchemasRow({ reader: "r", snapshotPath: snapPath, contractPath }).verdict).toBe("match");
    expect(devmapInputSchemasRow({ reader: "r", snapshotPath: snapPath, contractPath: null }).verdict).toBe("absent");

    const drifted = alignedSnapshot();
    drifted.devmap_clones.properties.budget.maximum = 200000;
    writeFileSync(snapPath, JSON.stringify(drifted));
    const stale = devmapInputSchemasRow({ reader: "r", snapshotPath: snapPath, contractPath });
    expect(stale.verdict).toBe("stale");
    expect(stale.detail).toContain("devmap_clones.budget: maximum");
  });
});

describe("protocolManifestReading and legacy server mismatch detection", () => {
  it("checks DevCouncil protocols/schema-versions/v1.json including EXTRACTION_SCHEMA_VERSION", () => {
    const root = mkdtempSync(path.join(tmpdir(), "waylode-proto-v1-"));
    tempDirs.push(root);
    const v1 = path.join(root, "protocols", "schema-versions", "v1.json");
    mkdirSync(path.dirname(v1), { recursive: true });
    writeFileSync(
      v1,
      JSON.stringify({
        devmap_store: { current_schema_version: owner.store },
        dc_store: { schema_version: owner.dcStore, workbench_schema: owner.workbench },
        devmap_formats: {
          extraction_schema_version: String(owner.extract),
          stack_lease_format: owner.lease,
        },
      }),
    );
    expect(judge(owner, protocolManifestReading(root)).verdict).toBe("match");

    // Stale EXTRACTION_SCHEMA_VERSION (e.g. 99 vs 102) fails closed as stale.
    writeFileSync(
      v1,
      JSON.stringify({
        devmap_store: { current_schema_version: owner.store },
        dc_store: { schema_version: owner.dcStore, workbench_schema: owner.workbench },
        devmap_formats: {
          extraction_schema_version: "91",
          stack_lease_format: owner.lease,
        },
      }),
    );
    const stale = judge(owner, protocolManifestReading(root));
    expect(stale.verdict).toBe("stale");
    expect(stale.detail).toContain("devmap-extract 91, DevCouncil writes 94");
  });

  it.skipIf(process.platform === "win32")(
    "probes a legacy gitpulse-mcp serving gitpulse://server/manifest and flags extraction mismatch",
    async () => {
      const dir = mkdtempSync(path.join(tmpdir(), "waylode-legacy-mcp-"));
      tempDirs.push(dir);
      const bin = path.join(dir, "gitpulse-mcp");
      writeFileSync(
        bin,
        `#!/usr/bin/env node
let buf = "";
process.stdin.on("data", (c) => {
  buf += c;
  let nl;
  while ((nl = buf.indexOf("\\n")) >= 0) {
    const req = JSON.parse(buf.slice(0, nl));
    buf = buf.slice(nl + 1);
    if (req.id === 1) {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: 1, result: { serverInfo: { name: "gitpulse", version: "0.2.0" } } }) + "\\n");
    } else if (req.params?.uri === "waylode://server/manifest") {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: req.id, error: { code: -32602, message: "unknown uri" } }) + "\\n");
    } else if (req.params?.uri === "gitpulse://server/manifest") {
      process.stdout.write(JSON.stringify({
        jsonrpc: "2.0",
        id: req.id,
        result: {
          contents: [{
            uri: "gitpulse://server/manifest",
            mimeType: "application/json",
            text: JSON.stringify({
              storeSchemaVersion: ${owner.store},
              dcStoreSchemaVersion: ${owner.dcStore},
              workbenchSchemaVersion: ${owner.workbench},
              extractionSchemaVersion: 91,
              stackLeaseFormatVersion: ${owner.lease},
            }),
          }],
        },
      }) + "\\n");
    }
  }
});
`,
      );
      chmodSync(bin, 0o755);
      const reading = await serverReading(
        "GitPulse-Labs.app (legacy bundled gitpulse-mcp)",
        bin,
        "absent",
        5000,
        { allowLegacyManifestUri: true },
      );
      const row = judge(owner, reading);
      expect(row.verdict).toBe("stale");
      expect(row.detail).toContain("devmap-extract 91, DevCouncil writes 94");
    },
  );
});

describe("v1.json full format vector and --source-only mode", () => {
  function writeFullTree(root: string, prefix: string, overrides: Record<string, string | number> = {}) {
    // Fixed on purpose: this tree and `baseManifest` are both invented here and
    // compared only with each other, never with the vendored crates.
    const vals = {
      current_schema_version: 45,
      min_reader_schema_version: 30,
      extraction_schema_version: "143",
      code_graph_schema_version: 2,
      resolution_reuse_epoch: "33",
      stack_lease_format: 2,
      host_contract_version: 4,
      csr_graph_version: 2,
      schema_version: 11,
      workbench_schema: 19,
      ...overrides,
    };
    const files: Record<string, string> = {
      "devmap-store/src/schema.rs": `pub const CURRENT_SCHEMA_VERSION: i32 = ${vals.current_schema_version};\npub const MIN_READER_SCHEMA_VERSION: i32 = ${vals.min_reader_schema_version};\n`,
      "devmap-extract/src/cache.rs": `pub const EXTRACTION_SCHEMA_VERSION: &str = "${vals.extraction_schema_version}";\n`,
      "devmap-query/src/code_graph.rs": `pub const CODE_GRAPH_SCHEMA_VERSION: u32 = ${vals.code_graph_schema_version};\n`,
      "devmap-resolve/src/resolver/resolve_all.rs": `pub const RESOLUTION_REUSE_EPOCH: &str = "${vals.resolution_reuse_epoch}";\n`,
      "devmap-query/src/stacked.rs": `pub const STACK_FORMAT_VERSION: u32 = ${vals.stack_lease_format};\n`,
      "devmap-query/src/contract.rs": `pub const HOST_CONTRACT_VERSION: u32 = ${vals.host_contract_version};\n`,
      "devmap-store/src/csr/graph.rs": `pub const DC_GRAPH_VERSION: u32 = ${vals.csr_graph_version};\n`,
      "dc-store/src/lib.rs": `pub const SCHEMA_VERSION: u32 = ${vals.schema_version};\n`,
      "dc-store/src/workbench/mod.rs": `pub const WORKBENCH_SCHEMA: i64 = ${vals.workbench_schema};\n`,
    };
    for (const [rel, text] of Object.entries(files)) {
      const full = path.join(root, prefix, rel);
      mkdirSync(path.dirname(full), { recursive: true });
      writeFileSync(full, text);
    }
  }

  function writeV1Manifest(devcouncil: string, doc: Record<string, unknown>) {
    const full = path.join(devcouncil, "protocols", "schema-versions", "v1.json");
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, JSON.stringify(doc, null, 2));
  }

  const baseManifest = {
    devmap_store: { current_schema_version: 45, min_reader_schema_version: 30 },
    devmap_formats: {
      extraction_schema_version: "143",
      code_graph_schema_version: 2,
      resolution_reuse_epoch: "33",
      stack_lease_format: 2,
      host_contract_version: 4,
      csr_graph_version: 2,
    },
    dc_store: { schema_version: 11, workbench_schema: 19 },
  };

  it("matches when all 10 v1.json format keys agree between DevCouncil and Waylode vendored crates", () => {
    const dc = mkdtempSync(path.join(tmpdir(), "waylode-v1-dc-"));
    const gp = mkdtempSync(path.join(tmpdir(), "waylode-v1-gp-"));
    tempDirs.push(dc, gp);
    writeFullTree(dc, "rust");
    writeFullTree(gp, path.join("src-tauri", "vendored"));
    writeV1Manifest(dc, baseManifest);
    const row = manifestFormatsRow(dc, gp);
    expect(row.verdict).toBe("match");
    expect(row.detail).toContain("csr_graph_version=2");
    expect(row.detail).toContain("resolution_reuse_epoch=33");
  });

  it("flags csr_graph_version and resolution_reuse_epoch drift as stale", () => {
    const dc = mkdtempSync(path.join(tmpdir(), "waylode-v1-drift-dc-"));
    const gp = mkdtempSync(path.join(tmpdir(), "waylode-v1-drift-gp-"));
    tempDirs.push(dc, gp);
    writeFullTree(dc, "rust");
    writeFullTree(gp, path.join("src-tauri", "vendored"), { csr_graph_version: 1, resolution_reuse_epoch: "32" });
    writeV1Manifest(dc, baseManifest);
    const row = manifestFormatsRow(dc, gp);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("csr_graph_version");
    expect(row.detail).toContain("resolution_reuse_epoch");
  });

  it("flags unmapped v1.json keys as unverifiable rather than ignoring them", () => {
    const dc = mkdtempSync(path.join(tmpdir(), "waylode-v1-unmapped-dc-"));
    const gp = mkdtempSync(path.join(tmpdir(), "waylode-v1-unmapped-gp-"));
    tempDirs.push(dc, gp);
    writeFullTree(dc, "rust");
    writeFullTree(gp, path.join("src-tauri", "vendored"));
    writeV1Manifest(dc, {
      ...baseManifest,
      devmap_formats: { ...baseManifest.devmap_formats, future_format_version: 1 },
    });
    const row = manifestFormatsRow(dc, gp);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("unmapped v1.json key devmap_formats.future_format_version");
  });

  it("flags host_contract_version drift between DevCouncil v1.json and vendored devmap-query", () => {
    const dc = mkdtempSync(path.join(tmpdir(), "waylode-v1-hc-dc-"));
    const gp = mkdtempSync(path.join(tmpdir(), "waylode-v1-hc-gp-"));
    tempDirs.push(dc, gp);
    writeFullTree(dc, "rust");
    writeFullTree(gp, path.join("src-tauri", "vendored"), { host_contract_version: 3 });
    writeV1Manifest(dc, baseManifest);
    const row = manifestFormatsRow(dc, gp);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("host_contract_version");
  });

  it("parses --source-only flag in parseArgs", () => {
    const parsed = parseArgs(["--source-only", "--json"]);
    expect("error" in parsed).toBe(false);
    if (!("error" in parsed)) {
      expect(parsed.sourceOnly).toBe(true);
      expect(parsed.json).toBe(true);
    }
  });
});

describe("the pinned serve contract", () => {
  it("is read where this repository keeps its copy, and the copy is the pinned one", () => {
    const repo = path.join(path.dirname(fileURLToPath(import.meta.url)), "..");
    const owner = mkdtempSync(path.join(tmpdir(), "waylode-serve-owner-"));
    try {
      mkdirSync(path.join(owner, "contracts"));
      writeFileSync(
        path.join(owner, "contracts", "serve.ops.schema.json"),
        readFileSync(path.join(repo, "packages", "shared-contracts", "serve.ops.schema.json")),
      );
      const [row] = pinnedContractRows({ gitpulseRoot: repo, devcouncilRoot: null, manviRoot: owner });
      expect(row.verdict, row.detail).toBe("match");
    } finally {
      rmSync(owner, { recursive: true, force: true });
    }
  });
});

describe("Manvi's mirror of DevCouncil's devmap.mcp schema", () => {
  const MIRROR = "contracts/devmap.mcp.schema.json";
  const PRODUCER = "backend/contracts/devmap.mcp.schema.json";
  const SCHEMA = '{"title":"devmap"}\n';

  function put(root: string, file: string, text: string) {
    mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    writeFileSync(path.join(root, file), text);
  }

  function commit(root: string): string {
    git(root, "add", "-A");
    git(root, "commit", "-q", "--allow-empty", "-m", "fixture");
    return git(root, "rev-parse", "HEAD");
  }

  function repo(files: Record<string, string>): { root: string; rev: string } {
    const root = mkdtempSync(path.join(tmpdir(), "waylode-mirror-"));
    tempDirs.push(root);
    git(root, "init", "-q");
    for (const [file, text] of Object.entries(files)) put(root, file, text);
    return { root, rev: commit(root) };
  }

  const pinsFile = (rev: string) => `# name\turl\tcommit\nDevCouncil\thttps://example.invalid/dc.git\t${rev}\n`;

  /** The row, through the list the check reports, so it is the one that runs. */
  function mirrorRow(manviRoot: string | null, devcouncilRoot: string | null, how: { sourceOnly?: boolean; manviNamed?: string } = {}) {
    const rows = pinnedContractRows({ gitpulseRoot: manviRoot ?? tmpdir(), devcouncilRoot, manviRoot, ...how });
    const found = rows.filter((row) => /^Manvi .*devmap\.mcp\.schema\.json/.test(row.reader));
    expect(found).toHaveLength(1);
    return found[0];
  }

  function fixture(mirror: string | null = SCHEMA, pins: (rev: string) => string | null = pinsFile) {
    const devcouncil = repo({ [PRODUCER]: SCHEMA });
    const text = pins(devcouncil.rev);
    const manvi = repo({
      ...(mirror === null ? {} : { [MIRROR]: mirror }),
      ...(text === null ? {} : { "scripts/module-pins.txt": text }),
    });
    return { devcouncil, manvi };
  }

  it("matches the mirror against the pinned commit, with no lockfile", () => {
    const { devcouncil, manvi } = fixture();
    const row = mirrorRow(manvi.root, devcouncil.root);
    expect(row.verdict, row.detail).toBe("match");
    expect(row.detail).toContain(manvi.rev.slice(0, 8));
    expect(row.detail).toContain(devcouncil.rev.slice(0, 8));
  }, PIN_TEST_TIMEOUT_MS);

  it("reads both sides from the commits, not the working copies", () => {
    const { devcouncil, manvi } = fixture();
    put(manvi.root, MIRROR, "edited, uncommitted\n");
    put(manvi.root, "scripts/module-pins.txt", "nothing\n");
    put(devcouncil.root, PRODUCER, "moved on\n");
    commit(devcouncil.root);
    const row = mirrorRow(manvi.root, devcouncil.root);
    expect(row.verdict, row.detail).toBe("match");
  }, PIN_TEST_TIMEOUT_MS);

  it("is stale when one byte differs", () => {
    const { devcouncil, manvi } = fixture('{"title":"devmaq"}\n');
    const row = mirrorRow(manvi.root, devcouncil.root);
    expect(row.verdict, row.detail).toBe("stale");
    expect(row.detail).toContain("differ");
  }, PIN_TEST_TIMEOUT_MS);

  it.each([
    ["the mirror is missing", () => fixture(null), `has no ${MIRROR}`],
    ["the pinned DevCouncil commit is missing", () => fixture(SCHEMA, () => pinsFile("0".repeat(40))), "DevCouncil has no commit 0000"],
    ["the pin line is missing", () => fixture(SCHEMA, () => "# name\turl\tcommit\n"), "names no DevCouncil commit"],
    ["the pins file is missing", () => fixture(SCHEMA, () => null), "has no scripts/module-pins.txt"],
  ])("is unverifiable and red when %s", (_name, build, named) => {
    const { devcouncil, manvi } = build();
    const row = mirrorRow(manvi.root, devcouncil.root);
    expect(row.verdict, row.detail).toBe("unverifiable");
    expect(row.detail).toContain(named);
    expect(summarize([row]).ok).toBe(false);
  }, PIN_TEST_TIMEOUT_MS);

  it("is unverifiable when the producer file is not in the pinned commit", () => {
    const devcouncil = repo({ "README.md": "empty\n" });
    const manvi = repo({ [MIRROR]: SCHEMA, "scripts/module-pins.txt": pinsFile(devcouncil.rev) });
    const row = mirrorRow(manvi.root, devcouncil.root);
    expect(row.verdict, row.detail).toBe("unverifiable");
    expect(row.detail).toContain(`has no ${PRODUCER}`);
  }, PIN_TEST_TIMEOUT_MS);

  it("is unverifiable, not absent, without a checkout or a repository", () => {
    const { devcouncil, manvi } = fixture();
    const bare = mkdtempSync(path.join(tmpdir(), "waylode-mirror-norepo-"));
    tempDirs.push(bare);
    for (const row of [mirrorRow(null, devcouncil.root), mirrorRow(manvi.root, null), mirrorRow(bare, devcouncil.root), mirrorRow(manvi.root, bare)]) {
      expect(row.verdict, row.detail).toBe("unverifiable");
    }
  }, PIN_TEST_TIMEOUT_MS);

  it("is absent, and listed, under --source-only when no Manvi checkout is found or named", () => {
    const { devcouncil } = fixture();
    const row = mirrorRow(null, devcouncil.root, { sourceOnly: true });
    expect(row.reader).toContain("devmap.mcp.schema.json");
    expect(row.verdict, row.detail).toBe("absent");
    expect(summarize([row]).summary).toContain("1 absent (not checked)");
  }, PIN_TEST_TIMEOUT_MS);

  it("is red without a Manvi checkout in the full check, or when the named one is not there", () => {
    const { devcouncil } = fixture();
    const full = mirrorRow(null, devcouncil.root);
    const named = mirrorRow(null, devcouncil.root, { sourceOnly: true, manviNamed: "/nonexistent/Manvi" });
    expect(named.detail).toContain("/nonexistent/Manvi");
    expect(full.detail).toContain("WAYLODE_MANVI_ROOT");
    expect(full.detail).toContain("--source-only");
    for (const row of [full, named]) {
      expect(row.verdict, row.detail).toBe("unverifiable");
      expect(summarize([row]).ok).toBe(false);
    }
  }, PIN_TEST_TIMEOUT_MS);

  it("does not pass over a lockfile Manvi has come to hold", () => {
    const { devcouncil, manvi } = fixture();
    put(manvi.root, "contracts/packages/contracts.lock.json", '{"version":1,"packages":{}}\n');
    commit(manvi.root);
    const row = mirrorRow(manvi.root, devcouncil.root);
    expect(row.verdict, row.detail).toBe("unverifiable");
    expect(row.detail).toContain("contracts.lock.json");
  }, PIN_TEST_TIMEOUT_MS);
});

describe("pinnedContractRow and localChecksumsRow", () => {
  it("reports stale when a consumer contract is unpinned or lags canonical producer", () => {
    const consumer = mkdtempSync(path.join(tmpdir(), "waylode-pin-consumer-"));
    const producer = mkdtempSync(path.join(tmpdir(), "waylode-pin-producer-"));
    tempDirs.push(consumer, producer);

    mkdirSync(path.join(consumer, "contracts"), { recursive: true });
    mkdirSync(path.join(producer, "contracts"), { recursive: true });
    writeFileSync(path.join(consumer, "contracts", "serve.ops.schema.json"), '{"v":1}\n');
    writeFileSync(path.join(producer, "contracts", "serve.ops.schema.json"), '{"v":2}\n');

    const unpinned = pinnedContractRow({
      reader: "serve contract pin",
      consumerRoot: consumer,
      consumerLabel: "GitPulse",
      pkgName: "@bharathvbcr/manvi-contracts",
      pkgFile: "serve.ops.schema.json",
      consumerPath: "contracts/serve.ops.schema.json",
      producerRoot: producer,
      producerPath: "contracts/serve.ops.schema.json",
    });
    expect(unpinned.verdict).toBe("stale");
    expect(unpinned.detail).toContain("not pinned");
    expect(unpinned.detail).toContain("drifted from canonical");
  });

  it("reports absent when producer checkout is missing", () => {
    const row = pinnedContractRow({
      reader: "serve contract pin",
      consumerRoot: path.resolve(path.dirname(fileURLToPath(import.meta.url)), ".."),
      consumerLabel: "GitPulse",
      pkgName: "@bharathvbcr/manvi-contracts",
      pkgFile: "serve.ops.schema.json",
      consumerPath: "contracts/serve.ops.schema.json",
      producerRoot: null,
      producerPath: "contracts/serve.ops.schema.json",
    });
    expect(row.verdict).toBe("absent");
  });

  it("reports match for GitPulse's own contracts/CHECKSUMS coverage", () => {
    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
    const row = localChecksumsRow(repoRoot);
    expect(row.verdict).toBe("match");
    expect(row.detail).toContain("contract files verified");
  });
});
