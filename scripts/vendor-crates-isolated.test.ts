import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  cpSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { describe, expect, it } from "vitest";

import { sources } from "./vendor-crates.mjs";

/**
 * Which crates the fixture creates upstream, derived from the script instead of
 * re-typed here.
 *
 * This is fixture *navigation* — which directories to build — not an assertion
 * about the list's contents, so deriving it costs no falsifying power. A
 * hand-copied list silently stops matching the moment the closure gains a
 * crate, and every test here then fails for a reason that has nothing to do
 * with what it tests. That is not hypothetical: `dc-proc` became a hard
 * dependency of `dc-verify` and `devmap-extract` upstream and stayed unvendored,
 * and adding it to the script broke all 13 tests in this file until this list
 * was taught to follow along.
 *
 * The roots are deliberately bogus: `sources()` only consults them to fall back
 * to a sibling-directory search, which must not run from a unit test.
 */
const CONFIGURED = sources(
  { GITPULSE_DEVCOUNCIL_ROOT: "/nonexistent", GITPULSE_MARKDEV_ROOT: "/nonexistent" },
  process.cwd(),
);
const crateList = (id: string) => CONFIGURED.find((source) => source.id === id)?.crates ?? [];

const SOURCE_TABLE = [
  { id: "devcouncil", workspace: "rust", crateBase: "rust", crates: crateList("devcouncil") },
  { id: "markdev", workspace: "core", crateBase: "core/crates", crates: crateList("markdev") },
];

const MAX_MANIFEST_BYTES = 1024 * 1024;

function snapshotTree(root: string) {
  const files: Record<string, string> = {};
  const visit = (dir: string, prefix = "") => {
    for (const name of readdirSync(dir).sort()) {
      const full = path.join(dir, name);
      const relative = prefix ? `${prefix}/${name}` : name;
      const info = lstatSync(full);
      if (info.isDirectory()) visit(full, relative);
      else files[relative] = readFileSync(full).toString("base64");
    }
  };
  visit(root);
  return files;
}

function fixture() {
  const root = realpathSync(mkdtempSync(path.join(tmpdir(), "gitpulse-vendor-regression-")));
  const scripts = path.join(root, "scripts");
  const vendorDir = path.join(root, "src-tauri", "vendored");
  mkdirSync(scripts, { recursive: true });
  mkdirSync(vendorDir, { recursive: true });
  for (const file of ["vendor-crates.mjs", "usage.mjs", "columns.mjs"]) {
    cpSync(new URL(file, import.meta.url), path.join(scripts, file));
  }

  const roots: Record<string, string> = {};
  for (const source of SOURCE_TABLE) {
    const sourceRoot = path.join(root, source.id);
    roots[source.id] = sourceRoot;
    mkdirSync(path.join(sourceRoot, source.workspace), { recursive: true });
    writeFileSync(
      path.join(sourceRoot, source.workspace, "Cargo.toml"),
      '[workspace]\n[workspace.package]\nversion = "1.0.0"\n',
    );
    for (const crate of source.crates) {
      const crateDir = path.join(sourceRoot, source.crateBase, crate);
      mkdirSync(path.join(crateDir, "src"), { recursive: true });
      writeFileSync(
        path.join(crateDir, "Cargo.toml"),
        `[package]\nname = "${crate}"\nversion.workspace = true\n`,
      );
      writeFileSync(path.join(crateDir, "src", "lib.rs"), `pub const NAME: &str = "${crate}";\n`);
    }
  }

  const env = {
    ...process.env,
    GITPULSE_ALLOW_DRIFT: "0",
    GITPULSE_DEVCOUNCIL_ROOT: roots.devcouncil,
    GITPULSE_MARKDEV_ROOT: roots.markdev,
  };
  const run = (...args: string[]) =>
    spawnSync(process.execPath, [path.join(scripts, "vendor-crates.mjs"), ...args, "--json"], {
      encoding: "utf8",
      env,
      timeout: 15_000,
    });
  const initial = run();
  expect(initial.status, initial.stderr).toBe(0);
  return {
    root,
    roots,
    vendorDir,
    env,
    run,
    cleanup: () => rmSync(root, { recursive: true, force: true }),
  };
}

