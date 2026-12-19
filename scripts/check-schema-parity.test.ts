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
  SERVE_CONTRACT,
  contractRow,
  devmapReading,
  gitpulseToolNames,
  jarvisPin,
  judge,
  loadManifestSchemas,
  localChecksumsRow,
  manviPin,
  parseArgs,
  pinReading,
  pinnedContractRow,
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

const K_STORE = "devmap_store.current_schema_version";
const K_DC_STORE = "dc_store.schema_version";
const K_WORKBENCH = "dc_store.workbench_schema";
const K_EXTRACT = "devmap_formats.extraction_schema_version";
const K_LEASE = "devmap_formats.stack_lease_format";
const K_CSR = "devmap_formats.csr_graph_version";
const K_EPOCH = "devmap_formats.resolution_reuse_epoch";

const TEST_REGISTRY = {
  [K_STORE]: {
    group: "devmap_store",
    key: "current_schema_version",
    label: "devmap store",
    constant: "CURRENT_SCHEMA_VERSION",
    file: "devmap-store/src/schema.rs",
  },
  [K_DC_STORE]: {
    group: "dc_store",
    key: "schema_version",
    label: "dc-store",
    constant: "SCHEMA_VERSION",
    file: "dc-store/src/schema.rs",
  },
  [K_WORKBENCH]: {
    group: "dc_store",
    key: "workbench_schema",
    label: "workbench",
    constant: "WORKBENCH_SCHEMA",
    file: "dc-store/src/workbench/schema.rs",
  },
  [K_EXTRACT]: {
    group: "devmap_formats",
    key: "extraction_schema_version",
    label: "devmap-extract",
    constant: "EXTRACTION_SCHEMA_VERSION",
    file: "devmap-extract/src/lib.rs",
  },
  [K_LEASE]: {
    group: "devmap_formats",
    key: "stack_lease_format",
    label: "stack lease",
    constant: "STACK_FORMAT_VERSION",
    file: "devmap-query/src/stack_lease.rs",
  },
  [K_CSR]: {
    group: "devmap_formats",
    key: "csr_graph_version",
    label: "csr graph",
    constant: "DC_GRAPH_VERSION",
    file: "devmap-store/src/csr/graph.rs",
  },
  [K_EPOCH]: {
    group: "devmap_formats",
    key: "resolution_reuse_epoch",
    label: "resolution reuse epoch",
    constant: "RESOLUTION_REUSE_EPOCH",
    file: "devmap-resolve/src/resolver/resolve_all.rs",
  },
};

const owner: Record<string, number> = {
  [K_STORE]: 27,
  [K_DC_STORE]: 9,
  [K_WORKBENCH]: 13,
  [K_EXTRACT]: 94,
  [K_LEASE]: 2,
  [K_CSR]: 2,
  [K_EPOCH]: 33,
};
const ALL = Object.keys(TEST_REGISTRY);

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

/** Build a `protocols/schema-versions/v1.json` document from `schemas` + `TEST_REGISTRY`. */
function manifestDoc(schemas: Record<string, number>) {
  const sources: Record<string, { file: string; constant: string; label: string }> = {};
  for (const [fullKey, spec] of Object.entries(TEST_REGISTRY)) {
    sources[fullKey] = { file: spec.file, constant: spec.constant, label: spec.label };
  }
  return {
    schema_version: 1,
    devmap_store: { current_schema_version: schemas[K_STORE] ?? owner[K_STORE] },
    dc_store: {
      schema_version: schemas[K_DC_STORE] ?? owner[K_DC_STORE],
      workbench_schema: schemas[K_WORKBENCH] ?? owner[K_WORKBENCH],
    },
    devmap_formats: {
      extraction_schema_version: String(schemas[K_EXTRACT] ?? owner[K_EXTRACT]),
      stack_lease_format: schemas[K_LEASE] ?? owner[K_LEASE],
      csr_graph_version: schemas[K_CSR] ?? owner[K_CSR],
      resolution_reuse_epoch: String(schemas[K_EPOCH] ?? owner[K_EPOCH]),
    },
    sources,
  };
}

