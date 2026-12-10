import { existsSync, readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { dirname, join, posix } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";

/**
 * The unic-* crates (RUSTSEC-2025-0075/0080/0081/0098/0100) arrived through
 * urlpattern 0.3. urlpattern 0.6 dropped them. If Cargo.lock ever rolls back
 * to 0.3, cargo-audit grows those findings again and nothing in the app
 * would notice until the next Health scan.
 */
const REPO = join(dirname(fileURLToPath(import.meta.url)), "..");
const LOCK = readFileSync(join(REPO, "src-tauri", "Cargo.lock"), "utf8");
const PKG = JSON.parse(readFileSync(join(REPO, "package.json"), "utf8")) as {
  scripts: Record<string, string>;
  dependencies?: Record<string, string>;
  devDependencies?: Record<string, string>;
};
// bun.lock is JSON with trailing commas. Each `packages` entry is a tuple whose
// first element is the resolved `name@version` (the real name for an alias).
const BUN_LOCK = JSON.parse(
  readFileSync(join(REPO, "bun.lock"), "utf8").replace(/,(\s*[}\]])/g, "$1"),
) as { packages: Record<string, [string, ...unknown[]]> };

/** The resolved `name@version` bun.lock installs at node_modules/<key>. */
function locked(key: string): string | undefined {
  return BUN_LOCK.packages[key]?.[0];
}

/** `version` is a plain `x.y.z` no lower than `floor`, compared numerically. */
function atLeast(version: string | undefined, floor: string): boolean {
  const parse = (v: string) => (/^\d+\.\d+\.\d+$/.test(v) ? v.split(".").map(Number) : undefined);
  const have = version === undefined ? undefined : parse(version);
  const need = parse(floor);
  if (!have || !need) return false;
  for (let i = 0; i < 3; i += 1) {
    if (have[i] !== need[i]) return have[i] > need[i];
  }
  return true;
}

function packageVersion(name: string): string | undefined {
  const blocks = LOCK.split("[[package]]\n");
  for (const block of blocks) {
    const n = /^name = "([^"]+)"/m.exec(block)?.[1];
    if (n === name) return /^version = "([^"]+)"/m.exec(block)?.[1];
  }
  return undefined;
}

