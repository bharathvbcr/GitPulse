import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { devmapReading, judge, rustConstant, schemasAt, summarize } from "./check-schema-parity.mjs";
import { readCliSchema } from "./check-vendor-schema.mjs";
import { wallClockBudget } from "../src/lib/testing/wallClock";

const C = "STACK_FORMAT_VERSION";
const LEASE_REGISTRY = {
  "devmap_store.current_schema_version": { group: "devmap_store", key: "current_schema_version", label: "devmap store", constant: "CURRENT_SCHEMA_VERSION", file: "devmap-store/src/schema.rs" },
  "dc_store.schema_version": { group: "dc_store", key: "schema_version", label: "dc-store", constant: "SCHEMA_VERSION", file: "dc-store/src/lib.rs" },
  "dc_store.workbench_schema": { group: "dc_store", key: "workbench_schema", label: "workbench", constant: "WORKBENCH_SCHEMA", file: "dc-store/src/workbench/mod.rs" },
  "devmap_formats.extraction_schema_version": { group: "devmap_formats", key: "extraction_schema_version", label: "devmap-extract", constant: "EXTRACTION_SCHEMA_VERSION", file: "devmap-extract/src/cache.rs" },
  "devmap_formats.stack_lease_format": { group: "devmap_formats", key: "stack_lease_format", label: "stack lease", constant: "STACK_FORMAT_VERSION", file: "devmap-query/src/stacked.rs" },
};
const owner = {
  "devmap_store.current_schema_version": 27,
  "dc_store.schema_version": 9,
  "dc_store.workbench_schema": 13,
  "devmap_formats.extraction_schema_version": 94,
  "devmap_formats.stack_lease_format": 2,
};

describe("lease rustConstant shapes", () => {
  it("reads u8/u32 pub const, refuses pub(crate), underscores, hex, expressions, missing", () => {
    expect(rustConstant(`pub const ${C}: u32 = 2;`, C)).toBe(2);
    expect(rustConstant(`pub const ${C}: u8 = 2;`, C)).toBe(2);
    expect(rustConstant(`pub(crate) const ${C}: u32 = 2;`, C)).toBeNull();
    expect(rustConstant(`pub const ${C}: u32 = 1_0;`, C)).toBeNull();
    expect(rustConstant(`pub const ${C}: u32 = 0x2;`, C)).toBeNull();
    expect(rustConstant(`pub const ${C}: u32 = 1 + 1;`, C)).toBeNull();
    expect(rustConstant(`pub const ${C}: u32 = 2 + 0;`, C)).toBeNull();
    expect(rustConstant(`pub const ${C}: u32 = 2u32;`, C)).toBeNull();
    expect(rustConstant(`pub const ${C}: u32 = -2;`, C)).toBeNull();
    expect(rustConstant(`pub const OTHER: u32 = 2;`, C)).toBeNull();
    expect(rustConstant(``, C)).toBeNull();
  });
  it("two cfg-gated definitions differing -> null; equal -> value", () => {
    expect(rustConstant(`#[cfg(a)]\npub const ${C}: u32 = 1;\n#[cfg(not(a))]\npub const ${C}: u32 = 2;`, C)).toBeNull();
  });
  it("a cfg(test) copy differing from the real constant is ignored: the shipped value wins", () => {
    const t = `pub const ${C}: u32 = 2;\n#[cfg(test)]\nmod t {\n pub const ${C}: u32 = 1;\n}`;
    expect(rustConstant(t, C)).toBe(2);
  });
  it("lease row at a pin predating stacked.rs: key left out, judged unverifiable not match/crash", () => {
    const run = ((_c: string, a: readonly string[]) => a[0] === "cat-file" ? { status: 0, stdout: "" } : { status: 128, stdout: "" }) as never;
    const got = schemasAt("/x", "a".repeat(40), run, LEASE_REGISTRY);
    expect(got["devmap_formats.stack_lease_format"]).toBeUndefined();
    expect(judge(owner, { reader: "r", keys: Object.keys(LEASE_REGISTRY), schemas: got }, LEASE_REGISTRY).verdict).toBe("unverifiable");
  });
  it("git show spawn error for lease file throws (reported as row error), not a match", () => {
    const run = ((_c: string, a: readonly string[]) => a[0] === "cat-file" ? { status: 0, stdout: "" } : { error: new Error("boom") }) as never;
    expect(() => schemasAt("/x", "a".repeat(40), run, LEASE_REGISTRY)).toThrow();
  });
});