/** Writes DevCouncil's schema files under `rust/` and `protocols/schema-versions/v1.json`. */
function writeOwner(root: string, schemas: Record<string, number>) {
  const files: Record<string, string> = {
    [TEST_REGISTRY[K_STORE].file]: `pub const CURRENT_SCHEMA_VERSION: i32 = ${schemas[K_STORE] ?? owner[K_STORE]};\npub const MIN_READER_SCHEMA_VERSION: i32 = 25;\n`,
    [TEST_REGISTRY[K_DC_STORE].file]: `pub const SCHEMA_VERSION: u32 = ${schemas[K_DC_STORE] ?? owner[K_DC_STORE]};\n`,
    [TEST_REGISTRY[K_WORKBENCH].file]: `pub const WORKBENCH_SCHEMA: i64 = ${schemas[K_WORKBENCH] ?? owner[K_WORKBENCH]};\n`,
    [TEST_REGISTRY[K_EXTRACT].file]: `pub const EXTRACTION_SCHEMA_VERSION: &str = "${schemas[K_EXTRACT] ?? owner[K_EXTRACT]}";\n`,
    [TEST_REGISTRY[K_LEASE].file]: `pub const STACK_FORMAT_VERSION: u32 = ${schemas[K_LEASE] ?? owner[K_LEASE]};\n`,
    [TEST_REGISTRY[K_CSR].file]: `pub const DC_GRAPH_VERSION: u32 = ${schemas[K_CSR] ?? owner[K_CSR]};\n`,
    [TEST_REGISTRY[K_EPOCH].file]: `pub const RESOLUTION_REUSE_EPOCH: &str = "${schemas[K_EPOCH] ?? owner[K_EPOCH]}";\n`,
  };
  for (const [file, text] of Object.entries(files)) {
    const full = path.join(root, "rust", file);
    mkdirSync(path.dirname(full), { recursive: true });
    writeFileSync(full, text);
  }
  const v1 = path.join(root, "protocols", "schema-versions", "v1.json");
  mkdirSync(path.dirname(v1), { recursive: true });
  writeFileSync(v1, JSON.stringify(manifestDoc(schemas), null, 2));
}

/** A DevCouncil-shaped repository with three commits; returns their shas. */
function devcouncilFixture() {
  const root = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-parity-"));
  tempDirs.push(root);
  git(root, "init", "-q");
  writeOwner(root, { ...owner, [K_STORE]: 26 });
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

describe("loadManifestSchemas", () => {
  it("dynamically loads every format key including csr_graph_version, resolution_reuse_epoch, and newly added keys", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-manifest-dynamic-"));
    tempDirs.push(root);
    const v1 = path.join(root, "protocols", "schema-versions", "v1.json");
    mkdirSync(path.dirname(v1), { recursive: true });
    const doc = manifestDoc(owner);
    (doc.devmap_formats as Record<string, unknown>).synthetic_binary_version = 7;
    doc.sources["devmap_formats.synthetic_binary_version"] = {
      file: "devmap-store/src/synthetic.rs",
      constant: "SYNTHETIC_BINARY_VERSION",
      label: "synthetic binary",
    };
    writeFileSync(v1, JSON.stringify(doc, null, 2));

    const registry = loadManifestSchemas(root);
    expect(registry[K_CSR]).toMatchObject({
      constant: "DC_GRAPH_VERSION",
      file: "devmap-store/src/csr/graph.rs",
      manifestValue: 2,
    });
    expect(registry[K_EPOCH]).toMatchObject({
      constant: "RESOLUTION_REUSE_EPOCH",
      file: "devmap-resolve/src/resolver/resolve_all.rs",
      manifestValue: 33,
    });
    // Zero hardcoded format keys: a synthetic key in v1.json is discovered automatically.
    expect(registry["devmap_formats.synthetic_binary_version"]).toMatchObject({
      constant: "SYNTHETIC_BINARY_VERSION",
      file: "devmap-store/src/synthetic.rs",
      label: "synthetic binary",
      manifestValue: 7,
    });
  });

  it("fails closed when sources metadata is missing for any manifest key", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-manifest-missing-src-"));
    tempDirs.push(root);
    const v1 = path.join(root, "protocols", "schema-versions", "v1.json");
    mkdirSync(path.dirname(v1), { recursive: true });
    const doc = manifestDoc(owner);
    delete doc.sources[K_CSR];
    writeFileSync(v1, JSON.stringify(doc, null, 2));

    expect(() => loadManifestSchemas(root)).toThrow(/sources is missing metadata for "devmap_formats\.csr_graph_version"/);
  });
});

