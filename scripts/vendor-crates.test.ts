import { cpSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { pathToFileURL } from "node:url";
import { expect, it, vi } from "vitest";
import { wallClockBudget } from "../src/lib/testing/wallClock";

type Invocation = { status: number; stdout: string; stderr: string };
type VendorCli = { main: (argv: string[]) => number };

/**
 * The fixture's own copy of the script. Each fixture root is a distinct path,
 * so each import is a fresh module whose `REPO` is that root.
 *
 * Most of these tests drive `main` in this process rather than through
 * `node vendor-crates.mjs`: a test makes up to 40 invocations, and a node start
 * plus its git children per call is what ran past vitest's timeouts on a loaded
 * host. The command-line entry point keeps one spawned test of its own.
 */
async function loadCli(root: string): Promise<VendorCli> {
  const href = pathToFileURL(path.join(root, "scripts/vendor-crates.mjs")).href;
  return (await import(/* @vite-ignore */ href)) as VendorCli;
}

/** Runs `main` with the environment a command line would have had, console captured. */
function invoke(cli: VendorCli, args: string[], env: Record<string, string>): Invocation {
  const stdout: string[] = [];
  const stderr: string[] = [];
  const log = vi.spyOn(console, "log").mockImplementation((...parts: unknown[]) => { stdout.push(`${parts.join(" ")}\n`); });
  const error = vi.spyOn(console, "error").mockImplementation((...parts: unknown[]) => { stderr.push(`${parts.join(" ")}\n`); });
  const saved = new Map(Object.keys(env).map(key => [key, process.env[key]]));
  Object.assign(process.env, env);
  try {
    const status = cli.main(args);
    return { status, stdout: stdout.join(""), stderr: stderr.join("") };
  } finally {
    for (const [key, value] of saved) {
      if (value === undefined) delete process.env[key];
      else process.env[key] = value;
    }
    log.mockRestore();
    error.mockRestore();
  }
}

async function fixture() {
  const root = realpathSync(mkdtempSync(path.join(tmpdir(), "gitpulse-vendor-regression-")));
  const upstream = path.join(root, "upstream");
  for (const dir of ["scripts", "src-tauri/vendored", "upstream/rust/dc-redact/src"]) mkdirSync(path.join(root, dir), { recursive: true });
  for (const file of ["vendor-crates.mjs", "usage.mjs", "columns.mjs"]) cpSync(new URL(file, import.meta.url), path.join(root, "scripts", file));
  writeFileSync(path.join(upstream, "rust/Cargo.toml"), '[workspace]\n[workspace.package]\nversion = "1.0.0"\n');
  writeFileSync(path.join(upstream, "rust/dc-redact/Cargo.toml"), '[package]\nname = "dc-redact"\nversion.workspace = true\n');
  writeFileSync(path.join(upstream, "rust/dc-redact/src/lib.rs"), "pub const VALUE: u8 = 7;\n");
  const manifest = path.join(root, "src-tauri/vendored/VENDOR.json");
  writeFileSync(manifest, '{"crates":[]}');
  const cli = await loadCli(root);
  const env = { GITPULSE_ALLOW_DRIFT: "0", GITPULSE_DEVCOUNCIL_ROOT: upstream, GITPULSE_MARKDEV_ROOT: "/missing", GITPULSE_MANVI_ROOT: "/missing" };
  const runWith = (over: Record<string, string>, ...args: string[]) => invoke(cli, [...args, "--json"], { ...env, ...over });
  const run = (...args: string[]) => runWith({}, ...args);
  const initial = run("--crate=dc-redact");
  expect(initial.status, initial.stderr).toBe(0);
  return { root, upstream, manifest, env, run, runWith, cleanup: () => rmSync(root, { recursive: true, force: true }) };
}

it("detects upstream deletions and inherited manifest changes", async () => {
  const f = await fixture();
  try {
    rmSync(path.join(f.upstream, "rust/dc-redact/src/lib.rs"));
    writeFileSync(path.join(f.upstream, "rust/Cargo.toml"), '[workspace]\n[workspace.package]\nversion = "2.0.0"\n');
    const result = f.run("--check");
    expect(result.status, result.stderr).toBe(1);
    const report = JSON.parse(result.stdout);
    expect(report.crates[0].upstream).toBe("drifted");
    expect(report.crates[0].drifted).toEqual(expect.arrayContaining(["Cargo.toml", "src/lib.rs"]));
    expect(report.crates[0].edited).toEqual([]);
  } finally { f.cleanup(); }
});

// The one test that starts the script as a process: the exit code and stdout a
// caller of `node scripts/vendor-crates.mjs` sees are what `main` returns.
it("exits with the status main returns when started as a command", async () => {
  const f = await fixture();
  try {
    rmSync(path.join(f.upstream, "rust/dc-redact/src/lib.rs"));
    const inProcess = f.run("--check");
    const spawned = spawnSync(process.execPath, [path.join(f.root, "scripts/vendor-crates.mjs"), "--check", "--json"], {
      encoding: "utf8", timeout: 30_000, env: { ...process.env, ...f.env },
    });
    expect(spawned.status, spawned.stderr).toBe(1);
    expect(spawned.status).toBe(inProcess.status);
    expect(JSON.parse(spawned.stdout)).toEqual(JSON.parse(inProcess.stdout));
  } finally { f.cleanup(); }
}, 30_000);

// A git that never answers (an index lock, a network home, a hung fsmonitor)
// must fail the run, naming the command, rather than hang the process. Run as
// a child with its own bound so that a script with no bound fails this test
// instead of hanging the worker: a synchronous call cannot be interrupted by
// the test timeout.
it.runIf(process.platform !== "win32")("reports a git that never answers as an error naming the command", async () => {
  const f = await fixture();
  try {
    const bin = path.join(f.root, "fakebin");
    mkdirSync(bin);
    writeFileSync(path.join(bin, "git"), "#!/bin/sh\nexec sleep 3600\n", { mode: 0o755 });
    const started = Date.now();
    const spawned = spawnSync(process.execPath, [path.join(f.root, "scripts/vendor-crates.mjs"), "--crate=dc-redact", "--json"], {
      encoding: "utf8", timeout: 20_000,
      env: { ...process.env, ...f.env, PATH: `${bin}${path.delimiter}${process.env.PATH}`, GITPULSE_VENDOR_GIT_TIMEOUT_MS: "300" },
    });
    expect(spawned.error, "the script outlived its own bound").toBeUndefined();
    expect(spawned.status, spawned.stderr).toBe(2);
    expect(spawned.stderr).toContain("`git -C");
    expect(spawned.stderr).toContain("did not finish within 300 ms");
    expect(Date.now() - started).toBeLessThan(wallClockBudget(15_000));
  } finally { f.cleanup(); }
}, 30_000);

// The bound's own setting is validated, not guessed at: a typo that fell back to
// the default (or, as a huge number, removed the bound) would look like a
// working setting.
it.each(["abc", "300ms", "0", "-5", "1.5", "0x12c", "1e3", "99999999999999", "600001", ""])(
  "refuses GITPULSE_VENDOR_GIT_TIMEOUT_MS=%j, naming the variable",
  async (value) => {
    const f = await fixture();
    try {
      const result = f.runWith({ GITPULSE_VENDOR_GIT_TIMEOUT_MS: value }, "--check", "--allow-drift");
      expect(result.status, result.stdout).toBe(2);
      expect(result.stderr).toContain("FAIL: GITPULSE_VENDOR_GIT_TIMEOUT_MS=");
    } finally { f.cleanup(); }
  },
);

// (Not "1": a real git does not answer in 1 ms, and that is accepted as a bound.)
it.each(["5000", "30000", "600000"])("accepts GITPULSE_VENDOR_GIT_TIMEOUT_MS=%s", async (value) => {
  const f = await fixture();
  try {
    const result = f.runWith({ GITPULSE_VENDOR_GIT_TIMEOUT_MS: value }, "--check", "--allow-drift");
    expect(result.status, result.stderr).toBe(0);
  } finally { f.cleanup(); }
});

it.each(["edited", "missing", "extra"])("checks locally maintained framework snapshots for %s files", async (mode) => {
  const f = await fixture();
  try {
    const dir = path.join(f.root, "src-tauri/framework/gtk-consumer");
    mkdirSync(dir, { recursive: true });
    const original = "pub const VERSION: u8 = 1;\n";
    writeFileSync(path.join(dir, "lib.rs"), original);
    writeFileSync(path.join(f.root, "src-tauri/framework/PATCHES.json"), JSON.stringify({ crates: [{
      name: "gtk-consumer", origin: { repo: "https://example.com/upstream", commit: "pinned" },
      files: { "lib.rs": createHash("sha256").update(original).digest("hex") },
    }] }));
    expect(f.run("--check", "--allow-drift").status).toBe(0);
    if (mode === "edited") writeFileSync(path.join(dir, "lib.rs"), "changed\n");
    if (mode === "missing") rmSync(path.join(dir, "lib.rs"));
    if (mode === "extra") writeFileSync(path.join(dir, "extra.rs"), "unrecorded\n");
    const result = f.run("--check", "--allow-drift");
    expect(result.status, result.stderr).toBe(1);
    expect(JSON.parse(result.stdout).crates).toContainEqual(expect.objectContaining({
      name: "gtk-consumer", upstream: "unavailable", edited: expect.arrayContaining([expect.stringMatching(/\.rs/)]),
    }));
  } finally { f.cleanup(); }
});

it("refuses a missing framework tree required by the application manifest", async () => {
  const f = await fixture();
  try {
    writeFileSync(path.join(f.root, "src-tauri/Cargo.toml"), '[dependencies]\ntauri = { path = "framework/tauri" }\n');
    const result = f.run("--check", "--allow-drift");
    expect(result.status).toBe(2);
    expect(result.stderr).toContain("PATCHES.json");
  } finally { f.cleanup(); }
});

it.each(["--crate=dc-redact", "full"])("preserves every old byte when %s preparation fails", async (mode) => {
  const f = await fixture();
  try {
    const oldManifest = readFileSync(f.manifest, "utf8");
    const library = path.join(f.root, "src-tauri/vendored/dc-redact/src/lib.rs");
    const oldLibrary = readFileSync(library, "utf8");
    writeFileSync(path.join(f.upstream, "rust/dc-redact/src/lib.rs"), "changed bytes\n");
    if (mode !== "full") writeFileSync(path.join(f.upstream, "rust/dc-redact/Cargo.toml"), '[package]\nname = "dc-redact"\nmissing.workspace = true\n');
    const result = mode === "full" ? f.run() : f.run(mode);
    expect(result.status).toBe(2);
    expect(readFileSync(f.manifest, "utf8")).toBe(oldManifest);
    expect(readFileSync(library, "utf8")).toBe(oldLibrary);
  } finally { f.cleanup(); }
});

it("refuses a concurrent refresh and leaves the old snapshot intact", async () => {
  const f = await fixture();
  try {
    const oldManifest = readFileSync(f.manifest, "utf8");
    mkdirSync(path.join(f.root, "src-tauri/.vendor-lock"));
    const result = f.run("--crate=dc-redact");
    expect(result.status).toBe(2);
    expect(result.stderr).toContain("vendor-lock");
    expect(readFileSync(f.manifest, "utf8")).toBe(oldManifest);
  } finally { f.cleanup(); }
});

it.runIf(process.platform !== "win32")("rejects source symlinks instead of copying content outside the module", async () => {
  const f = await fixture();
  try {
    writeFileSync(path.join(f.root, "outside.rs"), "external bytes");
    symlinkSync(path.join(f.root, "outside.rs"), path.join(f.upstream, "rust/dc-redact/src/escape.rs"));
    const before = readFileSync(f.manifest, "utf8");
    const result = f.run("--crate=dc-redact");
    expect(result.status).toBe(2);
    expect(result.stderr).toMatch(/symlink|symbolic/i);
    expect(readFileSync(f.manifest, "utf8")).toBe(before);
  } finally { f.cleanup(); }
});

it("keeps repeated source, manifest, and deletion updates coherent", async () => {
  const f = await fixture();
  try {
    for (let generation = 0; generation < 12; generation++) {
      const source = path.join(f.upstream, "rust/dc-redact");
      const optional = path.join(source, "build.rs");
      if (generation % 2 === 0) writeFileSync(optional, `fn main() { println!("generation ${generation}"); }`);
      else rmSync(optional);
      writeFileSync(path.join(source, "src/lib.rs"), `pub const GENERATION: usize = ${generation};\n`);
      writeFileSync(path.join(f.upstream, "rust/Cargo.toml"), `[workspace]\n[workspace.package]\nversion = "1.0.${generation}"\n`);
      expect(f.run("--check").status).toBe(1);
      const update = f.run("--crate=dc-redact");
      expect(update.status, update.stderr).toBe(0);
      const check = f.run("--check");
      expect(check.status, check.stderr).toBe(0);
      expect(JSON.parse(check.stdout).crates[0]).toMatchObject({ edited: [], upstream: "matches", drifted: [] });
    }
    const before = readFileSync(f.manifest, "utf8");
    expect(f.run("--crate=dc-redact").status).toBe(0);
    expect(readFileSync(f.manifest, "utf8")).toBe(before);
  } finally { f.cleanup(); }
}, 30_000);

it("excludes local state and upstream tests from both snapshot and comparison", async () => {
  const f = await fixture();
  try {
    const source = path.join(f.upstream, "rust/dc-redact");
    mkdirSync(path.join(source, "src/.devcouncil"));
    mkdirSync(path.join(source, "tests"));
    writeFileSync(path.join(source, "src/.devcouncil/session"), "local state");
    writeFileSync(path.join(source, "tests/upstream.rs"), "test-only");
    expect(f.run("--check").status).toBe(0);
    expect(f.run("--crate=dc-redact").status).toBe(0);
    expect(readFileSync(f.manifest, "utf8")).not.toContain("session");
    expect(readFileSync(f.manifest, "utf8")).not.toContain("upstream.rs");
  } finally { f.cleanup(); }
});

it("updates one crate without reading or rewriting unrelated upstreams", async () => {
  const root = realpathSync(mkdtempSync(path.join(tmpdir(), "gitpulse-vendor-scope-")));
  try {
    for (const dir of ["scripts", "src-tauri/vendored/untouched", "upstream/rust/dc-redact/src"]) mkdirSync(path.join(root, dir), { recursive: true });
    for (const file of ["vendor-crates.mjs", "usage.mjs", "columns.mjs"]) cpSync(new URL(file, import.meta.url), path.join(root, "scripts", file));
    writeFileSync(path.join(root, "upstream/rust/Cargo.toml"), "[workspace]\n[workspace.package]\nversion = \"1.0.0\"\n");
    writeFileSync(path.join(root, "upstream/rust/dc-redact/Cargo.toml"), "[package]\nname = \"dc-redact\"\nversion.workspace = true\n");
    writeFileSync(path.join(root, "upstream/rust/dc-redact/src/lib.rs"), "pub const VALUE: u8 = 7;\n");
    const untouched = { name: "untouched", origin: { commit: "preserved" }, files: { "lib.rs": "preserved" } };
    writeFileSync(path.join(root, "src-tauri/vendored/untouched/lib.rs"), "original bytes");
    const manifestPath = path.join(root, "src-tauri/vendored/VENDOR.json");
    writeFileSync(manifestPath, JSON.stringify({ crates: [untouched] }));
    const cli = await loadCli(root);
    const run = (crate: string) => invoke(cli, [`--crate=${crate}`, "--json"], {
      GITPULSE_DEVCOUNCIL_ROOT: path.join(root, "upstream"), GITPULSE_MARKDEV_ROOT: "/missing",
    });
    const result = run("dc-redact");
    expect(result.status, result.stderr).toBe(0);
    expect(readFileSync(path.join(root, "src-tauri/vendored/untouched/lib.rs"), "utf8")).toBe("original bytes");
    const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
    expect(manifest.crates.find((c: {name: string}) => c.name === "untouched")).toEqual(untouched);
    expect(readFileSync(path.join(root, "src-tauri/vendored/dc-redact/src/lib.rs"), "utf8")).toContain("VALUE: u8 = 7");
    const before = readFileSync(manifestPath, "utf8");
    expect(run("../escape").status).toBe(2);
    expect(readFileSync(manifestPath, "utf8")).toBe(before);
  } finally { rmSync(root, { recursive: true, force: true }); }
});

it("says so when a crate was vendored from an uncommitted tree", async () => {
  // `commit` on its own is a claim that the vendored bytes can be recovered by
  // checking that commit out. Vendoring from a dirty tree makes that false, and
  // it is the normal case rather than an exotic one: a crate is vendored right
  // after it is changed and before the change is committed. Without the flag a
  // later `--check` reports drift against the recorded commit that nobody can
  // explain — or an operator checks it out and does not find the code.
  const f = await fixture();
  try {
    const git = (...args: string[]) =>
      spawnSync("git", args, {
        cwd: f.upstream,
        encoding: "utf8",
        env: {
          ...process.env,
          GIT_AUTHOR_NAME: "Ada",
          GIT_AUTHOR_EMAIL: "ada@example.com",
          GIT_COMMITTER_NAME: "Ada",
          GIT_COMMITTER_EMAIL: "ada@example.com",
        },
      });
    git("init", "-q", "--initial-branch=main");
    git("add", "-A");
    expect(git("commit", "-q", "-m", "upstream", "--no-gpg-sign").status).toBe(0);

    // Committed: the commit really does contain these bytes, so no flag.
    expect(f.run("--crate=dc-redact").status).toBe(0);
    const clean = JSON.parse(readFileSync(f.manifest, "utf8"));
    expect(clean.crates[0].origin.commit_is_not_the_source).toBeUndefined();

    // A dirty file somewhere else upstream says nothing about this crate.
    writeFileSync(path.join(f.upstream, "rust/Cargo.lock"), "unrelated\n");
    expect(f.run("--crate=dc-redact").status).toBe(0);
    expect(
      JSON.parse(readFileSync(f.manifest, "utf8")).crates[0].origin.commit_is_not_the_source,
    ).toBeUndefined();

    // The crate's own subtree is dirty: the recorded commit is no longer where
    // these bytes came from, and the entry has to say it.
    writeFileSync(path.join(f.upstream, "rust/dc-redact/src/lib.rs"), "pub const VALUE: u8 = 9;\n");
    expect(f.run("--crate=dc-redact").status).toBe(0);
    const dirty = JSON.parse(readFileSync(f.manifest, "utf8"));
    expect(dirty.crates[0].origin.commit_is_not_the_source).toBe(true);
    expect(dirty.crates[0].origin.commit).toMatch(/^[0-9a-f]{40}$/);

    // And the check surfaces it: a flag nothing reports is no better than none.
    const checked = f.run("--check");
    const entry = JSON.parse(checked.stdout).crates.find(
      (c: { name: string }) => c.name === "dc-redact",
    );
    expect(entry.reason).toMatch(/uncommitted tree/);
  } finally {
    f.cleanup();
  }
});

/**
 * The shared contracts used to be checked only against their own vendored
 * CHECKSUMS. A copy that is internally consistent but behind DevCouncil passes
 * that check, and on 2026-10-08 GitPulse's did: DevCouncil had changed README.md
 * and CHECKSUMS hours earlier and every consumer still reported "ok". These
 * hold the copy to upstream through the same check the crates use.
 */
async function withContracts() {
  const f = await fixture();
  const upstreamContracts = path.join(f.upstream, "backend/contracts");
  mkdirSync(path.join(upstreamContracts, "tools"), { recursive: true });
  writeFileSync(path.join(upstreamContracts, "verdict.schema.json"), "{\"v\":1}\n");
  writeFileSync(path.join(upstreamContracts, "CHECKSUMS"), "recorded\n");
  writeFileSync(path.join(upstreamContracts, "tools/generate.py"), "machinery\n");
  writeFileSync(path.join(upstreamContracts, ".DS_Store"), "noise\n");
  const contracts = path.join(f.root, "contracts");
  const contractsOf = (stdout: string) =>
    JSON.parse(stdout).crates.find((c: { name: string }) => c.name === "contracts");
  return { ...f, upstreamContracts, contracts, contractsOf };
}

it("vendors the shared contracts, but not their machinery, and checks them clean", async () => {
  const f = await withContracts();
  try {
    const vendored = f.run("--contracts");
    expect(vendored.status, vendored.stderr).toBe(0);
    expect(readFileSync(path.join(f.contracts, "verdict.schema.json"), "utf8")).toBe("{\"v\":1}\n");
    expect(readFileSync(path.join(f.contracts, "CHECKSUMS"), "utf8")).toBe("recorded\n");
    const recorded = JSON.parse(readFileSync(f.manifest, "utf8"));
    expect(Object.keys(recorded.contracts.files).sort()).toEqual(["CHECKSUMS", "verdict.schema.json"]);
    expect(recorded.contracts.origin).toMatchObject({ repo: "devcouncil", path: "backend/contracts" });
    expect(recorded.crates.map((c: { name: string }) => c.name)).toEqual(["dc-redact"]);
    const check = f.run("--check");
    expect(check.status, check.stderr).toBe(0);
    expect(f.contractsOf(check.stdout)).toMatchObject({ edited: [], upstream: "matches", drifted: [] });
  } finally { f.cleanup(); }
});

it("reports a vendored contract copy that is consistent with itself but behind upstream", async () => {
  const f = await withContracts();
  try {
    expect(f.run("--contracts").status).toBe(0);
    writeFileSync(path.join(f.upstreamContracts, "verdict.schema.json"), "{\"v\":2}\n");
    writeFileSync(path.join(f.upstreamContracts, "event.schema.json"), "{}\n");
    const check = f.run("--check");
    expect(check.status, check.stderr).toBe(1);
    expect(f.contractsOf(check.stdout)).toMatchObject({
      edited: [],
      upstream: "drifted",
      drifted: ["event.schema.json", "verdict.schema.json"],
    });
    expect(f.run("--contracts").status).toBe(0);
    expect(f.run("--check").status).toBe(0);
    expect(readFileSync(path.join(f.contracts, "event.schema.json"), "utf8")).toBe("{}\n");
  } finally { f.cleanup(); }
});

it.each(["edited", "missing", "extra"])("reports a contract %s here rather than upstream", async (mode) => {
  const f = await withContracts();
  try {
    expect(f.run("--contracts").status).toBe(0);
    if (mode === "edited") writeFileSync(path.join(f.contracts, "verdict.schema.json"), "patched here\n");
    if (mode === "missing") rmSync(path.join(f.contracts, "CHECKSUMS"));
    if (mode === "extra") writeFileSync(path.join(f.contracts, "lease.schema.md"), "unrecorded\n");
    const check = f.run("--check");
    expect(check.status, check.stderr).toBe(1);
    const entry = f.contractsOf(check.stdout);
    expect(entry.edited.length).toBe(1);
    expect(entry.upstream).toBe("matches");
  } finally { f.cleanup(); }
});

it("keeps a contract Manvi owns through a refresh and does not call it a local edit", async () => {
  const f = await withContracts();
  try {
    expect(f.run("--contracts").status).toBe(0);
    writeFileSync(path.join(f.contracts, "serve.ops.schema.json"), "{}\n");
    const check = f.run("--check");
    expect(check.status, check.stderr).toBe(0);
    expect(f.contractsOf(check.stdout)).toMatchObject({ edited: [], upstream: "matches" });
    expect(f.run("--contracts").status).toBe(0);
    expect(readFileSync(path.join(f.contracts, "serve.ops.schema.json"), "utf8")).toBe("{}\n");
  } finally { f.cleanup(); }
});

it("never reports contracts as matching when DevCouncil is not there to compare", async () => {
  const f = await withContracts();
  try {
    expect(f.run("--contracts").status).toBe(0);
    const check = f.runWith({ GITPULSE_DEVCOUNCIL_ROOT: "/missing" }, "--check");
    const report = JSON.parse(check.stdout);
    expect(f.contractsOf(check.stdout)).toMatchObject({ upstream: "unavailable", edited: [] });
    expect(report.comparable).toBe(false);
  } finally { f.cleanup(); }
});

it("treats a contracts directory the manifest never recorded as a local edit", async () => {
  const f = await withContracts();
  try {
    mkdirSync(f.contracts, { recursive: true });
    writeFileSync(path.join(f.contracts, "verdict.schema.json"), "{\"v\":1}\n");
    const check = f.run("--check");
    expect(check.status, check.stderr).toBe(1);
    expect(f.contractsOf(check.stdout).edited[0]).toMatch(/not recorded/);
  } finally { f.cleanup(); }
});

it("keeps the recorded contracts through a scoped crate refresh", async () => {
  const f = await withContracts();
  try {
    expect(f.run("--contracts").status).toBe(0);
    const before = JSON.parse(readFileSync(f.manifest, "utf8")).contracts;
    writeFileSync(path.join(f.upstream, "rust/dc-redact/src/lib.rs"), "pub const VALUE: u8 = 8;\n");
    expect(f.run("--crate=dc-redact").status).toBe(0);
    expect(JSON.parse(readFileSync(f.manifest, "utf8")).contracts).toEqual(before);
  } finally { f.cleanup(); }
});

it("vendors both DevCouncil and Manvi contracts, generates MANIFEST.json and CHECKSUMS, and detects Manvi drift", async () => {
  const f = await withContracts();
  try {
    const manvi = path.join(f.root, "manvi");
    mkdirSync(path.join(manvi, "contracts"), { recursive: true });
    writeFileSync(path.join(manvi, "contracts/serve.ops.schema.json"), '{"protocol":1}\n');
    writeFileSync(path.join(manvi, "contracts/cli.version.schema.json"), '{"title":"version"}\n');
    writeFileSync(path.join(manvi, "contracts/cli.use.schema.json"), '{"title":"use"}\n');

    const vendored = f.runWith({ GITPULSE_MANVI_ROOT: manvi }, "--contracts");
    expect(vendored.status, vendored.stderr).toBe(0);

    const manifest = JSON.parse(readFileSync(path.join(f.contracts, "MANIFEST.json"), "utf8"));
    expect(Object.keys(manifest.owners).sort()).toEqual(["DevCouncil", "Manvi"]);
    expect(Object.keys(manifest.files).sort()).toEqual([
      "cli.use.schema.json",
      "cli.version.schema.json",
      "serve.ops.schema.json",
      "verdict.schema.json",
    ]);
    expect(manifest.files["verdict.schema.json"].owner).toBe("DevCouncil");
    expect(manifest.files["serve.ops.schema.json"].owner).toBe("Manvi");
    expect(manifest.files["cli.version.schema.json"].owner).toBe("Manvi");
    expect(manifest.files["cli.use.schema.json"].owner).toBe("Manvi");

    const checksums = readFileSync(path.join(f.contracts, "CHECKSUMS"), "utf8").trim().split("\n");
    expect(checksums.length).toBe(4);

    const clean = f.runWith({ GITPULSE_MANVI_ROOT: manvi }, "--check");
    expect(clean.status, clean.stderr).toBe(0);

    writeFileSync(path.join(manvi, "contracts/cli.version.schema.json"), '{"title":"version-v2"}\n');
    const drifted = f.runWith({ GITPULSE_MANVI_ROOT: manvi }, "--check");
    expect(drifted.status, drifted.stderr).toBe(1);
    const manviEntry = JSON.parse(drifted.stdout).crates.find((c: { name: string }) => c.name === "manvi-contracts");
    expect(manviEntry).toMatchObject({ edited: [], upstream: "drifted", drifted: ["cli.version.schema.json"] });
  } finally { f.cleanup(); }
});
