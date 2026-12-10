import { spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import { wallClockBudget } from "../src/lib/testing/wallClock";
import { readCliSchema } from "./check-vendor-schema.mjs";
import {
  SCHEMAS,
  SERVE_CONTRACT,
  SHARED_ENVELOPE_KEYS,
  SHARED_STATUS_KEYS,
  citedDevmapTools,
  compareLiveToolsList,
  contractRow,
  devmapReading,
  envelopeParityRow,
  gitpulseStatusFields,
  gitpulseToolNames,
  gitpulseToolSchemas,
  guidedToolsRow,
  guidedToolsRowInRepo,
  impactHasLayers,
  jarvisPin,
  jsonBinaryReading,
  jsonBinaryReadings,
  judge,
  liveToolsListRow,
  loadSchemaRegistry,
  manviPin,
  parseArgs,
  parseSchemaManifest,
  pinReading,
  protocolManifestReading,
  readSchemas,
  rustConstant,
  schemasAt,
  serverReading,
  statusParityRow,
  summarize,
  toolNamesRow,
  toolNamesRowAt,
  toolSchemasRow,
  toolSchemasRowAt,
  upstreamEnvelopeProperties,
  upstreamStatusFields,
  upstreamStatusProperties,
  upstreamToolNames,
  upstreamToolSchemas,
  waylodeEnvelopeProperties,
  waylodeStatusProperties,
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

describe("guided devmap_* tools and impact layers parity", () => {
  const SAMPLE_PARITY = `
    pub const TOOL_NAMES: &[&str] = &[
      "devmap_status",
      "devmap_impact",
      "devmap_blast",
      "devmap_doc_drift",
    ];
    tool_args! {
      pub(super) struct ImpactArgs {
        repo_path: String = repo_spec(),
        target: String = path_spec("target"),
        layers: Option<bool> = Spec::Bool { desc: "layers" },
      }
    }
  `;

  it("passes against the real repository SKILL.md, AGENTS.md, and devmap_parity.rs", () => {
    const row = guidedToolsRowInRepo();
    expect(row.verdict, row.detail).toBe("match");
    expect(row.detail).toContain("devmap_impact exposes layers");
  });

  it("extracts cited devmap_* tools and skips standalone-only lines", () => {
    const cited = citedDevmapTools([
      "Use `devmap_impact` and `devmap_blast` for blast radius.",
      "Use `devmap_routes` (standalone-only) on standalone devmap mcp.",
      "Wildcards like `devmap_*` are ignored.",
    ].join("\n"));
    expect(cited).toEqual(["devmap_blast", "devmap_impact"]);
  });

  it("flags a guided tool missing from waylode-mcp TOOL_NAMES as stale", () => {
    const row = guidedToolsRow(SAMPLE_PARITY, [
      { label: "SKILL.md", text: "Run `devmap_impact` and `devmap_routes`." },
    ]);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("devmap_routes");
    expect(summarize([row]).ok).toBe(false);
  });

  it("flags missing layers on ImpactArgs as stale", () => {
    const withoutLayers = SAMPLE_PARITY.replace(/layers:.*\n/, "");
    expect(impactHasLayers(withoutLayers)).toBe(false);
    const row = guidedToolsRow(withoutLayers, [
      { label: "SKILL.md", text: "Run `devmap_impact`." },
    ]);
    expect(row.verdict).toBe("stale");
    expect(row.detail).toContain("layers");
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

describe("manifest-driven schema registry and generic JSON binary probing", () => {
  it("loads new schema keys dynamically from v1.json components without editing SCHEMAS", () => {
    const root = mkdtempSync(path.join(tmpdir(), "waylode-dynamic-manifest-"));
    tempDirs.push(root);
    const v1 = path.join(root, "protocols", "schema-versions", "v1.json");
    mkdirSync(path.dirname(v1), { recursive: true });
    writeFileSync(
      v1,
      JSON.stringify({
        devmap_store: { current_schema_version: 30, min_reader_schema_version: 30 },
        dc_grep: { schema_version: 1, cache_schema: 4 },
        custom_component: { format_version: 7 },
        components: {
          store: {
            label: "devmap store",
            manifest_path: ["devmap_store", "current_schema_version"],
            file: "devmap-store/src/schema.rs",
            constant: "CURRENT_SCHEMA_VERSION",
          },
          minReader: {
            label: "devmap min reader",
            manifest_path: ["devmap_store", "min_reader_schema_version"],
            file: "devmap-store/src/schema.rs",
            constant: "MIN_READER_SCHEMA_VERSION",
          },
          dcGrepCache: {
            label: "dc-grep cache",
            manifest_path: ["dc_grep", "cache_schema"],
            file: "dc-grep/src/index.rs",
            constant: "CACHE_SCHEMA",
          },
          customFormat: {
            label: "custom format",
            manifest_path: ["custom_component", "format_version"],
            file: "custom/src/lib.rs",
            constant: "FORMAT_VERSION",
          },
        },
      }),
    );

    const registry = loadSchemaRegistry(root);
    expect(Object.keys(registry)).toEqual(["store", "minReader", "dcGrepCache", "customFormat"]);

    const reading = protocolManifestReading(root, registry);
    expect(reading.keys).toEqual(["store", "minReader", "dcGrepCache", "customFormat"]);
    expect(reading.schemas).toEqual({ store: 30, minReader: 30, dcGrepCache: 4, customFormat: 7 });

    const ownerValues = { store: 30, minReader: 30, dcGrepCache: 4, customFormat: 7 };
    expect(judge(ownerValues, reading, registry).verdict).toBe("match");
    expect(judge({ ...ownerValues, customFormat: 8 }, reading, registry).verdict).toBe("stale");
  });

  it("falls back to legacy 5-key SCHEMAS when v1.json predates components", () => {
    const legacy = parseSchemaManifest({
      devmap_store: { current_schema_version: 30 },
      dc_store: { schema_version: 11, workbench_schema: 17 },
    });
    expect(legacy).toBe(SCHEMAS);
  });

  it("probes dcstore, dcverify, and dcgrep generically from manifest probe definitions", () => {
    const registry = parseSchemaManifest({
      components: {
        dcStore: {
          label: "dc-store",
          manifest_path: ["dc_store", "schema_version"],
          file: "dc-store/src/lib.rs",
          constant: "SCHEMA_VERSION",
          probe: { binary: "dcstore", kind: "json_version", field: "schema_version" },
        },
        workbench: {
          label: "workbench",
          manifest_path: ["dc_store", "workbench_schema"],
          file: "dc-store/src/workbench/mod.rs",
          constant: "WORKBENCH_SCHEMA",
          probe: { binary: "dcstore", kind: "json_version", field: "workbench_schema" },
        },
        dcVerify: {
          label: "dc-verify",
          manifest_path: ["dc_verify", "schema_version"],
          file: "dc-verify/src/lib.rs",
          constant: "SCHEMA_VERSION",
          probe: { binary: "dcverify", kind: "json_version", field: "schema_version" },
        },
        dcGrep: {
          label: "dc-grep",
          manifest_path: ["dc_grep", "schema_version"],
          file: "dc-grep/src/lib.rs",
          constant: "SCHEMA_VERSION",
          probe: { binary: "dcgrep", kind: "json_version", field: "schema_version" },
        },
      },
    });

    const outputs: Record<string, string> = {
      "/bin/dcstore": JSON.stringify({ ok: true, id: "dcstore", schema_version: 11, workbench_schema: 17 }),
      "/bin/dcverify": JSON.stringify({ ok: true, id: "dcverify", schema_version: 1 }),
      "/bin/dcgrep": JSON.stringify({ ok: true, id: "dcgrep", schema_version: 2 }),
    };
    const resolve = (name: string) => `/bin/${name}`;
    const run = ((bin: string) => ({ status: 0, stdout: `${outputs[bin]}\n`, stderr: "" }) as never) as never;

    const readings = jsonBinaryReadings(registry, resolve, run);
    expect(readings.map((r) => r.reader)).toEqual(["dcstore (PATH)", "dcverify (PATH)", "dcgrep (PATH)"]);

    const expectedOwner = { dcStore: 11, workbench: 17, dcVerify: 1, dcGrep: 1 };
    expect(judge(expectedOwner, readings[0], registry).verdict).toBe("match");
    expect(judge(expectedOwner, readings[1], registry).verdict).toBe("match");
    const staleGrep = judge(expectedOwner, readings[2], registry);
    expect(staleGrep.verdict).toBe("stale");
    expect(staleGrep.detail).toContain("dc-grep 2, DevCouncil writes 1");

    // Missing field is unverifiable, absent binary is absent.
    const missingField = jsonBinaryReading(
      "dcstore",
      [
        { key: "dcStore", field: "schema_version" },
        { key: "workbench", field: "workbench_schema" },
      ],
      () => "/bin/dcstore",
      (() => ({ status: 0, stdout: JSON.stringify({ ok: true, workbench_schema: 17 }), stderr: "" }) as never) as never,
    );
    expect(judge(expectedOwner, missingField, registry).verdict).toBe("unverifiable");
    expect(jsonBinaryReading("dcverify", [{ key: "dcVerify", field: "schema_version" }], () => null).absent).toBe("not on PATH");
  });
});

describe("MCP envelope and status readiness parity", () => {
  const realWaylodeSrc = readFileSync(
    fileURLToPath(new URL("../src-tauri/src/mcp/devmap_parity.rs", import.meta.url)),
    "utf8",
  );

  it("extracts every shared envelope and status readiness property from Waylode's real devmap_parity.rs", () => {
    const envProps = waylodeEnvelopeProperties(realWaylodeSrc);
    expect(envProps).not.toBeNull();
    for (const key of SHARED_ENVELOPE_KEYS) {
      expect(envProps).toHaveProperty(key);
    }
    const statusProps = waylodeStatusProperties(realWaylodeSrc);
    expect(statusProps).not.toBeNull();
    for (const key of SHARED_STATUS_KEYS) {
      expect(statusProps).toHaveProperty(key);
    }
  });

  it("matches identical envelope and status schemas and flags type or missing-field drift as stale", () => {
    const upstreamSrc = `
fn budgeted_envelope(items: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "source_freshness": {"type": "object"},
            "items": {"type": "array"},
            "shown": {"type": "integer"},
            "hidden": {"type": "integer"},
            "total": {"type": "integer"},
            "truncated": {"type": "boolean"},
            "walk_incomplete": {"type": ["string", "null"]},
            "note": {"type": ["string", "null"]}
        }
    })
}
fn describe_output(cmd: &str) -> Value {
    match cmd {
        "status" => json!({
            "type": "object",
            "properties": {
                "source_freshness": {"type": "object"},
                "query_ready": {"type": "boolean"},
                "schema_outdated": {"type": "boolean"},
                "rebuild_required": {"type": "boolean"},
                "degraded_reason": {"type": ["string", "null"]}
            }
        }),
        _ => json!({})
    }
}
`;
    const wEnv = waylodeEnvelopeProperties(realWaylodeSrc);
    const uEnv = upstreamEnvelopeProperties(upstreamSrc);
    expect(envelopeParityRow(wEnv, uEnv).verdict).toBe("match");

    const wStatus = waylodeStatusProperties(realWaylodeSrc);
    const uStatus = upstreamStatusProperties(upstreamSrc);
    expect(statusParityRow(wStatus, uStatus).verdict).toBe("match");

    const driftedEnv = envelopeParityRow(wEnv, { ...(uEnv ?? {}), walk_incomplete: "boolean" });
    expect(driftedEnv.verdict).toBe("stale");
    expect(driftedEnv.detail).toContain("walk_incomplete");

    const missingStatus = statusParityRow(wStatus, { ...(uStatus ?? {}), query_ready: undefined as never });
    expect(missingStatus.verdict).toBe("stale");
    expect(missingStatus.detail).toContain("query_ready");

    expect(envelopeParityRow(null, uEnv).verdict).toBe("unverifiable");
    expect(statusParityRow(wStatus, null).verdict).toBe("unverifiable");
  });
});

describe("toolSchemasRow and liveToolsListRow", () => {
  const UPSTREAM_MCP_SAMPLE = `
const TOOLS: &[(&str, &str)] = &[
    ("devmap_status", "status"),
    ("devmap_search", "search"),
    ("devmap_trace", "trace"),
    ("devmap_preview", "preview"),
];
fn describe(cmd: &str) -> (&'static str, Value) {
    let (description, schema) = match cmd {
        "status" => ("status", json!({"type": "object", "properties": {}, "additionalProperties": false})),
        "search" => ("search", json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "maxLength": 4096},
                "budget": budget_prop(2000),
                "semantic": {"type": "boolean", "default": false}
            },
            "required": ["query"],
            "additionalProperties": false
        })),
        "trace" => ("trace", json!({
            "type": "object",
            "properties": {
                "from": {"type": "string", "maxLength": 4096},
                "to": {"type": "string", "maxLength": 4096},
                "budget": budget_prop(2000),
                "depth": depth_prop(3),
                "min_rung": rung_prop()
            },
            "required": ["from"],
            "additionalProperties": false
        })),
        "preview" => ("preview", json!({
            "type": "object",
            "properties": {
                "file": {"type": "string", "maxLength": 4096},
                "content": {"type": "string"},
                "budget": budget_prop(2000),
                "min_confidence": confidence_prop_defaulting(devmap_query::PREVIEW_CALLER_MIN_CONFIDENCE)
            },
            "required": ["file", "content"],
            "additionalProperties": false
        })),
        _ => unreachable!(),
    };
    (description, schema)
}
`;

  const UPSTREAM_PROTOCOL_SAMPLE = `
match cmd {
    IpcCommand::Status => {
        let status = store.status("daemon")?;
        Ok(json!({
            "generation_id": status.latest_generation,
            "pending_count": status.pending_count,
            "node_count": status.node_count,
            "edge_count": status.edge_count,
            "is_fresh": true,
            "source_freshness": status.source_freshness,
            "analyzer_freshness": status.analyzer_freshness,
            "degraded_reason": null,
            "head_sha": status.head_sha,
            "delta": null,
            "quarantined_count": 0,
            "coverage_gaps": null,
            "edge_resolution_source": null,
            "edge_confidence_mismatches": null,
            "resolution_rate": null,
        }))
    }
}
`;

  it("parses real devmap_parity.rs and codeintel/mod.rs cleanly", () => {
    const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
    const paritySrc = readFileSync(path.join(repoRoot, "src-tauri", "src", "mcp", "devmap_parity.rs"), "utf8");
    const codeintelSrc = readFileSync(path.join(repoRoot, "src-tauri", "src", "codeintel", "mod.rs"), "utf8");
    const tools = gitpulseToolSchemas(paritySrc);
    const statusFields = gitpulseStatusFields(codeintelSrc);
    expect(tools).not.toBeNull();
    expect(Object.keys(tools ?? {})).toHaveLength(12);
    expect(tools?.devmap_search?.properties).toContain("semantic");
    expect(tools?.devmap_impact?.properties).toContain("layers");
    expect(tools?.devmap_impact?.properties).not.toContain("min_confidence");
    expect(tools?.devmap_trace?.required).toEqual(["from"]);
    expect(tools?.devmap_preview?.constraints?.min_confidence?.default).toBe(0.5);
    expect(tools?.devmap_dead_symbols?.constraints?.budget?.max).toBe(100_000);
    expect(statusFields).not.toBeNull();
    expect(statusFields).toEqual(expect.arrayContaining([
      "generation_id",
      "pending_count",
      "node_count",
      "edge_count",
      "is_fresh",
      "source_freshness",
      "analyzer_freshness",
      "degraded_reason",
      "head_sha",
      "delta",
      "quarantined_count",
      "coverage_gaps",
      "edge_resolution_source",
      "edge_confidence_mismatches",
      "resolution_rate",
    ]));
  });

  it("catches property removal, extra property, required mismatch, bound/default drift, and missing status field as stale", () => {
    const upTools = upstreamToolSchemas(UPSTREAM_MCP_SAMPLE)!;
    const upStatus = upstreamStatusFields(UPSTREAM_PROTOCOL_SAMPLE)!;
    const matchingOurs = {
      tools: structuredClone(upTools),
      statusFields: [...upStatus, "available", "db_path", "reason"],
    };
    expect(toolSchemasRow(matchingOurs, { tools: upTools, statusFields: upStatus }).verdict).toBe("match");

    // 1. Property removal
    const removed = structuredClone(matchingOurs);
    removed.tools.devmap_search.properties = removed.tools.devmap_search.properties.filter((p) => p !== "semantic");
    const removedRow = toolSchemasRow(removed, { tools: upTools, statusFields: upStatus });
    expect(removedRow.verdict).toBe("stale");
    expect(removedRow.detail).toContain('devmap_search: missing property "semantic"');
    expect(summarize([removedRow]).ok).toBe(false);

    // 2. Extra property
    const extra = structuredClone(matchingOurs);
    extra.tools.devmap_trace.properties.push("min_confidence");
    const extraRow = toolSchemasRow(extra, { tools: upTools, statusFields: upStatus });
    expect(extraRow.verdict).toBe("stale");
    expect(extraRow.detail).toContain('devmap_trace: extra property "min_confidence"');

    // 3. Required mismatch
    const reqDrift = structuredClone(matchingOurs);
    reqDrift.tools.devmap_trace.required = ["from", "to"];
    const reqRow = toolSchemasRow(reqDrift, { tools: upTools, statusFields: upStatus });
    expect(reqRow.verdict).toBe("stale");
    expect(reqRow.detail).toContain("devmap_trace: required [from,to] != upstream [from]");

    // 4. Budget bound drift (200_000 vs 100_000)
    const boundDrift = structuredClone(matchingOurs);
    boundDrift.tools.devmap_search.constraints.budget.max = 200_000;
    const boundRow = toolSchemasRow(boundDrift, { tools: upTools, statusFields: upStatus });
    expect(boundRow.verdict).toBe("stale");
    expect(boundRow.detail).toContain("devmap_search.budget maximum 200000 != upstream 100000");

    // 5. Default drift (0 vs 0.5 on preview.min_confidence)
    const defDrift = structuredClone(matchingOurs);
    defDrift.tools.devmap_preview.constraints.min_confidence.default = 0;
    const defRow = toolSchemasRow(defDrift, { tools: upTools, statusFields: upStatus });
    expect(defRow.verdict).toBe("stale");
    expect(defRow.detail).toContain("devmap_preview.min_confidence default 0 != upstream 0.5");

    // 6. Missing status field
    const statusDrift = structuredClone(matchingOurs);
    statusDrift.statusFields = statusDrift.statusFields.filter((f) => f !== "resolution_rate");
    const statusRow = toolSchemasRow(statusDrift, { tools: upTools, statusFields: upStatus });
    expect(statusRow.verdict).toBe("stale");
    expect(statusRow.detail).toContain("resolution_rate");
  });

  it("reports unverifiable when vendored rev is missing or upstream git show fails", () => {
    const revNull = toolSchemasRowAt("/nowhere", null);
    expect(revNull.verdict).toBe("unverifiable");
    expect(summarize([revNull]).ok).toBe(false);

    const failRun = ((..._a: unknown[]) => ({ status: 128, stdout: "", stderr: "fatal: bad object" }) as never) as never;
    const failed = toolSchemasRowAt("/nowhere", "a".repeat(40), failRun);
    expect(failed.verdict).toBe("unverifiable");
    expect(failed.detail).toContain("bad object");
  });

  it("reports absent (never match) in liveToolsListRow when either binary is missing", async () => {
    const bothMissing = await liveToolsListRow(null, null, 2000);
    expect(bothMissing.verdict).toBe("absent");
    const devmapMissing = await liveToolsListRow("/does/not/exist/devmap", "/does/not/exist/waylode-mcp", 2000);
    expect(devmapMissing.verdict).toBe("absent");
  });

  it.skipIf(process.platform === "win32")(
    "compares live tools/list responses and catches drift or server failure",
    async () => {
      const makeFakeMcp = (name: string, tools: unknown[]) => {
        const dir = mkdtempSync(path.join(tmpdir(), `waylode-live-${name}-`));
        tempDirs.push(dir);
        const bin = path.join(dir, name);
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
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: 1, result: { protocolVersion: "2024-11-05", serverInfo: { name: "${name}", version: "1.0.0" } } }) + "\\n");
    } else if (req.id === 2) {
      process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: 2, result: { tools: ${JSON.stringify(tools)} } }) + "\\n");
    }
  }
});
`,
        );
        chmodSync(bin, 0o755);
        return bin;
      };

      const devmapTools = [
        {
          name: "devmap_search",
          inputSchema: {
            type: "object",
            properties: {
              query: { type: "string", maxLength: 4096 },
              budget: { type: "integer", minimum: 1, maximum: 100000, default: 2000 },
              semantic: { type: "boolean", default: false },
            },
            required: ["query"],
          },
        },
      ];
      const waylodeMatching = [
        {
          name: "devmap_search",
          inputSchema: {
            type: "object",
            properties: {
              repo_path: { type: "string" },
              query: { type: "string", maxLength: 4096 },
              budget: { type: "integer", minimum: 1, maximum: 100000, default: 2000 },
              semantic: { type: "boolean", default: false },
            },
            required: ["repo_path", "query"],
          },
        },
      ];
      const waylodeDrifted = [
        {
          name: "devmap_search",
          inputSchema: {
            type: "object",
            properties: {
              repo_path: { type: "string" },
              query: { type: "string", maxLength: 4096 },
              budget: { type: "integer", minimum: 1, maximum: 200000, default: 2000 },
            },
            required: ["repo_path", "query"],
          },
        },
      ];

      const devmapBin = makeFakeMcp("devmap", devmapTools);
      const waylodeOkBin = makeFakeMcp("waylode-mcp", waylodeMatching);
      const waylodeBadBin = makeFakeMcp("waylode-mcp-bad", waylodeDrifted);

      const okRow = await liveToolsListRow(devmapBin, waylodeOkBin, 5000);
      expect(okRow.verdict).toBe("match");
      expect(okRow.detail).toContain("1 shared devmap_* tools match");

      const staleRow = await liveToolsListRow(devmapBin, waylodeBadBin, 5000);
      expect(staleRow.verdict).toBe("stale");
      expect(staleRow.detail).toContain('devmap_search: missing property "semantic"');
      expect(staleRow.detail).toContain("devmap_search.budget: maximum 200000 != devmap 100000");
      expect(summarize([staleRow]).ok).toBe(false);

      // Broken server -> unverifiable (never match)
      const brokenDir = mkdtempSync(path.join(tmpdir(), "waylode-live-broken-"));
      tempDirs.push(brokenDir);
      const brokenBin = path.join(brokenDir, "broken");
      writeFileSync(brokenBin, "#!/bin/sh\necho boom >&2\nexit 1\n");
      chmodSync(brokenBin, 0o755);
      const unvRow = await liveToolsListRow(brokenBin, waylodeOkBin, 5000);
      expect(unvRow.verdict).toBe("unverifiable");
      expect(summarize([unvRow]).ok).toBe(false);

      // Direct compareLiveToolsList sanity
      expect(compareLiveToolsList({}, {})).toEqual(["waylode-mcp published no devmap_* tools"]);
    },
  );
});