describe("rustConstant", () => {
  it("reads the integer constant whatever its integer type", () => {
    expect(rustConstant("pub const CURRENT_SCHEMA_VERSION: i32 = 27;", "CURRENT_SCHEMA_VERSION")).toBe(27);
    expect(rustConstant("pub const SCHEMA_VERSION: u32 = 9;", "SCHEMA_VERSION")).toBe(9);
    expect(rustConstant("pub const WORKBENCH_SCHEMA: i64 = 13;", "WORKBENCH_SCHEMA")).toBe(13);
    expect(rustConstant("pub const DC_GRAPH_VERSION: u32 = 2;", "DC_GRAPH_VERSION")).toBe(2);
  });

  it("does not read one constant as another whose name it ends with", () => {
    expect(rustConstant("pub const MIN_READER_SCHEMA_VERSION: i32 = 25;", "SCHEMA_VERSION")).toBeNull();
    expect(rustConstant("pub const DC_SCHEMA_VERSION: u32 = 4;", "SCHEMA_VERSION")).toBeNull();
  });

  it("reads devmap-extract's and devmap-resolve's string constants as the number they name", () => {
    expect(rustConstant('pub const EXTRACTION_SCHEMA_VERSION: &str = "94";', "EXTRACTION_SCHEMA_VERSION")).toBe(94);
    expect(rustConstant("pub const EXTRACTION_SCHEMA_VERSION: &'static str = \"7\" ;", "EXTRACTION_SCHEMA_VERSION")).toBe(7);
    expect(rustConstant('pub const RESOLUTION_REUSE_EPOCH: &str = "33";', "RESOLUTION_REUSE_EPOCH")).toBe(33);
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
      file === TEST_REGISTRY[K_EXTRACT].file
        ? 'pub const EXTRACTION_SCHEMA_VERSION: &str = "94a";'
        : [
            "pub const CURRENT_SCHEMA_VERSION: i32 = 1;",
            "pub const SCHEMA_VERSION: u32 = 1;",
            "pub const WORKBENCH_SCHEMA: i64 = 1;",
            "pub const STACK_FORMAT_VERSION: u32 = 1;",
            "pub const DC_GRAPH_VERSION: u32 = 2;",
            'pub const RESOLUTION_REUSE_EPOCH: &str = "33";',
          ].join("\n");
    expect(() => readSchemas(read, TEST_REGISTRY)).toThrow(/EXTRACTION_SCHEMA_VERSION not found/);
  });

  it("refuses an owner file without the constant rather than leaving it undefined", () => {
    expect(() => readSchemas(() => "// nothing here", TEST_REGISTRY)).toThrow(/CURRENT_SCHEMA_VERSION not found/);
  });
});