describe("advisory-sensitive lockfiles stay on the fixed parents", () => {
  it("reads real package blocks, so a missing crate cannot pass vacuously", () => {
    expect(packageVersion("urlpattern"), "urlpattern is in Cargo.lock").toBeDefined();
    expect(packageVersion("wry"), "wry is in Cargo.lock").toBeDefined();
  });

  // RUSTSEC-2026-0574 to -0582 (heapless 0.8 under faster-hex 0.10, via gix-hash 0.28)
  // and RUSTSEC-2026-0486 (rustix < 1.1.6). gix 0.91 moved faster-hex to 2.x, which
  // needs heapless 0.9.4 (patched), so a roll-back of gix re-adds the nine findings.
  // crates/waylode-worktree carries its own lockfile for the same graph and is
  // scanned by Scorecard's OSV check separately from src-tauri.
  it("keeps every Cargo.lock off heapless 0.8 and rustix below 1.1.6", () => {
    const locks: Array<[string, string]> = [
      ["src-tauri/Cargo.lock", LOCK],
      ["crates/waylode-worktree/Cargo.lock", readFileSync(join(REPO, "crates", "waylode-worktree", "Cargo.lock"), "utf8")],
    ];
    for (const [label, text] of locks) {
      const versions = (name: string) =>
        text
          .split("[[package]]\n")
          .filter((block) => new RegExp(`^name = "${name}"$`, "m").test(block))
          .map((block) => /^version = "([^"]+)"/m.exec(block)?.[1]);
      expect(versions("gix").length, `${label} locks gix`).toBeGreaterThan(0);
      for (const v of versions("gix")) expect(atLeast(v, "0.91.0"), `${label} gix ${v}`).toBe(true);
      for (const v of versions("heapless")) {
        expect(/^0\.8\./.test(v ?? ""), `${label} heapless ${v}`).toBe(false);
      }
      for (const v of versions("rustix")) expect(atLeast(v, "1.1.6"), `${label} rustix ${v}`).toBe(true);
    }
  });

  // RUSTSEC-2026-0620 (curve25519-dalek 4.x AVX-512) and -0626 (snow < 0.10.2
  // keeps the cipher key after a bad handshake message). snow 0.10.3 moved to
  // curve25519-dalek 5.1, so a roll-back of snow brings both back.
  it("keeps every Cargo.lock on snow 0.10.3 or later and off curve25519-dalek 4", () => {
    const locks = [
      "src-tauri/Cargo.lock",
      "crates/waylode-worktree/Cargo.lock",
      "src-tauri/crates/waylode-protocol/Cargo.lock",
      "src-tauri/crates/waylode-protocol/fuzz/Cargo.lock",
    ];
    for (const label of locks) {
      const blocks = readFileSync(join(REPO, label), "utf8").split("[[package]]\n");
      const versions = (name: string) =>
        blocks
          .filter((block) => new RegExp(`^name = "${name}"$`, "m").test(block))
          .map((block) => /^version = "([^"]+)"/m.exec(block)?.[1]);
      expect(versions("snow").length, `${label} locks snow`).toBeGreaterThan(0);
      for (const v of versions("snow")) expect(atLeast(v, "0.10.3"), `${label} snow ${v}`).toBe(true);
      for (const v of versions("curve25519-dalek")) expect(atLeast(v, "5.1.0"), `${label} curve25519-dalek ${v}`).toBe(true);
    }
  });

  it("locks urlpattern 0.6, which does not depend on unic-*", () => {
    expect(packageVersion("urlpattern")).toBe("0.6.0");
    expect(LOCK, "unic-ucd-ident is the urlpattern 0.3 leaf").not.toMatch(
      /^name = "unic-ucd-ident"$/m,
    );
    expect(LOCK).not.toMatch(/^name = "unic-char-property"$/m);
    expect(LOCK).not.toMatch(/^name = "unic-ucd-version"$/m);
  });

  it("locks wry 0.56 or later, the line the ported Tauri runtime was moved onto", () => {
    const wry = packageVersion("wry");
    expect(atLeast(wry, "0.56.0"), `wry ${wry} is at least 0.56.0`).toBe(true);
  });

  it("uses maintained GTK3 bindings and excludes both abandoned macro diagnostic crates", () => {
    expect(packageVersion("gtk")).toMatch(/^0\.19\./);
    expect(packageVersion("glib")).toMatch(/^0\.22\./);
    for (const block of LOCK.split("[[package]]\n")) {
      if (/^name = "glib"$/m.test(block)) {
        expect(block).toMatch(/^version = "0\.22\./m);
      }
    }
    expect(LOCK).not.toMatch(/^name = "proc-macro-error(?:2|-attr|-attr2)?"$/m);
  });

  it("uses @lucide/svelte, not the deprecated lucide-svelte package", () => {
    expect(PKG.dependencies?.["@lucide/svelte"]).toBeDefined();
    expect(PKG.dependencies?.["lucide-svelte"]).toBeUndefined();
  });

  it("compares versions numerically, so the floor check below cannot pass vacuously", () => {
    expect(atLeast("1.48.0", "1.47.0")).toBe(true);
    expect(atLeast("1.47.0", "1.47.0")).toBe(true);
    expect(atLeast("1.46.9", "1.47.0")).toBe(false);
    expect(atLeast("8.10.0", "8.3.0")).toBe(true);
    expect(atLeast("7.9.9", "8.3.0")).toBe(false);
    expect(atLeast(undefined, "8.3.0")).toBe(false);
    expect(atLeast("not-a-version", "8.3.0")).toBe(false);
  });

  // A floor, not a pin: a later Dependabot bump still carries the refresh, and
  // an exact pin turned every such bump into a red main.
  it("installs the Health-scan npm refreshes", () => {
    const floors: Array<[name: string, range: string | undefined, floor: string]> = [
      ["@lucide/svelte", PKG.dependencies?.["@lucide/svelte"], "1.47.0"],
      ["vite", PKG.devDependencies?.vite, "8.3.0"],
      ["@types/node", PKG.devDependencies?.["@types/node"], "26.6.2"],
    ];
    for (const [name, range, floor] of floors) {
      expect(range, `${name} is declared as a caret range`).toMatch(/^\^\d+\.\d+\.\d+$/);
      expect(atLeast(range?.slice(1), floor), `${name} range ${range} admits nothing below ${floor}`).toBe(true);
      const resolved = locked(name);
      expect(resolved?.startsWith(`${name}@`), `${name} is in bun.lock as ${resolved}`).toBe(true);
      expect(atLeast(resolved?.slice(name.length + 1), floor), `${resolved} is at least ${floor}`).toBe(true);
    }
  });

  it("excludes local framework ports from CodeQL default setup", () => {
    const config = readFileSync(join(REPO, ".github", "codeql", "codeql-config.yml"), "utf8");
    expect(config).toMatch(/^paths-ignore:\s*$/m);
    expect(config).toMatch(/^[ \t]+- src-tauri\/framework\/\*\*\s*$/m);
  });

  it("measures libappindicator-sys layout with offset_of!, never a null dereference", () => {
    // CodeQL rust/access-invalid-pointer flagged 40 bindgen probes of the form
    // `&(*ptr::null::<T>()).field as *const _ as usize`: a reference built from a
    // null pointer is undefined behaviour in current Rust. `offset_of!` computes
    // the same offset without a pointer, so the tests keep their meaning.
    const framework = join(REPO, "src-tauri", "framework");
    const source = readFileSync(join(framework, "libappindicator-sys", "src", "lib.rs"), "utf8");
    expect(source).not.toMatch(/ptr::null(_mut)?::</);
    expect(source).not.toMatch(/\(\*\(?::?:?(std|core)::ptr::null/);
    expect(source.match(/::std::mem::offset_of!\(/g)?.length).toBe(40);

    // The recorded patched hash must be the file's actual hash, or the next
    // vendor check reports the port as locally tampered.
    const patches = JSON.parse(readFileSync(join(framework, "PATCHES.json"), "utf8")) as {
      crates: { name: string; changes?: Record<string, { patched: string }> }[];
    };
    const entry = patches.crates.find((crate) => crate.name === "libappindicator-sys");
    const actual = createHash("sha256").update(readFileSync(join(framework, "libappindicator-sys", "src", "lib.rs"))).digest("hex");
    expect(entry?.changes?.["src/lib.rs"]?.patched).toBe(actual);
    expect(readFileSync(join(framework, "changes.patch"), "utf8")).toContain("+    ::std::mem::offset_of!(_GSList, data),");
  });

  it("keeps Linux GTK ports free of the rustc lints Linux clippy -D warnings surfaces", () => {
    const framework = join(REPO, "src-tauri", "framework");
    const appIndicator = readFileSync(join(framework, "libappindicator-sys", "src", "lib.rs"), "utf8");
    expect(appIndicator).not.toMatch(/unsafe extern fn\b/);
    expect(appIndicator).toMatch(/#\[cfg\(not\(feature = "backcompat"\)\)\]\s*\n\s*panic!/s);

    // javascriptcore-rs 2.0 published the GLib 0.22 line, so its port was
    // retired: the registry crate is capped by --cap-lints like any other,
    // and the lint fixes the port carried no longer apply.
    expect(existsSync(join(framework, "javascriptcore-rs"))).toBe(false);
    expect(existsSync(join(framework, "javascriptcore-rs-sys"))).toBe(false);
    for (const name of ["javascriptcore-rs", "javascriptcore-rs-sys"]) {
      const block = LOCK.split("[[package]]\n").find((entry) => entry.startsWith(`name = "${name}"\n`));
      expect(block, `${name} is in Cargo.lock`).toBeDefined();
      expect(block).toMatch(/^version = "2\.\d+\.\d+"$/m);
      expect(block).toContain('source = "registry+https://github.com/rust-lang/crates.io-index"');
    }

    // webkit2gtk 3, webkit2gtk-sys 3 and libappindicator 0.10 published the GTK
    // 0.19 / GLib 0.22 line (Tauri 2.13 requires webkit2gtk 3), so those ports
    // were retired too: the registry crates are capped by --cap-lints, and the
    // lint fixes the ports carried no longer apply. libappindicator-sys stays
    // patched for the CodeQL offset_of fix above.
    for (const [name, major] of [
      ["webkit2gtk", 3],
      ["webkit2gtk-sys", 3],
      ["libappindicator", 0],
    ] as const) {
      expect(existsSync(join(framework, name)), `${name} port is retired`).toBe(false);
      const block = LOCK.split("[[package]]\n").find((entry) => entry.startsWith(`name = "${name}"\n`));
      expect(block, `${name} is in Cargo.lock`).toBeDefined();
      expect(block).toMatch(major === 0 ? /^version = "0\.1\d\.\d+"$/m : new RegExp(`^version = "${major}\\.\\d+\\.\\d+"$`, "m"));
      expect(block).toContain('source = "registry+https://github.com/rust-lang/crates.io-index"');
    }

    const wryToml = readFileSync(join(framework, "wry", "Cargo.toml"), "utf8");
    expect(wryToml).toMatch(/cfg\(feature, values\(\\?"v2_42\\?"\)\)/);
    expect(wryToml).toMatch(/cfg\(macos_12_unavailable\)/);
    expect(readFileSync(join(framework, "wry", "src", "webkitgtk", "mod.rs"), "utf8")).toMatch(
      /^#!\[allow\(deprecated\)\]/m,
    );
    expect(
      readFileSync(join(framework, "wry", "src", "webkitgtk", "synthetic_mouse_events.rs"), "utf8"),
    ).toMatch(/^#!\[allow\(deprecated\)\]/m);
  });

  it("runs stable TypeScript 7 while preserving the compiler API for Svelte and contracts", () => {
    expect(PKG.devDependencies?.["@typescript/native-preview"]).toBeUndefined();
    expect(locked("@typescript/native")).toBe("typescript@7.0.2");
    expect(locked("typescript")).toMatch(/^@typescript\/typescript6@/);
    expect(PKG.scripts.typecheck).toBe("node node_modules/@typescript/native/bin/tsc -p tsconfig.node.json --noEmit");
    // Run the actual installed CLI: a renamed dependency alone does not prove
    // the check command selects the stable compiler instead of the old API.
    const version = execFileSync(process.execPath, [join(REPO, "node_modules/@typescript/native/bin/tsc"), "--version"], {
      cwd: REPO,
      encoding: "utf8",
      timeout: 10_000,
    });
    expect(version.trim()).toBe("Version 7.0.2");
  });
});

/** `x.y` of a plain `x.y.z`, or undefined. */
function majorMinor(version: string | undefined): string | undefined {
  return /^(\d+\.\d+)\.\d+$/.exec(version ?? "")?.[1];
}

// `tauri build` refuses to run when an npm package and its Rust crate are on
// different major/minor releases. A Dependabot npm bump that outran the Rust
// side (api 2.12 over tauri 2.11) reached main that way and was only found by
// a release build. The pairs are derived from bun.lock, so a new plugin is
// covered without editing this list.
describe("npm Tauri packages and their Rust crates share a major.minor", () => {
  const pairs: Array<[npm: string, crate: string]> = [
    ["@tauri-apps/api", "tauri"],
    ...Object.keys(BUN_LOCK.packages)
      .filter((key) => /^@tauri-apps\/plugin-[a-z0-9-]+$/.test(key))
      .map((key): [string, string] => [key, `tauri-plugin-${key.slice("@tauri-apps/plugin-".length)}`]),
  ];

  it("finds the pairs it checks, so it cannot pass vacuously", () => {
    expect(pairs.map(([npm]) => npm)).toContain("@tauri-apps/api");
    expect(pairs.length, "at least one @tauri-apps/plugin-* is installed").toBeGreaterThan(1);
  });

  it.each(pairs)("%s matches the %s crate", (npm, crate) => {
    const resolved = locked(npm);
    expect(resolved, `${npm} is in bun.lock`).toBeDefined();
    const npmVersion = majorMinor(resolved?.slice(npm.length + 1));
    const crateVersion = majorMinor(packageVersion(crate));
    expect(crateVersion, `${crate} is in Cargo.lock as x.y.z`).toBeDefined();
    expect(npmVersion, `${resolved} vs ${crate} ${packageVersion(crate)}`).toBe(crateVersion);
  });
});

/**
 * OpenSSF Scorecard's Vulnerabilities check runs OSV-Scanner over every
 * lockfile and honours only an osv-scanner.toml in the same directory (it does
 * not inherit, and it never reads deny.toml or audit.toml). A reasoned exception
 * kept only in deny.toml therefore stays an open Scorecard alert, and an
 * osv-scanner.toml entry left behind after its crate is gone hides the next
 * advisory under the same id. This ties the lists together.
 */
// The package each ignored advisory is about. A new exception in deny.toml,
// either audit.toml or any osv-scanner.toml must name its package here first.
const IGNORED_ADVISORY_PACKAGE: Record<string, string> = {
  "RUSTSEC-2026-0370": "zvariant",
  "RUSTSEC-2026-0371": "zbus_names",
  "RUSTSEC-2026-0372": "zvariant_derive",
  "RUSTSEC-2025-0141": "bincode",
  "RUSTSEC-2026-0543": "chrono",
};

function repoFiles(...globs: string[]): string[] {
  return execFileSync("git", ["ls-files", "--cached", "--others", "--exclude-standard", "--", ...globs], {
    cwd: REPO,
    encoding: "utf8",
    timeout: 10_000,
  })
    .split("\n")
    .filter((line) => line !== "" && existsSync(join(REPO, line)));
}

// The repository writes these files in a strict subset of TOML: comments,
// `[[IgnoredVulns]]` headers, and one `id` and one `reason` per entry as plain
// double-quoted strings with no escapes. Holding them to that subset is what
// lets a line parser stand in for a TOML parser: a line outside it (a typo, a
// stray key, an unclosed string) fails here instead of making OSV-Scanner
// reject the file and Scorecard's alerts stay open.
function osvIgnores(path: string): Array<{ id: string; reason: string }> {
  const entries: Array<{ id?: string; reason?: string }> = [];
  for (const [index, raw] of readFileSync(join(REPO, path), "utf8").split("\n").entries()) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    if (line === "[[IgnoredVulns]]") {
      entries.push({});
      continue;
    }
    const field = /^(id|reason) = "([^"\\]*)"$/.exec(line);
    const entry = entries.at(-1);
    if (!field || !entry || entry[field[1] as "id" | "reason"] !== undefined) {
      throw new Error(`${path}:${index + 1} is outside the osv-scanner.toml subset this repository writes: ${raw}`);
    }
    entry[field[1] as "id" | "reason"] = field[2];
  }
  return entries.map((entry, n) => {
    if (entry.id === undefined || entry.reason === undefined) {
      throw new Error(`${path}: [[IgnoredVulns]] entry ${n + 1} needs both id and reason`);
    }
    return { id: entry.id, reason: entry.reason };
  });
}

/**
 * Whether the lockfile resolves `name`. For bun.lock this reads the
 * `packages` tuples, whose first element is the resolved `name@version`;
 * a text search would also match `patchedDependencies`, which can outlive the
 * package it patches.
 */
function lockHasPackage(lockText: string, lockPath: string, name: string): boolean {
  if (lockPath.endsWith("Cargo.lock")) {
    return lockText.split("[[package]]\n").some((block) => block.startsWith(`name = "${name}"\n`));
  }
  const bun = JSON.parse(lockText.replace(/,(\s*[}\]])/g, "$1")) as { packages: Record<string, [string, ...unknown[]]> };
  return Object.values(bun.packages).some(([resolved]) => resolved.startsWith(`${name}@`));
}