describe("vendor refresh integrity", { timeout: 30_000 }, () => {
  it("preserves the complete old snapshot when a late manifest fails", () => {
    const f = fixture();
    try {
      const manifestPath = path.join(f.vendorDir, "VENDOR.json");
      const libraryPath = path.join(f.vendorDir, "dc-redact", "src", "lib.rs");
      const oldManifest = readFileSync(manifestPath, "utf8");
      const oldLibrary = readFileSync(libraryPath, "utf8");
      writeFileSync(
        path.join(f.roots.devcouncil, "rust", "dc-redact", "src", "lib.rs"),
        "changed before failure\n",
      );
      // The last source refreshed, so its failure lands after the first
      // source's crates have already been staged.
      writeFileSync(
        path.join(f.roots.markdev, "core", "crates", "markdev-md", "Cargo.toml"),
        '[package]\nname = "markdev-md"\nedition.workspace = true\n',
      );

      const result = f.run();
      expect(result.status).toBe(2);
      expect(readFileSync(manifestPath, "utf8")).toBe(oldManifest);
      expect(readFileSync(libraryPath, "utf8")).toBe(oldLibrary);
    } finally {
      f.cleanup();
    }
  });

  it("detects deleted upstream files and resolved Cargo manifest drift", () => {
    const f = fixture();
    try {
      const crateDir = path.join(f.roots.devcouncil, "rust", "dc-redact");
      const removed = path.join(crateDir, "src", "lib.rs");
      rmSync(removed);
      writeFileSync(
        path.join(f.roots.devcouncil, "rust", "Cargo.toml"),
        '[workspace]\n[workspace.package]\nversion = "2.0.0"\n',
      );

      const result = f.run("--check");
      expect(result.status, result.stderr).toBe(1);
      const crate = JSON.parse(result.stdout).crates.find(
        (entry: { name: string }) => entry.name === "dc-redact",
      );
      expect(crate.upstream).toBe("drifted");
      expect(crate.drifted).toEqual(expect.arrayContaining(["Cargo.toml", "src/lib.rs"]));
      expect(crate.edited).toEqual([]);
    } finally {
      f.cleanup();
    }
  });

  it("keeps local edits separate from upstream drift", () => {
    const f = fixture();
    try {
      writeFileSync(
        path.join(f.vendorDir, "dc-redact", "src", "lib.rs"),
        "edited only in GitPulse\n",
      );
      const result = f.run("--check");
      expect(result.status, result.stderr).toBe(1);
      const crate = JSON.parse(result.stdout).crates.find(
        (entry: { name: string }) => entry.name === "dc-redact",
      );
      expect(crate.edited).toEqual(["src/lib.rs"]);
      expect(crate.upstream).toBe("matches");
      expect(crate.drifted).toEqual([]);
    } finally {
      f.cleanup();
    }
  });

  it("updates one crate without requiring or rewriting unrelated upstreams", () => {
    const f = fixture();
    try {
      const untouched = path.join(f.vendorDir, "markdev-md", "src", "lib.rs");
      const oldUntouched = readFileSync(untouched, "utf8");
      writeFileSync(
        path.join(f.roots.devcouncil, "rust", "dc-redact", "src", "lib.rs"),
        "pub const GENERATION: usize = 2;\n",
      );
      const result = spawnSync(
        process.execPath,
        [path.join(f.root, "scripts", "vendor-crates.mjs"), "--crate=dc-redact", "--json"],
        {
          encoding: "utf8",
          env: {
            ...process.env,
            GITPULSE_DEVCOUNCIL_ROOT: f.roots.devcouncil,
            GITPULSE_MARKDEV_ROOT: "/missing/markdev",
          },
        },
      );
      expect(result.status, result.stderr).toBe(0);
      expect(readFileSync(path.join(f.vendorDir, "dc-redact", "src", "lib.rs"), "utf8")).toContain(
        "GENERATION",
      );
      expect(readFileSync(untouched, "utf8")).toBe(oldUntouched);
    } finally {
      f.cleanup();
    }
  });

  it("retires a crate its source no longer lists, and checks report it instead of crashing", () => {
    const f = fixture();
    try {
      // What MarkDev's split left behind: the old single `markdev` crate is
      // still vendored, but MarkDev now provides module crates instead. A
      // crate from a source this script does not configure must survive.
      const manifestPath = path.join(f.vendorDir, "VENDOR.json");
      const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
      const body = "pub const OLD: bool = true;\n";
      const hash = createHash("sha256").update(body).digest("hex");
      for (const [name, repo] of [
        ["markdev", "markdev"],
        ["foreign", "elsewhere"],
      ]) {
        mkdirSync(path.join(f.vendorDir, name, "src"), { recursive: true });
        writeFileSync(path.join(f.vendorDir, name, "src", "lib.rs"), body);
        manifest.crates.push({
          name,
          origin: { repo, path: "core", commit: "" },
          files: { "src/lib.rs": hash },
        });
      }
      writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);

      const checked = f.run("--check");
      expect(checked.status, checked.stderr).toBe(1);
      const retired = JSON.parse(checked.stdout).crates.find(
        (entry: { name: string }) => entry.name === "markdev",
      );
      expect(retired.upstream).toBe("drifted");
      expect(retired.reason).toContain("no longer provides markdev");

      const refreshed = f.run("--crate=markdev-html");
      expect(refreshed.status, refreshed.stderr).toBe(0);
      const names = JSON.parse(readFileSync(manifestPath, "utf8")).crates.map(
        (entry: { name: string }) => entry.name,
      );
      expect(names).not.toContain("markdev");
      expect(existsSync(path.join(f.vendorDir, "markdev"))).toBe(false);
      expect(names).toContain("foreign");
      expect(existsSync(path.join(f.vendorDir, "foreign", "src", "lib.rs"))).toBe(true);
      for (const crate of crateList("markdev")) expect(names).toContain(crate);
    } finally {
      f.cleanup();
    }
  });

  it.runIf(process.platform !== "win32")(
    "rejects source symlinks before replacing the live snapshot",
    () => {
      const f = fixture();
      try {
        const manifest = path.join(f.vendorDir, "VENDOR.json");
        const before = readFileSync(manifest, "utf8");
        const outside = path.join(f.root, "outside.rs");
        writeFileSync(outside, "external bytes\n");
        symlinkSync(
          outside,
          path.join(f.roots.devcouncil, "rust", "dc-redact", "src", "escape.rs"),
        );
        const result = f.run();
        expect(result.status).toBe(2);
        expect(result.stderr).toMatch(/symbolic link|symlink/i);
        expect(readFileSync(manifest, "utf8")).toBe(before);
      } finally {
        f.cleanup();
      }
    },
  );

  it("rejects a concurrent refresh without changing the recorded snapshot", () => {
    const f = fixture();
    try {
      const manifest = path.join(f.vendorDir, "VENDOR.json");
      const before = readFileSync(manifest, "utf8");
      mkdirSync(path.join(f.root, "src-tauri", ".vendor-lock"));
      const result = f.run();
      expect(result.status).toBe(2);
      expect(result.stderr).toContain("vendor-lock");
      expect(readFileSync(manifest, "utf8")).toBe(before);
    } finally {
      f.cleanup();
    }
  });

  for (const location of ["workspace", "crate"] as const) {
    for (const shape of ["symlink", "fifo", "oversized"] as const) {
      it.runIf(shape === "oversized" || process.platform !== "win32")(
        `refuses a ${shape} ${location} manifest in refresh and check modes without replacing the snapshot`,
        () => {
          const f = fixture();
          try {
            const beforeTree = snapshotTree(f.vendorDir);
            const cargo =
              location === "workspace"
                ? path.join(f.roots.devcouncil, "rust", "Cargo.toml")
                : path.join(f.roots.devcouncil, "rust", "dc-redact", "Cargo.toml");
            const original = readFileSync(cargo, "utf8");
            rmSync(cargo);
            if (shape === "symlink") {
              const target = path.join(f.root, `${location}-Cargo.toml`);
              writeFileSync(target, original);
              symlinkSync(target, cargo);
            } else if (shape === "fifo") {
              execFileSync("mkfifo", [cargo]);
            } else {
              writeFileSync(cargo, `${original}\n#${"x".repeat(MAX_MANIFEST_BYTES)}\n`);
            }

            for (const args of [[], ["--check"]]) {
              const result = spawnSync(
                process.execPath,
                [path.join(f.root, "scripts", "vendor-crates.mjs"), ...args, "--json"],
                { encoding: "utf8", env: f.env, timeout: 2_000 },
              );
              expect(result.error, `${location} ${shape} ${args.join(" ")}`).toBeUndefined();
              expect(result.status, result.stderr).toBe(2);
              expect(result.stderr).toMatch(/manifest|regular file|symbolic link|too large/i);
              expect(snapshotTree(f.vendorDir)).toEqual(beforeTree);
            }
          } finally {
            f.cleanup();
          }
        },
        10_000,
      );
    }
  }

  it("accepts a regular workspace manifest at the byte limit", () => {
    const f = fixture();
    try {
      const cargo = path.join(f.roots.devcouncil, "rust", "Cargo.toml");
      const prefix = `${readFileSync(cargo, "utf8")}\n#`;
      writeFileSync(
        cargo,
        `${prefix}${"x".repeat(MAX_MANIFEST_BYTES - Buffer.byteLength(prefix))}`,
      );
      expect(lstatSync(cargo).size).toBe(MAX_MANIFEST_BYTES);
      const result = f.run();
      expect(result.status, result.stderr).toBe(0);
    } finally {
      f.cleanup();
    }
  });
});