describe("judge", () => {
  it("matches a reader that reports what the owner writes", () => {
    expect(judge(owner, { reader: "r", keys: [...ALL], schemas: { ...owner } }, TEST_REGISTRY).verdict).toBe("match");
  });

  it("calls a reader one schema behind stale and names both numbers", () => {
    const row = judge(owner, { reader: "waylode-mcp", keys: [...ALL], schemas: { ...owner, [K_STORE]: 26 } }, TEST_REGISTRY);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap store 26, DevCouncil writes 27");
  });

  it("calls a reader stale when csr_graph_version or resolution_reuse_epoch drifts", () => {
    const staleCsr = judge(owner, { reader: "Waylode vendored crates", keys: [...ALL], schemas: { ...owner, [K_CSR]: 1 } }, TEST_REGISTRY);
    expect(staleCsr.verdict).toBe("stale");
    expect(staleCsr.detail).toContain("csr graph 1, DevCouncil writes 2");

    const staleEpoch = judge(owner, { reader: "Waylode vendored crates", keys: [...ALL], schemas: { ...owner, [K_EPOCH]: 32 } }, TEST_REGISTRY);
    expect(staleEpoch.verdict).toBe("stale");
    expect(staleEpoch.detail).toContain("resolution reuse epoch 32, DevCouncil writes 33");
  });

  it("calls a reader ahead of the owner stale too: it is not reading what is written", () => {
    expect(judge(owner, { reader: "r", keys: [K_WORKBENCH], schemas: { [K_WORKBENCH]: 14 } }, TEST_REGISTRY).verdict).toBe("stale");
  });

  it("never reads a schema the reader did not report as a match", () => {
    const row = judge(owner, { reader: "old waylode-mcp", keys: [...ALL], schemas: { [K_STORE]: 27 } }, TEST_REGISTRY);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("dc-store, workbench, devmap-extract");
  });

  it("calls a reader stale when one schema is behind even if another went unreported", () => {
    const row = judge(owner, { reader: "old pin", keys: [...ALL], schemas: { [K_STORE]: 23, [K_DC_STORE]: 9 } }, TEST_REGISTRY);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap store 23, DevCouncil writes 27");
    expect(row.detail).toContain("does not report workbench");
  });

  it("calls a vendored extractor at 87 stale against DevCouncil's 94, and a match at 94", () => {
    const stale = judge(owner, { reader: "Waylode vendored crates", keys: [...ALL], schemas: { ...owner, [K_EXTRACT]: 87 } }, TEST_REGISTRY);
    expect(stale.verdict).toBe("stale");
    expect(stale.detail).toContain("devmap-extract 87, DevCouncil writes 94");
    expect(judge(owner, { reader: "Waylode vendored crates", keys: [...ALL], schemas: { ...owner } }, TEST_REGISTRY).verdict).toBe("match");
  });

  it("calls a consumer that cannot report its extract version unverifiable, and the summary fails", () => {
    const withoutExtract = { ...owner };
    delete withoutExtract[K_EXTRACT];
    const row = judge(owner, { reader: "old waylode-mcp", keys: [...ALL], schemas: withoutExtract }, TEST_REGISTRY);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("does not report devmap-extract");
    expect(summarize([judge(owner, { reader: "ok", keys: [...ALL], schemas: { ...owner } }, TEST_REGISTRY), row]).ok).toBe(false);
  });

  it("keeps a probe that failed apart from one that is not installed", () => {
    expect(judge(owner, { reader: "r", keys: [...ALL], error: "no handshake" }, TEST_REGISTRY).verdict).toBe("unverifiable");
    expect(judge(owner, { reader: "r", keys: [...ALL], absent: "not on PATH" }, TEST_REGISTRY).verdict).toBe("absent");
  });

  it("compares only the keys a reader is asked for", () => {
    expect(judge(owner, { reader: "dcstore", keys: [K_WORKBENCH], schemas: { [K_WORKBENCH]: 13 } }, TEST_REGISTRY).verdict).toBe("match");
  });
});

describe("devmapReading", () => {
  const cli = (
    extract: number | null,
    lease: number | null = owner[K_LEASE],
    csrGraph: number | null = owner[K_CSR],
    resolutionReuseEpoch: number | null = owner[K_EPOCH],
  ) => ({
    available: true as const,
    expected: 27,
    versionLine: "devmap 0.2.4",
    source: "version",
    extract,
    lease,
    codeGraph: null,
    hostContract: null,
    csrGraph,
    resolutionReuseEpoch,
  });

  it("is unverifiable for extract while devmap --version does not print it, and says what to change", () => {
    const row = judge(owner, devmapReading(cli(null), TEST_REGISTRY), TEST_REGISTRY);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("does not report devmap-extract");
    expect(row.detail).toContain("DevCouncil must add it");
  });

  it("matches once devmap prints all formats, and is stale when extract, csr_graph_version, or resolution_reuse_epoch is behind", () => {
    expect(judge(owner, devmapReading(cli(94), TEST_REGISTRY), TEST_REGISTRY).verdict).toBe("match");
    expect(judge(owner, devmapReading(cli(93), TEST_REGISTRY), TEST_REGISTRY).verdict).toBe("stale");
    const staleCsr = judge(owner, devmapReading(cli(94, 2, 1, 33), TEST_REGISTRY), TEST_REGISTRY);
    expect(staleCsr.verdict).toBe("stale");
    expect(staleCsr.detail).toContain("csr graph 1, DevCouncil writes 2");
    const staleEpoch = judge(owner, devmapReading(cli(94, 2, 2, 32), TEST_REGISTRY), TEST_REGISTRY);
    expect(staleEpoch.verdict).toBe("stale");
    expect(staleEpoch.detail).toContain("resolution reuse epoch 32, DevCouncil writes 33");
  });
});