interface ParsedDenyPolicy {
  targets: string[];
  allFeatures: boolean;
  advisoryIgnores: Array<{ id: string; reason?: string }>;
  licensesAllow: string[];
  confidenceThreshold?: string;
  allowGit: string[];
}

/**
 * Strips `# ...` comments outside double-quoted strings for the TOML subset
 * used by this repository's `deny*.toml` files.
 */
function stripTomlComment(line: string): string {
  let inQuotes = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (ch === "\\" && inQuotes) {
      i += 1;
      continue;
    }
    if (ch === '"') inQuotes = !inQuotes;
    else if (ch === "#" && !inQuotes) return line.slice(0, i);
  }
  return line;
}

/** Extracts a `[section]` block from a `deny*.toml` file (comments stripped). */
function tomlSectionBody(toml: string, section: string): string {
  const lines = toml.split(/\r?\n/);
  const collected: string[] = [];
  let active = false;
  for (const raw of lines) {
    const line = stripTomlComment(raw).trim();
    const header = /^\[([a-zA-Z0-9_.-]+)\]$/.exec(line);
    if (header) {
      active = header[1] === section;
      continue;
    }
    if (active && line !== "") collected.push(line);
  }
  return collected.join("\n");
}

/** Extracts the raw interior of `key = [...]` from a section body. */
function tomlArrayRaw(sectionBody: string, key: string): string {
  const match = new RegExp(`^${key}\\s*=\\s*\\[([\\s\\S]*?)\\]`, "m").exec(sectionBody);
  if (!match) throw new Error(`missing array "${key}" in TOML section`);
  return match[1];
}

