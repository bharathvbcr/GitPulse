/**
 * The headless split (spec 004 T-25): `waylode-hook`, `waylode-mcp`, `wayloded`
 * and `waylode-ptyd` build with `--no-default-features`, which only holds while every
 * GUI-only crate is optional and reachable solely through the `gui` feature.
 *
 * One non-optional `tauri` line, or one plugin that drifts out of the `gui`
 * list, silently puts GTK/WebKit back into the headless graph; nothing in the
 * Rust source would say so. This reads the manifest and build script as text.
 */
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { BUILD_CARGO_ARGS, CARGO_ARGS } from "./check-headless-tests.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
const buildRs = readFileSync(path.join(REPO_ROOT, "src-tauri", "build.rs"), "utf8");

/** Crates that exist only for the desktop shell. */
const GUI_CRATES = [
  "tauri",
  "tauri-build",
  "tauri-plugin-opener",
  "tauri-plugin-autostart",
  "tauri-plugin-single-instance",
  "rfd",
  "wry",
  "markdev-html",
  "markdev-highlight",
  "markdev-vault",
  "syntect",
];

/** The text of one `[table]`, comments dropped, up to the next table header. */
function table(name: string): string {
  const header = `[${name}]`;
  const start = cargo.split("\n").findIndex((line) => line.trim() === header);
  if (start < 0) return "";
  const body: string[] = [];
  for (const line of cargo.split("\n").slice(start + 1)) {
    if (/^\s*\[/.test(line)) break;
    if (!line.trim().startsWith("#")) body.push(line);
  }
  return body.join("\n");
}

/** Every dependency entry for `crate`, across all `dependencies` tables except dev. */
function dependencyEntries(crate: string): string[] {
  const out: string[] = [];
  const lines = cargo.split("\n");
  let section = "";
  for (let i = 0; i < lines.length; i += 1) {
    const header = /^\s*\[(.+)\]\s*$/.exec(lines[i]);
    if (header) {
      section = header[1];
      continue;
    }
    if (!/(^|\.)(build-)?dependencies$/.test(section)) continue;
    const entry = new RegExp(`^\\s*${crate.replace(/-/g, "[-]")}\\s*=\\s*(.*)$`).exec(lines[i]);
    if (!entry) continue;
    let text = entry[1];
    // A multi-line inline table runs until its closing brace/bracket balances.
    let depth = (text.match(/[{[]/g) ?? []).length - (text.match(/[}\]]/g) ?? []).length;
    while (depth > 0 && i + 1 < lines.length) {
      i += 1;
      text += lines[i];
      depth += (lines[i].match(/[{[]/g) ?? []).length - (lines[i].match(/[}\]]/g) ?? []).length;
    }
    out.push(text);
  }
  return out;
}

describe("the gui feature owns every GUI-only crate", () => {
  const features = table("features");

  it("is on by default, so the app builds unchanged", () => {
    expect(features).toMatch(/^\s*default\s*=\s*\[[^\]]*"gui"/m);
  });

  for (const crate of GUI_CRATES) {
    it(`${crate} is optional and listed only under gui`, () => {
      const entries = dependencyEntries(crate);
      expect(entries.length, `${crate} must be declared`).toBeGreaterThan(0);
      for (const entry of entries) {
        expect(entry, `${crate} must be optional`).toMatch(/optional\s*=\s*true/);
      }
      const gui = /^\s*gui\s*=\s*\[([^\]]*)\]/ms.exec(features)?.[1] ?? "";
      expect(gui, `${crate} must be enabled by the gui feature`).toContain(`"dep:${crate}"`);
      // No other feature may switch it on: that would resurrect it headless.
      const others = features.replace(/^\s*gui\s*=\s*\[[^\]]*\]/ms, "");
      expect(others).not.toContain(`dep:${crate}`);
    });
  }

  it("keeps the GUI binary, and every test that links tauri, behind gui", () => {
    const bin = /\[\[bin\]\]\s*name = "waylode"\s*path = "src\/main\.rs"([\s\S]*?)(?=\n\[|$)/.exec(cargo)?.[1] ?? "";
    expect(bin).toMatch(/required-features\s*=\s*\["gui"\]/);
  });

  it("gates every integration test and bench that names Tauri or a gui-only module", () => {
    const guiModules = "commands|docs|markdown|mavi|native_rendering|host_platform|desktop|syntax|context|run";
    const guiOnly = new RegExp(
      `(^|[^"\\w])(tauri::|use tauri|tauri_plugin|waylode_lib::(${guiModules})\\b|waylode_lib::\\{[^}]*\\b(${guiModules})\\b)|quiet_app`,
    );
    const missing: string[] = [];
    for (const [dir, kind] of [
      ["tests", "test"],
      ["benches", "bench"],
    ] as const) {
      const base = path.join(REPO_ROOT, "src-tauri", dir);
      for (const file of readdirSync(base).filter((name) => name.endsWith(".rs"))) {
        const source = readFileSync(path.join(base, file), "utf8")
          .replace(/\/\*[\s\S]*?\*\//g, "")
          .replace(/^\s*\/\/[^\n]*/gm, "");
        if (!guiOnly.test(source)) continue;
        const name = file.replace(/\.rs$/, "");
        const block = new RegExp(`\\[\\[${kind}\\]\\]\\s*name = "${name}"([\\s\\S]*?)(?=\\n\\[|$)`).exec(cargo)?.[1] ?? "";
        if (!/required-features\s*=\s*\["gui"\]/.test(block)) missing.push(`${dir}/${file}`);
      }
    }
    expect(missing).toEqual([]);
  });

  it("leaves cross-platform headless binaries free of required-features and gates waylode-ptyd only on ptyd", () => {
    for (const name of ["wayloded", "waylode-mcp", "waylode-hook"]) {
      const block = new RegExp(`\\[\\[bin\\]\\]\\s*name = "${name}"\\s*path = "[^"]+"([\\s\\S]*?)(?=\\n\\[|$)`).exec(cargo)?.[1];
      expect(block, `${name} bin entry`).toBeDefined();
      expect(block).not.toContain("required-features");
    }
    const ptydBlock = /\[\[bin\]\]\s*name = "waylode-ptyd"\s*path = "[^"]+"([\s\S]*?)(?=\n\[|$)/.exec(cargo)?.[1];
    expect(ptydBlock, "waylode-ptyd bin entry").toBeDefined();
    expect(ptydBlock).toMatch(/required-features\s*=\s*\["ptyd"\]/);
    expect(features).toMatch(/^\s*ptyd\s*=\s*\[\s*\]/m);
  });
});