describe("stack-lease format", () => {
  const cli = (lease: number | null) => ({
    available: true as const,
    expected: 27,
    versionLine: "devmap 0.2.5",
    source: "version",
    extract: 94,
    lease,
    codeGraph: null,
    hostContract: null,
    csrGraph: owner[K_CSR],
    resolutionReuseEpoch: owner[K_EPOCH],
  });

  it("reads the vendored writer's STACK_FORMAT_VERSION from source", () => {
    expect(rustConstant("pub const STACK_FORMAT_VERSION: u32 = 2;", "STACK_FORMAT_VERSION")).toBe(2);
  });

  it("calls a devmap that reads only lease format 1 stale against a writer of format 2", () => {
    const row = judge(owner, devmapReading(cli(1), TEST_REGISTRY), TEST_REGISTRY);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("stack lease 1, DevCouncil writes 2");
  });

  it("matches a devmap that reads format 2", () => {
    expect(judge(owner, devmapReading(cli(2), TEST_REGISTRY), TEST_REGISTRY).verdict).toBe("match");
  });

  it("is unverifiable, not skipped, for a devmap that cannot report its lease format, and says what to print", () => {
    const row = judge(owner, devmapReading(cli(null), TEST_REGISTRY), TEST_REGISTRY);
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
    expect(schemasAt(root, old)).toEqual({ ...owner, [K_STORE]: 26 });
    expect(schemasAt(root, bump)).toEqual(owner);
  }, PIN_TEST_TIMEOUT_MS);

  it("calls a pin whose schemas DevCouncil has since moved stale", () => {
    const { root, old, head } = devcouncilFixture();
    const consumer = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-consumer-"));
    tempDirs.push(consumer);
    writeFileSync(path.join(consumer, "upstream.lock.json"), JSON.stringify({ devcouncil: { revision: old } }));
    const row = judge(owner, pinReading("Jarvis pin", root, head, consumer, "upstream.lock.json", jarvisPin), TEST_REGISTRY);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap store 26, DevCouncil writes 27");
  }, PIN_TEST_TIMEOUT_MS);

  it("calls a pin behind HEAD with the same schemas a match, and says it is behind", () => {
    const { root, bump, head } = devcouncilFixture();
    const consumer = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-consumer-"));
    tempDirs.push(consumer);
    writeFileSync(path.join(consumer, "upstream.lock.json"), JSON.stringify({ devcouncil: { revision: bump } }));
    const row = judge(owner, pinReading("Jarvis pin", root, head, consumer, "upstream.lock.json", jarvisPin), TEST_REGISTRY);
    expect(row.verdict).toBe("match");
    expect(row.detail).toContain(`pins ${bump.slice(0, 8)}, DevCouncil HEAD is ${head.slice(0, 8)}`);
  }, PIN_TEST_TIMEOUT_MS);

  it("reports a pin the local clone does not have as unverifiable, not stale or matching", () => {
    const { root, head } = devcouncilFixture();
    const consumer = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-consumer-"));
    tempDirs.push(consumer);
    writeFileSync(path.join(consumer, "upstream.lock.json"), JSON.stringify({ devcouncil: { revision: "c".repeat(40) } }));
    const row = judge(owner, pinReading("Jarvis pin", root, head, consumer, "upstream.lock.json", jarvisPin), TEST_REGISTRY);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toMatch(/fetch it/);
  }, PIN_TEST_TIMEOUT_MS);

  it("reads a pin from before the extract constant existed as unverifiable for it, not a crash", () => {
    const { root, old } = devcouncilFixture();
    writeFileSync(path.join(root, "rust", TEST_REGISTRY[K_EXTRACT].file), "// no constant yet\n");
    git(root, "add", "-A");
    git(root, "commit", "-q", "-m", "drop extract");
    const row = judge(owner, { reader: "Manvi pin", keys: [...ALL], schemas: schemasAt(root, git(root, "rev-parse", "HEAD")) }, TEST_REGISTRY);
    expect(row.verdict).toBe("unverifiable");
    expect(schemasAt(root, old)).toHaveProperty(K_EXTRACT, 94);
  }, PIN_TEST_TIMEOUT_MS);

  it("reads a pin from before a schema was versioned as stale on what it did declare", () => {
    const root = mkdtempSync(path.join(tmpdir(), "gitpulse-schema-early-"));
    tempDirs.push(root);
    git(root, "init", "-q");
    writeOwner(root, { ...owner, [K_STORE]: 23, [K_WORKBENCH]: 0 });
    // Before the workbench schema existed: no constant in its file.
    writeFileSync(path.join(root, "rust", TEST_REGISTRY[K_WORKBENCH].file), "const SCHEMA: &str = \"\";\n");
    git(root, "add", "-A");
    git(root, "commit", "-q", "-m", "early");
    const early = git(root, "rev-parse", "HEAD");
    const expectedEarly = { ...owner, [K_STORE]: 23 };
    delete expectedEarly[K_WORKBENCH];
    expect(schemasAt(root, early, undefined, TEST_REGISTRY)).toEqual(expectedEarly);
    const row = judge(owner, { reader: "Jarvis pin", keys: [...ALL], schemas: schemasAt(root, early, undefined, TEST_REGISTRY) }, TEST_REGISTRY);
    expect(row.verdict).toBe("stale");
  }, PIN_TEST_TIMEOUT_MS);

  it("reports a consumer that is not checked out here as absent", () => {
    const row = judge(owner, pinReading("Jarvis pin", "/nowhere", "", null, "upstream.lock.json", jarvisPin), TEST_REGISTRY);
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
    expect(parseArgs(["--json", "--app", "/x/Waylode.app", "--timeout", "500"])).toEqual({ app: "/x/Waylode.app", timeoutMs: 500, json: true });
    expect(parseArgs(["--timeout", "0"])).toHaveProperty("error");
    expect(parseArgs(["--bogus"])).toHaveProperty("error");
  });
});