function tomlStringArray(sectionBody: string, key: string): string[] {
  return [...tomlArrayRaw(sectionBody, key).matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

export function parseDenyPolicy(toml: string): ParsedDenyPolicy {
  const graph = tomlSectionBody(toml, "graph");
  const advisories = tomlSectionBody(toml, "advisories");
  const licenses = tomlSectionBody(toml, "licenses");
  const sources = tomlSectionBody(toml, "sources");

  const ignoreRaw = tomlArrayRaw(advisories, "ignore");
  const advisoryIgnores: Array<{ id: string; reason?: string }> = [];
  let rest = ignoreRaw;
  for (const objMatch of ignoreRaw.matchAll(/\{([^}]*)\}/g)) {
    const body = objMatch[1];
    const id = /\bid\s*=\s*"([^"]+)"/.exec(body)?.[1];
    const reason = /\breason\s*=\s*"([^"]+)"/.exec(body)?.[1];
    if (id) advisoryIgnores.push({ id, reason });
    rest = rest.replace(objMatch[0], "");
  }
  for (const bareMatch of rest.matchAll(/"([^"]+)"/g)) {
    advisoryIgnores.push({ id: bareMatch[1] });
  }

  return {
    targets: tomlStringArray(graph, "targets"),
    allFeatures: /^all-features\s*=\s*true$/m.test(graph),
    advisoryIgnores,
    licensesAllow: tomlStringArray(licenses, "allow"),
    confidenceThreshold: /^confidence-threshold\s*=\s*(\S+)$/m.exec(licenses)?.[1],
    allowGit: tomlStringArray(sources, "allow-git"),
  };
}