describe("sibling discovery", () => {
  it.runIf(process.platform !== "win32")("uses the linked worktree's common Git directory", () => {
    const root = realpathSync(mkdtempSync(path.join(tmpdir(), "gitpulse-vendor-sibling-")));
    try {
      const canonical = path.join(root, "Code", "devtools", "GitPulse");
      const worktree = path.join(root, ".codex", "worktrees", "task", "GitPulse");
      mkdirSync(canonical, { recursive: true });
      // dc-* origin is DevCouncil (Phase 3); MarkDev remains the other sibling.
      for (const sibling of ["DevCouncil", "MarkDev", "Manvi"]) {
        mkdirSync(path.join(root, "Code", "devtools", sibling), { recursive: true });
      }
      execFileSync("git", ["init", "-q", canonical]);
      writeFileSync(path.join(canonical, "seed"), "seed\n");
      execFileSync("git", ["-C", canonical, "add", "seed"]);
      execFileSync("git", [
        "-C",
        canonical,
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.invalid",
        "commit",
        "-qm",
        "seed",
      ]);
      mkdirSync(path.dirname(worktree), { recursive: true });
      execFileSync("git", ["-C", canonical, "worktree", "add", "-q", "--detach", worktree, "HEAD"]);

      const moduleUrl = pathToFileURL(path.join(import.meta.dirname, "vendor-crates.mjs")).href;
      const result = spawnSync(
        process.execPath,
        [
          "--input-type=module",
          "-e",
          `import { sources } from ${JSON.stringify(moduleUrl)}; console.log(JSON.stringify(sources({}, ${JSON.stringify(worktree)}).map(s => s.root)))`,
        ],
        { encoding: "utf8" },
      );
      expect(result.status, result.stderr).toBe(0);
      expect(JSON.parse(result.stdout)).toEqual(
        ["DevCouncil", "MarkDev"].map((name) => path.join(root, "Code", "devtools", name)),
      );
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});