describe("devmap tool-list row", () => {
  const UPSTREAM_SRC = `
const TOOLS: &[(&str, &str)] = &[
    ("devmap_status", "status"),
    // ("devmap_commented", "commented"),
    ("devmap_search", "search"),
    ("devmap_ask", "ask"),
];
pub const TOOL_NAMES: &[&str] = &{ [] };
`;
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
  const upstreamFixture = `const TOOLS: &[(&str, &str)] = &[${[...(realNames ?? []), "devmap_not_served_here"]
    .map((n) => `("${n}", "x"),`)
    .join("")}];`;

  it("parses upstream's TOOLS table and skips commented entries", () => {
    expect(upstreamToolNames(UPSTREAM_SRC)).toEqual(["devmap_status", "devmap_search", "devmap_ask"]);
  });
  it("parses upstream's ToolDef table, whose entries carry nested slices", () => {
    const toolDefs = `const TOOLS: &[ToolDef] = &[
    ToolDef { name: "devmap_status", cmd: "status", narrowing_params: &["summary"], budget_note: None },
    // ToolDef { name: "devmap_commented", cmd: "x", narrowing_params: &[] },
    ToolDef { name: "devmap_search", cmd: "search", blurb: "a ] in a string", narrowing_params: &["budget", "paths"] },
];
pub const TOOL_NAMES: &[&str] = &[];`;
    expect(upstreamToolNames(toolDefs)).toEqual(["devmap_status", "devmap_search"]);
  });
  it("parses GitPulse's TOOL_NAMES and skips doc comments", () => {
    expect(gitpulseToolNames(GITPULSE_SRC)).toEqual(["devmap_search", "devmap_status"]);
  });
  it("returns null when there is no list", () => {
    expect(upstreamToolNames("fn main() {}")).toBeNull();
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
    expect(toolNamesRowAt("/nowhere", REV, shown(upstreamFixture)).verdict).toBe("match");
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
    expect(toolNamesRowAt("/nowhere", null, shown(UPSTREAM_SRC)).verdict).toBe("unverifiable");
  });
  it("is unverifiable when git cannot show the file at the rev", () => {
    const fail = ((..._a: unknown[]) => ({ status: 128, stdout: "", stderr: "fatal: bad object" }) as never) as never;
    const row = toolNamesRowAt("/nowhere", REV, fail);
    expect(row.verdict).toBe("unverifiable");
    expect(row.detail).toContain("bad object");
  });
  it("is unverifiable when the file at the rev has no TOOLS table", () => {
    expect(toolNamesRowAt("/nowhere", REV, shown("fn x() {}")).verdict).toBe("unverifiable");
  });
});