describe("lease judging", () => {
  const keys = ["devmap_store.current_schema_version", "devmap_formats.extraction_schema_version", "devmap_formats.stack_lease_format"] as const;
  const base = { "devmap_store.current_schema_version": 27, "devmap_formats.extraction_schema_version": 94 };
  it("reader N, writer N+1 stale; equal match; reader ahead is stale too", () => {
    expect(judge(owner, { reader: "r", keys: [...keys], schemas: { ...base, "devmap_formats.stack_lease_format": 1 } }, LEASE_REGISTRY).verdict).toBe("stale");
    expect(judge(owner, { reader: "r", keys: [...keys], schemas: { ...base, "devmap_formats.stack_lease_format": 2 } }, LEASE_REGISTRY).verdict).toBe("match");
    expect(judge(owner, { reader: "r", keys: [...keys], schemas: { ...base, "devmap_formats.stack_lease_format": 3 } }, LEASE_REGISTRY).verdict).toBe("stale");
  });
  it("lease unreported -> unverifiable; any unverifiable fails overall", () => {
    expect(judge(owner, { reader: "r", keys: [...keys], schemas: base }, LEASE_REGISTRY).verdict).toBe("unverifiable");
    expect(summarize([{ verdict: "match" }, { verdict: "unverifiable" }] as never).ok).toBe(false);
  });
  it("devmapReading lists lease and a null lease is not a match", () => {
    const r = devmapReading({ available: true, expected: 27, extract: 94, lease: null, versionLine: "x", source: "version" } as never, LEASE_REGISTRY);
    expect(r.keys).toContain("devmap_formats.stack_lease_format");
    expect(judge(owner, r, LEASE_REGISTRY).verdict).toBe("unverifiable");
  });
});

describe.skipIf(process.platform === "win32")("readCliSchema lease parsing", () => {
  const dirs: string[] = [];
  afterEach(async () => { await Promise.all(dirs.splice(0).map((d) => rm(d, { recursive: true, force: true }))); });
  async function bin(body: string, doctor = true) {
    const dir = await mkdtemp(path.join(tmpdir(), "adv-lease-"));
    dirs.push(dir);
    const b = path.join(dir, "devmap");
    await writeFile(b, `#!/bin/sh
if [ "$1" = "doctor" ]; then ${doctor ? `echo '{"expected_schema_version":27}'; exit 0` : "exit 1"}; fi
if [ "$1" = "status" ]; then echo '{}'; exit 0; fi
if [ "$1" = "--version" ]; then ${body}; fi
`);
    await chmod(b, 0o755);
    return b;
  }
  for (const doctor of [true, false]) {
    const tag = doctor ? "doctor" : "version";
    it(`[${tag}] absent -> null`, async () => {
      expect((readCliSchema(await bin(`echo "devmap 0.2.5 (store schema 27)"`, doctor)) as any).lease).toBeNull();
    });
    it(`[${tag}] '-1' -> null`, async () => {
      expect((readCliSchema(await bin(`echo "devmap 0.2.5 (store schema 27, stack lease format -1)"`, doctor)) as any).lease).toBeNull();
    });
    it(`[${tag}] huge value never judged as a match`, async () => {
      const c = readCliSchema(await bin(`echo "devmap 0.2.5 (store schema 27, stack lease format 99999999999999999999)"`, doctor)) as any;
      expect(judge(owner, devmapReading({ ...c, extract: 94 })).verdict).not.toBe("match");
    });
    it(`[${tag}] CRLF / uppercase / extra spaces`, async () => {
      expect((readCliSchema(await bin(`printf 'devmap (store schema 27, stack lease format 2)\\r\\n'`, doctor)) as any).lease).toBe(2);
      expect((readCliSchema(await bin(`echo "devmap (store schema 27, STACK LEASE FORMAT 2)"`, doctor)) as any).lease).toBe(2);
      expect((readCliSchema(await bin(`echo "devmap (store schema 27, stack lease format  2)"`, doctor)) as any).lease).toBeNull();
    });
    it(`[${tag}] stderr-only -> null`, async () => {
      expect((readCliSchema(await bin(`echo "stack lease format 2" >&2`, doctor)) as any).lease ?? null).toBeNull();
    });
  }
  it("[doctor] nonzero exit with valid-looking line -> null", async () => {
    expect((readCliSchema(await bin(`echo "stack lease format 2"; exit 3`)) as any).lease).toBeNull();
  });
  it("[version] nonzero exit -> unavailable, no lease", async () => {
    const c = readCliSchema(await bin(`echo "store schema 27 stack lease format 2"; exit 3`, false)) as any;
    expect(c.available).toBe(false);
  });
  it("missing bin -> unavailable, no throw", () => {
    expect((readCliSchema("/nonexistent/devmap") as any).available).toBe(false);
  });
  it("non-executable bin -> unavailable, no throw", async () => {
    const dir = await mkdtemp(path.join(tmpdir(), "adv-lease-"));
    dirs.push(dir);
    const b = path.join(dir, "devmap");
    await writeFile(b, "#!/bin/sh\necho hi\n");
    await chmod(b, 0o644);
    expect((readCliSchema(b) as any).available).toBe(false);
  });
  it("hang in --version is cut off", async () => {
    const b = await bin(`sleep 60`);
    const t = Date.now();
    expect((readCliSchema(b) as any).lease).toBeNull();
    expect(Date.now() - t).toBeLessThan(wallClockBudget(25_000));
  }, 40_000);
});