export function denyPolicyParityProblems(
  base: ParsedDenyPolicy,
  candidate: ParsedDenyPolicy,
  label: string,
  options: { requireStrictStandalone?: boolean } = {},
): string[] {
  const problems: string[] = [];
  if (JSON.stringify(candidate.targets) !== JSON.stringify(base.targets)) {
    problems.push(`${label}: [graph].targets drifted from src-tauri/deny.toml`);
  }
  if (candidate.allFeatures !== base.allFeatures) {
    problems.push(`${label}: [graph].all-features drifted from src-tauri/deny.toml`);
  }
  if (JSON.stringify(candidate.licensesAllow) !== JSON.stringify(base.licensesAllow)) {
    problems.push(`${label}: [licenses].allow drifted from src-tauri/deny.toml`);
  }
  if (candidate.confidenceThreshold !== base.confidenceThreshold) {
    problems.push(`${label}: [licenses].confidence-threshold drifted from src-tauri/deny.toml`);
  }
  for (const entry of candidate.advisoryIgnores) {
    if (!entry.reason || entry.reason.trim().length <= 20) {
      problems.push(`${label}: advisory ignore ${entry.id} lacks a detailed reason`);
    }
  }
  if (options.requireStrictStandalone) {
    if (candidate.advisoryIgnores.length > 0) {
      problems.push(`${label}: standalone policy must have empty advisories.ignore (found ${candidate.advisoryIgnores.map((e) => e.id).join(", ")})`);
    }
    if (candidate.allowGit.length > 0) {
      problems.push(`${label}: standalone policy must have empty sources.allow-git (found ${candidate.allowGit.join(", ")})`);
    }
  }
  return problems;
}