describe("protocolManifestReading and legacy server mismatch detection", () => {
  it("checks DevCouncil protocols/schema-versions/v1.json including EXTRACTION_SCHEMA_VERSION, csr_graph_version, and resolution_reuse_epoch", () => {
    const root = mkdtempSync(path.join(tmpdir(), "waylode-proto-v1-"));
    tempDirs.push(root);
    const v1 = path.join(root, "protocols", "schema-versions", "v1.json");
    mkdirSync(path.dirname(v1), { recursive: true });
    writeFileSync(v1, JSON.stringify(manifestDoc(owner)));
    expect(judge(owner, protocolManifestReading(root, TEST_REGISTRY), TEST_REGISTRY).verdict).toBe("match");

    // Stale EXTRACTION_SCHEMA_VERSION (e.g. 91 vs 94) fails closed as stale.
    writeFileSync(v1, JSON.stringify(manifestDoc({ ...owner, [K_EXTRACT]: 91 })));
    const stale = judge(owner, protocolManifestReading(root, TEST_REGISTRY), TEST_REGISTRY);
    expect(stale.verdict).toBe("stale");
    expect(stale.detail).toContain("devmap-extract 91, DevCouncil writes 94");

    // Stale csr_graph_version or resolution_reuse_epoch fails closed as stale.
    writeFileSync(v1, JSON.stringify(manifestDoc({ ...owner, [K_CSR]: 1, [K_EPOCH]: 32 })));
    const staleFormats = judge(owner, protocolManifestReading(root, TEST_REGISTRY), TEST_REGISTRY);
    expect(staleFormats.verdict).toBe("stale");
    expect(staleFormats.detail).toContain("csr graph 1, DevCouncil writes 2");
    expect(staleFormats.detail).toContain("resolution reuse epoch 32, DevCouncil writes 33");
  });

  it.skipIf(process.platform === "win32")(
    "probes a legacy gitpulse-mcp serving gitpulse://server/manifest and flags extraction, csr_graph_version, and resolution_reuse_epoch mismatches",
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
              storeSchemaVersion: ${owner[K_STORE]},
              dcStoreSchemaVersion: ${owner[K_DC_STORE]},
              workbenchSchemaVersion: ${owner[K_WORKBENCH]},
              extractionSchemaVersion: 91,
              stackLeaseFormatVersion: ${owner[K_LEASE]},
              csrGraphVersion: 1,
              resolutionReuseEpoch: 32,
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
        { allowLegacyManifestUri: true, registry: TEST_REGISTRY },
      );
      const row = judge(owner, reading, TEST_REGISTRY);
      expect(row.verdict).toBe("stale");
      expect(row.detail).toContain("devmap-extract 91, DevCouncil writes 94");
      expect(row.detail).toContain("csr graph 1, DevCouncil writes 2");
      expect(row.detail).toContain("resolution reuse epoch 32, DevCouncil writes 33");
    },
  );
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