describe("rustConstant ignores string literals and cfg(test) items", () => {
  it("ignores comment / doc / block / string-literal lookalikes", () => {
    expect(rustConstant(`// pub const ${C}: u32 = 2;\n`, C)).toBeNull();
    expect(rustConstant(`/// pub const ${C}: u32 = 2;\n`, C)).toBeNull();
    expect(rustConstant(`/* pub const ${C}: u32 = 2; */`, C)).toBeNull();
    expect(rustConstant(`const S: &str = "pub const ${C}: u32 = 2;";`, C)).toBeNull();
    expect(rustConstant(`const S: &str = r#"pub const ${C}: u32 = 2;"#;`, C)).toBeNull();
  });
  it("a cfg(test)-only definition is not read as the real constant", () => {
    expect(rustConstant(`#[cfg(test)]\nmod t {\n pub const ${C}: u32 = 1;\n}`, C)).toBeNull();
    expect(rustConstant(`#[cfg(test)]\npub const ${C}: u32 = 1;\n`, C)).toBeNull();
  });
  it("a real constant beside a differing cfg(test) copy reads as the real one, not null", () => {
    expect(rustConstant(`#[cfg(test)]\nmod t {\n pub const ${C}: u32 = 1;\n fn f() { if true { } }\n}\npub const ${C}: u32 = 2;`, C)).toBe(2);
  });
  it("still reads the string-form constant devmap-extract declares", () => {
    expect(rustConstant('pub const EXTRACTION_SCHEMA_VERSION: &str = "94";', "EXTRACTION_SCHEMA_VERSION")).toBe(94);
  });
});

describe.skipIf(process.platform === "win32")("readCliSchema token boundaries", () => {
  const dirs: string[] = [];
  afterEach(async () => { await Promise.all(dirs.splice(0).map((d) => rm(d, { recursive: true, force: true }))); });
  async function bin(body: string, doctor = true) {
    const dir = await mkdtemp(path.join(tmpdir(), "adv-lease-"));
    dirs.push(dir);
    const b = path.join(dir, "devmap");
    await writeFile(b, `#!/bin/sh
if [ "$1" = "doctor" ]; then ${doctor ? `echo '{"expected_schema_version":27}'; exit 0` : "exit 1"}; fi
if [ "$1" = "status" ]; then echo '{}'; exit 0; fi
if [ "$1" = "--version" ]; then ${body}; fi
`);
    await chmod(b, 0o755);
    return b;
  }
  const field = async (line: string, doctor: boolean, key: "lease" | "extract") =>
    (readCliSchema(await bin(`echo "${line}"`, doctor)) as any)[key];
  for (const doctor of [true, false]) {
    const tag = doctor ? "doctor" : "version";
    it(`[${tag}] 'format 2a' is not read as 2`, async () => {
      expect(await field("devmap 0.2.5 (store schema 27, stack lease format 2a)", doctor, "lease")).toBeNull();
    });
    it(`[${tag}] two conflicting occurrences are unverifiable, equal ones read`, async () => {
      expect(await field("devmap (store schema 27, stack lease format 2) stack lease format 1", doctor, "lease")).toBeNull();
      expect(await field("devmap (store schema 27, stack lease format 2) stack lease format 2", doctor, "lease")).toBe(2);
    });
    it(`[${tag}] phrase inside a path/build string is not read`, async () => {
      expect(await field("devmap 0.2.5 (store schema 27, build /home/stack lease format 2/x)", doctor, "lease")).toBeNull();
    });
    it(`[${tag}] extract schema has the same boundaries`, async () => {
      expect(await field("devmap (store schema 27, extract schema 94a)", doctor, "extract")).toBeNull();
      expect(await field("devmap (store schema 27, extract schema 94) extract schema 93", doctor, "extract")).toBeNull();
      expect(await field("devmap (store schema 27, build /x/extract schema 94/y)", doctor, "extract")).toBeNull();
      expect(await field("devmap (store schema 27, extract schema 94, build z)", doctor, "extract")).toBe(94);
    });
  }
});