function yamlScalar(node: unknown): string | undefined {
  return node && typeof node === "object" && "kind" in node && node.kind === "scalar" && "value" in node && typeof node.value === "string"
    ? node.value
    : undefined;
}

function yamlStringList(node: unknown): string[] {
  if (!Array.isArray(node)) return [];
  return node.map(yamlScalar).filter((v): v is string => v !== undefined);
}

describe("Scorecard's OSV ignores match the reasoned exceptions and the lockfiles", () => {
  const lockfiles = repoFiles("*Cargo.lock", "*bun.lock").filter((p) => !p.includes("node_modules/"));
  const configs = repoFiles("*osv-scanner.toml");
  const denyFiles = repoFiles("*deny*.toml");
  const denyPolicies = new Map(denyFiles.map((p) => [p, parseDenyPolicy(readFileSync(join(REPO, p), "utf8"))]));
  const denyIds = [...denyPolicies.values()].flatMap((policy) => policy.advisoryIgnores.map((e) => e.id));
  const auditIds = [".cargo/audit.toml", "src-tauri/.cargo/audit.toml"].flatMap((p) =>
    [...readFileSync(join(REPO, p), "utf8").matchAll(/^\s*"(RUSTSEC-\d{4}-\d{4})",/gm)].map((m) => m[1]),
  );

  it("finds lockfiles, configs and exceptions, so it cannot pass vacuously", () => {
    expect(lockfiles).toContain("src-tauri/Cargo.lock");
    expect(lockfiles).toContain("apps/mobile/bun.lock");
    expect(configs).toContain("src-tauri/osv-scanner.toml");
    expect(denyFiles).toContain("src-tauri/deny.toml");
    expect(denyFiles).toContain("deny.standalone.toml");
    expect(denyIds.length).toBeGreaterThan(0);
    expect(auditIds.length).toBeGreaterThan(0);
    expect(lockHasPackage(LOCK, "src-tauri/Cargo.lock", "wry")).toBe(true);
    expect(lockHasPackage(LOCK, "src-tauri/Cargo.lock", "wr")).toBe(false);
    const bunLock = '{ "patchedDependencies": { "left@1.0.0": "p.patch", }, "packages": { "kept": ["kept@2.0.0", "", {}], }, }';
    expect(lockHasPackage(bunLock, "x/bun.lock", "kept")).toBe(true);
    expect(lockHasPackage(bunLock, "x/bun.lock", "left"), "a patchedDependencies entry is not a resolved package").toBe(false);
  });

  it("names the package of every exception in every *deny*.toml, audit.toml and osv-scanner.toml", () => {
    const ids = [...denyIds, ...auditIds, ...configs.flatMap((c) => osvIgnores(c).map((e) => e.id))];
    for (const id of ids) expect(IGNORED_ADVISORY_PACKAGE[id], `${id} has a package in IGNORED_ADVISORY_PACKAGE`).toBeDefined();
    for (const [denyPath, policy] of denyPolicies) {
      for (const entry of policy.advisoryIgnores) {
        expect(entry.reason?.trim().length ?? 0, `${denyPath} gives ${entry.id} a reason`).toBeGreaterThan(20);
      }
    }
  });

  it("keeps every Rust OSV ignore backed by a reasoned cargo-deny or cargo-audit exception", () => {
    for (const config of configs) {
      for (const { id, reason } of osvIgnores(config)) {
        expect(reason.length, `${config} gives ${id} a reason`).toBeGreaterThan(20);
        if (id.startsWith("RUSTSEC-")) {
          expect([...denyIds, ...auditIds], `${config} ${id} is also excepted in deny.toml or audit.toml`).toContain(id);
        }
      }
    }
  });

  it.each(lockfiles)("%s: an osv-scanner.toml beside it ignores exactly the exceptions its packages need", (lockPath) => {
    const lockText = readFileSync(join(REPO, lockPath), "utf8");
    // git ls-files reports forward slashes on every platform; path.join would
    // build backslashes on Windows and never match.
    const config = posix.join(posix.dirname(lockPath), "osv-scanner.toml");
    const listed = configs.includes(config) ? osvIgnores(config).map((e) => e.id) : [];
    // Only Rust ids that a cargo tool also excepts, or npm ids, can be owed here.
    const excepted = new Set([...denyIds, ...auditIds]);
    for (const [id, pkg] of Object.entries(IGNORED_ADVISORY_PACKAGE)) {
      const owed = lockHasPackage(lockText, lockPath, pkg) && (!id.startsWith("RUSTSEC-") || excepted.has(id));
      if (owed) expect(listed, `${config} ignores ${id} (${pkg} is in ${lockPath})`).toContain(id);
    }
    for (const id of listed) {
      const pkg = IGNORED_ADVISORY_PACKAGE[id];
      expect(pkg !== undefined && lockHasPackage(lockText, lockPath, pkg), `${config} ignores ${id}, but ${pkg} left ${lockPath}`).toBe(true);
    }
  });

  describe("scoped cargo-deny policies and lockfile audit/Dependabot coverage", () => {
    const primaryLockfiles = lockfiles.filter((p) => !p.includes("/fuzz/"));
    const basePolicy = denyPolicies.get("src-tauri/deny.toml");

    it("keeps all tracked *deny*.toml files in target and license parity and keeps deny.standalone.toml strict", () => {
      expect(basePolicy, "src-tauri/deny.toml parsed").toBeDefined();
      for (const [denyPath, policy] of denyPolicies) {
        if (denyPath === "src-tauri/deny.toml") continue;
        expect(
          denyPolicyParityProblems(basePolicy!, policy, denyPath, {
            requireStrictStandalone: denyPath === "deny.standalone.toml",
          }),
        ).toEqual([]);
      }
    });

    it("fails when a standalone policy adds an unexplained ignore, allow-git entry, or drifts targets/licenses", () => {
      const standaloneText = readFileSync(join(REPO, "deny.standalone.toml"), "utf8");
      const withIgnore = parseDenyPolicy(standaloneText.replace("ignore = []", 'ignore = ["RUSTSEC-2099-0001"]'));
      expect(
        denyPolicyParityProblems(basePolicy!, withIgnore, "deny.standalone.toml", { requireStrictStandalone: true }).join("\n"),
      ).toContain("lacks a detailed reason");
      expect(
        denyPolicyParityProblems(basePolicy!, withIgnore, "deny.standalone.toml", { requireStrictStandalone: true }).join("\n"),
      ).toContain("empty advisories.ignore");

      const withGit = parseDenyPolicy(standaloneText.replace("allow-git = []", 'allow-git = ["https://github.com/tauri-apps/tauri"]'));
      expect(
        denyPolicyParityProblems(basePolicy!, withGit, "deny.standalone.toml", { requireStrictStandalone: true }).join("\n"),
      ).toContain("empty sources.allow-git");

      const withLicenseDrift = parseDenyPolicy(standaloneText.replace('  "Zlib",\n', ""));
      expect(denyPolicyParityProblems(basePolicy!, withLicenseDrift, "deny.standalone.toml").join("\n")).toContain(
        "[licenses].allow drifted",
      );

      const withTargetDrift = parseDenyPolicy(standaloneText.replace('  "aarch64-pc-windows-msvc",\n', ""));
      expect(denyPolicyParityProblems(basePolicy!, withTargetDrift, "deny.standalone.toml").join("\n")).toContain(
        "[graph].targets drifted",
      );
    });

    it("covers every non-fuzz lockfile and both deny policies in .github/workflows/bun-audit.yml", () => {
      expect(primaryLockfiles.length).toBeGreaterThanOrEqual(8);
      const workflowText = readFileSync(join(REPO, ".github", "workflows", "bun-audit.yml"), "utf8");
      expect(workflowText).not.toContain("waylode-protocol/fuzz/Cargo.toml");

      const workflow = parseWorkflowYaml(workflowText);
      if (!(workflow instanceof Map)) throw new Error("expected workflow root mapping");
      const onBlock = workflow.get("on");
      if (!(onBlock instanceof Map)) throw new Error("expected on mapping");
      const pushPaths = yamlStringList((onBlock.get("push") as Map<string, unknown> | undefined)?.get("paths"));
      const prPaths = yamlStringList((onBlock.get("pull_request") as Map<string, unknown> | undefined)?.get("paths"));

      for (const lockPath of primaryLockfiles) {
        expect(pushPaths, `push.paths covers ${lockPath}`).toContain(lockPath);
        expect(prPaths, `pull_request.paths covers ${lockPath}`).toContain(lockPath);
      }
      for (const denyPath of denyFiles) {
        expect(pushPaths, `push.paths covers ${denyPath}`).toContain(denyPath);
        expect(prPaths, `pull_request.paths covers ${denyPath}`).toContain(denyPath);
      }

      const jobs = workflow.get("jobs");
      if (!(jobs instanceof Map)) throw new Error("expected jobs mapping");

      const auditJob = jobs.get("audit") as Map<string, unknown> | undefined;
      const auditStrategy = auditJob?.get("strategy") as Map<string, unknown> | undefined;
      expect(yamlScalar(auditStrategy?.get("fail-fast"))).toBe("false");
      const bunDirs = yamlStringList((auditStrategy?.get("matrix") as Map<string, unknown> | undefined)?.get("dir"));

      const cargoJob = jobs.get("cargo-deny") as Map<string, unknown> | undefined;
      const cargoStrategy = cargoJob?.get("strategy") as Map<string, unknown> | undefined;
      expect(yamlScalar(cargoStrategy?.get("fail-fast"))).toBe("false");
      const cargoInclude = (cargoStrategy?.get("matrix") as Map<string, unknown> | undefined)?.get("include");
      const cargoEntries = Array.isArray(cargoInclude)
        ? cargoInclude
            .filter((entry) => entry instanceof Map)
            .map((entry) => ({
              manifest: yamlScalar(entry.get("manifest")),
              config: yamlScalar(entry.get("config")),
            }))
        : [];

      const tauriGraphManifests = new Set(["src-tauri/Cargo.toml", "crates/waylode-worktree/Cargo.toml"]);
      for (const lockPath of primaryLockfiles) {
        const dir = posix.dirname(lockPath);
        if (lockPath.endsWith("bun.lock")) {
          expect(bunDirs, `bun-audit.yml audit matrix covers ${lockPath}`).toContain(dir);
        } else {
          const manifest = posix.join(dir, "Cargo.toml");
          const entry = cargoEntries.find((item) => item.manifest === manifest);
          expect(entry, `bun-audit.yml cargo-deny matrix covers ${manifest}`).toBeDefined();
          const expectedConfig = tauriGraphManifests.has(manifest) ? "src-tauri/deny.toml" : "deny.standalone.toml";
          expect(entry?.config, `${manifest} uses ${expectedConfig}`).toBe(expectedConfig);
        }
      }
    });

    it("covers every non-fuzz lockfile in .github/dependabot.yml without the stale svelte ignore", () => {
      const dependabotText = readFileSync(join(REPO, ".github", "dependabot.yml"), "utf8");
      expect(dependabotText).not.toContain("5.58.1");
      expect(dependabotText).not.toContain("5.59.0");
      expect(dependabotText).not.toContain("5.59.1");

      const parsed = parseWorkflowYaml(dependabotText);
      if (!(parsed instanceof Map)) throw new Error("expected dependabot root mapping");
      const updates = parsed.get("updates");
      if (!Array.isArray(updates)) throw new Error("expected dependabot updates list");

      const entries = updates
        .filter((entry) => entry instanceof Map)
        .map((entry) => ({
          ecosystem: yamlScalar(entry.get("package-ecosystem")),
          directory: yamlScalar(entry.get("directory")),
          interval: yamlScalar((entry.get("schedule") as Map<string, unknown> | undefined)?.get("interval")),
          hasGroups: entry.get("groups") instanceof Map,
        }));

      for (const lockPath of primaryLockfiles) {
        const ecosystem = lockPath.endsWith("bun.lock") ? "bun" : "cargo";
        const dir = posix.dirname(lockPath);
        const expectedDir = dir === "." ? "/" : `/${dir}`;
        const match = entries.find((e) => e.ecosystem === ecosystem && e.directory === expectedDir);
        expect(match, `dependabot.yml covers ${ecosystem} at ${expectedDir} for ${lockPath}`).toBeDefined();
        expect(match?.interval).toBe("weekly");
        expect(match?.hasGroups).toBe(true);
      }

      const actionsEntry = entries.find((e) => e.ecosystem === "github-actions" && e.directory === "/");
      expect(actionsEntry, "dependabot.yml covers github-actions at /").toBeDefined();
    });
  });
});