/**
 * A headless stand-in is compiled only with `--no-default-features`, so a rename
 * in the real module would pass every default-feature check and break only the
 * headless build. Each stand-in's public item names must exist in the real file.
 */
describe("headless stand-ins keep the names their callers use", () => {
  const src = path.join(REPO_ROOT, "src-tauri", "src");
  const itemNames = (text: string): string[] =>
    [...text.matchAll(/^\s*(?:pub(?:\([a-z]+\))?\s+)?(?:async\s+)?(?:fn|struct|enum|const|static|type)\s+([A-Za-z_][A-Za-z0-9_]*)/gm)].map(
      (match) => match[1],
    );
  const pairs: [string, string][] = [
    ["workbench/notifications_headless.rs", "workbench/notifications.rs"],
    ["workbench/external_changes_headless.rs", "workbench/external_changes.rs"],
  ];

  for (const [standIn, real] of pairs) {
    it(`${standIn} declares only items that ${real} declares`, () => {
      const names = itemNames(readFileSync(path.join(src, standIn), "utf8"));
      expect(names.length, "the stand-in must declare something").toBeGreaterThan(0);
      const realNames = new Set(itemNames(readFileSync(path.join(src, real), "utf8")));
      expect(names.filter((name) => !realNames.has(name))).toEqual([]);
    });
  }

  it("desktop_headless.rs includes only files that exist, at the real desktop paths", () => {
    const text = readFileSync(path.join(src, "desktop_headless.rs"), "utf8");
    const paths = [...text.matchAll(/#\[path = "([^"]+)"\]/g)].map((match) => match[1]);
    expect(paths.length).toBeGreaterThan(0);
    for (const file of paths) {
      expect(file.startsWith("desktop/"), file).toBe(true);
      expect(() => readFileSync(path.join(src, file), "utf8"), file).not.toThrow();
    }
  });

  it("rt.rs offers block_on to both the gui and the headless build", () => {
    const text = readFileSync(path.join(src, "rt.rs"), "utf8");
    expect(text.match(/fn block_on/g)?.length).toBe(2);
  });
});

describe("build.rs does not run Tauri codegen without the gui feature", () => {
  it("reads CARGO_FEATURE_GUI before the ACL scan and tauri_build", () => {
    const gate = buildRs.indexOf('var_os("CARGO_FEATURE_GUI")');
    expect(gate, "build.rs must consult CARGO_FEATURE_GUI").toBeGreaterThan(-1);
    expect(gate).toBeLessThan(buildRs.indexOf("tauri_build::try_build"));
    expect(gate).toBeLessThan(buildRs.indexOf('read_to_string("src/lib.rs")'));
  });

  it("only names tauri_build where it is compiled in", () => {
    expect(buildRs).toMatch(/#\[cfg\(feature = "gui"\)\]\s*fn build_tauri/);
  });
});

/**
 * `check:headless` is only worth its name while it builds every binary the
 * manifest says builds headless, and while something runs the headless tests
 * rather than only compiling. Both were once false with every gate green: the
 * script listed three of four binaries, and no workflow step ran
 * `--no-default-features` with `--test`.
 */
describe("the headless gates cover what the manifest and workflow claim", () => {
  const pkg = JSON.parse(readFileSync(path.join(REPO_ROOT, "package.json"), "utf8")) as {
    scripts: Record<string, string>;
  };
  const ci = readFileSync(path.join(REPO_ROOT, ".github", "workflows", "ci.yml"), "utf8");

  /** Every [[bin]] that does not require the gui feature. */
  function headlessBins(): string[] {
    const names: string[] = [];
    for (const block of cargo.split(/^\[\[bin\]\]/m).slice(1)) {
      const body = block.split(/^\[/m)[0];
      if (/required-features\s*=\s*\["gui"\]/.test(body)) continue;
      const name = /^\s*name\s*=\s*"([^"]+)"/m.exec(body)?.[1];
      if (name) names.push(name);
    }
    return names.sort();
  }

  it("check:headless builds exactly the binaries that need no gui feature, locked", () => {
    const script = pkg.scripts["check:headless"];
    expect(script, "check:headless must exist").toBeDefined();
    expect(script).toContain("--no-default-features");
    expect(script).toContain("--locked");
    const built = [...script.matchAll(/--bin\s+(\S+)/g)].map((match) => match[1]).sort();
    expect(headlessBins().length, "the manifest must declare headless bins").toBeGreaterThanOrEqual(4);
    expect(built).toEqual(headlessBins());
  });

  it("a workflow step runs the headless tests, not only the headless build", () => {
    const stepScripts = [...ci.matchAll(/run:\s*bun run (\S+)/g)].map((match) => match[1]);
    const commands: string[] = [];
    for (const name of stepScripts) {
      const script = pkg.scripts[name] ?? "";
      commands.push(script);
      // A step may go through a wrapper that owns the cargo argv.
      if (/^\s*node scripts\/check-headless-tests\.mjs\b/.test(script)) {
        commands.push(`cargo ${BUILD_CARGO_ARGS.join(" ")}`);
        commands.push(`cargo ${CARGO_ARGS.join(" ")}`);
      }
    }
    commands.push(...ci.split("\n").filter((line) => /cargo test/.test(line)));
    const buildsHeadless = commands.some(
      (line) => line.includes("cargo build") && line.includes("--no-default-features"),
    );
    const runsHeadlessTests = commands.some(
      (line) =>
        line.includes("crates/waylode-headless-tests/Cargo.toml") &&
        /--test\s+trust_cli_process/.test(line),
    );
    expect(buildsHeadless, "no ci.yml step builds the headless binaries with --no-default-features").toBe(true);
    expect(
      runsHeadlessTests,
      "no ci.yml step runs trust_cli_process from crates/waylode-headless-tests/Cargo.toml",
    ).toBe(true);
  });

  it("mcp:install passes --no-default-features so local headless installs skip GUI crates", () => {
    const script = pkg.scripts["mcp:install"];
    expect(script, "mcp:install must exist").toBeDefined();
    expect(script).toContain("--no-default-features");
    expect(script).toContain("--bin waylode-mcp");
    expect(script).toContain("--bin waylode-hook");
    expect(script).toContain("--locked");
  });

  it("the standalone headless test crate declares and resolves no GUI crates in any table", () => {
    const headlessCargo = readFileSync(
      path.join(REPO_ROOT, "crates", "waylode-headless-tests", "Cargo.toml"),
      "utf8",
    );
    const headlessLock = readFileSync(
      path.join(REPO_ROOT, "crates", "waylode-headless-tests", "Cargo.lock"),
      "utf8",
    );
    const nonComments = headlessCargo
      .split("\n")
      .filter((line) => !line.trim().startsWith("#"))
      .join("\n");
    const lockedPackages = new Set(
      [...headlessLock.matchAll(/^\[\[package\]\]\r?\nname = "([^"]+)"/gm)].map((m) => m[1]),
    );
    expect(lockedPackages.size, "crates/waylode-headless-tests/Cargo.lock must list resolved packages").toBeGreaterThan(0);
    expect(nonComments).toMatch(
      /waylode\s*=\s*\{[^}]*path\s*=\s*"\.\.\/\.\.\/src-tauri"[^}]*default-features\s*=\s*false/,
    );
    for (const crate of [...GUI_CRATES, "tao", "gtk", "webkit2gtk", "webkit2gtk-sys", "gtk-sys"]) {
      const escaped = crate.replace(/-/g, "[-]");
      expect(
        nonComments,
        `crates/waylode-headless-tests/Cargo.toml must not declare ${crate}`,
      ).not.toMatch(new RegExp(`(^\\s*${escaped}\\s*=|\\bpackage\\s*=\\s*"${escaped}")`, "m"));
      expect(
        lockedPackages.has(crate),
        `crates/waylode-headless-tests/Cargo.lock must not resolve ${crate}`,
      ).toBe(false);
    }
  });

  it("a dedicated GTK-free Linux CI job and the Windows rust-lint step run check:headless and check:headless-tests", () => {
    const script = readFileSync(path.join(REPO_ROOT, "scripts", "check-headless-tests.mjs"), "utf8");
    expect(script).toContain("--no-default-features");
    expect(script).toContain("crates/waylode-headless-tests/Cargo.toml");
    expect(script).toContain("headless_build::");
    expect(ci).toMatch(/name: Headless Tests\s+if: \$\{\{ !cancelled\(\) && runner\.os == 'Windows' \}\}\s+run: bun run check:headless-tests/);

    const jobBlock = /\n  rust-headless:\n([\s\S]*?)(?=\n  [a-z][a-z-]*:\n|$)/.exec(ci)?.[1] ?? "";
    expect(jobBlock, "ci.yml must define a dedicated rust-headless job").not.toBe("");
    expect(jobBlock).toMatch(/runs-on:\s*ubuntu-latest/);
    expect(jobBlock).toMatch(/run:\s*bun run check:headless\b/);
    expect(jobBlock).toMatch(/run:\s*bun run check:headless-tests\b/);
    expect(jobBlock).not.toMatch(/libgtk-3-dev|libwebkit2gtk-4\.1-dev|apt-get install/);
  });
});
