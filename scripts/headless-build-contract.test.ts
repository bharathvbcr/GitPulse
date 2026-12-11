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
import { CARGO_ARGS } from "./check-headless-tests.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const cargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
const worktreeCargo = readFileSync(path.join(REPO_ROOT, "crates", "waylode-worktree", "Cargo.toml"), "utf8");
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
];

/** Optional non-core subsystems gated behind dedicated features enabled by `gui`. */
const SUBSYSTEM_FEATURES: Record<string, string[]> = {
  "desktop-extras": ["markdev-html", "markdev-highlight", "markdev-vault", "syntect"],
  pty: ["portable-pty", "vt100"],
  relay: ["tokio-tungstenite", "rustls", "rustls-native-certs", "reqwest"],
  "ingest-js": ["tree-sitter", "tree-sitter-javascript"],
};

/** Headless binaries and the minimal feature slice each one requires. */
const HEADLESS_BIN_FEATURES: Record<string, string[]> = {
  wayloded: ["relay", "ingest-js"],
  "waylode-mcp": ["pty"],
  "waylode-hook": ["pty"],
  "waylode-ptyd": ["pty"],
};

/** The text of one `[table]`, comments dropped, up to the next table header. */
function table(name: string, manifest = cargo): string {
  const header = `[${name}]`;
  const start = manifest.split("\n").findIndex((line) => line.trim() === header);
  if (start < 0) return "";
  const body: string[] = [];
  for (const line of manifest.split("\n").slice(start + 1)) {
    if (/^\s*\[/.test(line)) break;
    if (!line.trim().startsWith("#")) body.push(line);
  }
  return body.join("\n");
}

/** Parse a feature's array literal from a `[features]` table body. */
function featureList(featuresTable: string, feature: string): string {
  const escaped = feature.replace(/-/g, "[-]");
  return new RegExp(`^\\s*${escaped}\\s*=\\s*\\[([^\\]]*)\\]`, "ms").exec(featuresTable)?.[1] ?? "";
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
    const guiOnly =
      /(^|[^"\w])(tauri::|use tauri|tauri_plugin|waylode_lib::(commands|mavi|native_rendering|host_platform|desktop|context|run\b))|quiet_app/;
    const missing: string[] = [];
    for (const [dir, kind] of [
      ["tests", "test"],
      ["benches", "bench"],
    ] as const) {
      const base = path.join(REPO_ROOT, "src-tauri", dir);
      for (const file of readdirSync(base).filter((name) => name.endsWith(".rs"))) {
        if (!guiOnly.test(readFileSync(path.join(base, file), "utf8"))) continue;
        const name = file.replace(/\.rs$/, "");
        const block = new RegExp(`\\[\\[${kind}\\]\\]\\s*name = "${name}"([\\s\\S]*?)(?=\\n\\[|$)`).exec(cargo)?.[1] ?? "";
        if (!/required-features\s*=\s*\["gui"\]/.test(block)) missing.push(`${dir}/${file}`);
      }
    }
    expect(missing).toEqual([]);
  });

  it("declares only minimal non-gui required-features on each headless binary", () => {
    for (const [name, expected] of Object.entries(HEADLESS_BIN_FEATURES)) {
      const block = new RegExp(`\\[\\[bin\\]\\]\\s*name = "${name}"\\s*path = "[^"]+"([\\s\\S]*?)(?=\\n\\[|$)`).exec(cargo)?.[1];
      expect(block, `${name} bin entry`).toBeDefined();
      const req = /required-features\s*=\s*\[([^\]]*)\]/.exec(block ?? "")?.[1] ?? "";
      const parsed = [...req.matchAll(/"([^"]+)"/g)].map((m) => m[1]);
      expect(parsed, `${name} required-features`).toEqual(expected);
      expect(parsed).not.toContain("gui");
      expect(parsed).not.toContain("desktop-extras");
    }
  });
});

describe("optional subsystems stay behind their assigned Cargo features", () => {
  const features = table("features");
  const gui = featureList(features, "gui");

  for (const [feature, crates] of Object.entries(SUBSYSTEM_FEATURES)) {
    it(`gui enables ${feature}`, () => {
      expect(gui).toContain(`"${feature}"`);
    });

    for (const crate of crates) {
      it(`${crate} is optional and owned exclusively by ${feature}`, () => {
        const entries = dependencyEntries(crate);
        expect(entries.length, `${crate} must be declared`).toBeGreaterThan(0);
        for (const entry of entries) {
          expect(entry, `${crate} must be optional`).toMatch(/optional\s*=\s*true/);
        }
        const owner = featureList(features, feature);
        expect(owner, `${crate} must be enabled by ${feature}`).toContain(`"dep:${crate}"`);
        const escaped = feature.replace(/-/g, "[-]");
        const others = features.replace(new RegExp(`^\\s*${escaped}\\s*=\\s*\\[[^\\]]*\\]`, "ms"), "");
        expect(others, `${crate} must not be pulled in by any other feature`).not.toContain(`dep:${crate}`);
      });
    }
  }
});

describe("crates/waylode-worktree depends only on the minimal headless core", () => {
  it("disables default features on waylode and enables no optional features", () => {
    const deps = table("dependencies", worktreeCargo);
    const entry = /^\s*waylode\s*=\s*(\{[^\n]*\})/m.exec(deps)?.[1] ?? "";
    expect(entry, "waylode dependency entry").toMatch(/default-features\s*=\s*false/);
    expect(entry, "waylode dependency must not enable optional features").not.toMatch(/(^|[,{\s])features\s*=/);
  });

  it("carries no Tauri, GTK3, WRY, or tray patches", () => {
    const patches = table("patch.crates-io", worktreeCargo);
    const patchKeys = [...patches.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=/gm)].map((m) => m[1]);
    for (const banned of ["tauri", "wry", "tao", "muda", "gtk", "webkit", "libappindicator", "tray-icon"]) {
      for (const key of patchKeys) {
        expect(key, `patch.crates-io key ${key} must not match ${banned}`).not.toContain(banned);
      }
    }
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

  it("check:headless builds minimal core, every headless binary with its feature slice, and waylode-worktree, locked", () => {
    const script = pkg.scripts["check:headless"];
    expect(script, "check:headless must exist").toBeDefined();
    expect(script).toContain("--no-default-features");
    expect(script).toContain("--locked");
    expect(script).toContain("--no-default-features --lib");
    expect(script).toContain("--features pty --bin waylode-hook --bin waylode-mcp --bin waylode-ptyd");
    expect(script).toContain("--features relay,ingest-js --bin wayloded");
    expect(script).toContain("--manifest-path crates/waylode-worktree/Cargo.toml --locked");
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
      if (/node scripts\/check-headless-tests\.mjs/.test(script)) {
        commands.push(`cargo ${CARGO_ARGS.join(" ")}`);
      }
    }
    commands.push(...ci.split("\n").filter((line) => /cargo test/.test(line)));
    const runs = commands.some((line) => line.includes("--no-default-features") && /--test\s+trust_cli_process/.test(line));
    expect(runs, "no ci.yml step combines --no-default-features with --test trust_cli_process").toBe(true);
  });

  it("the Linux-only Headless Tests step runs a script that requires a headless test to have executed", () => {
    const script = readFileSync(path.join(REPO_ROOT, "scripts", "check-headless-tests.mjs"), "utf8");
    expect(script).toContain("--no-default-features");
    expect(script).toContain("headless_build::");
    expect(ci).toMatch(/name: Headless Tests\s+if: \$\{\{ !cancelled\(\) && runner\.os == 'Linux' \}\}\s+run: bun run check:headless-tests/);
  });
});
