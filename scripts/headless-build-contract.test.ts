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

  it("leaves the four headless binaries free of required-features", () => {
    for (const name of ["wayloded", "waylode-mcp", "waylode-hook", "waylode-ptyd"]) {
      const block = new RegExp(`\\[\\[bin\\]\\]\\s*name = "${name}"\\s*path = "[^"]+"([\\s\\S]*?)(?=\\n\\[|$)`).exec(cargo)?.[1];
      expect(block, `${name} bin entry`).toBeDefined();
      expect(block).not.toContain("required-features");
    }
  });
});

/**
 * Headless stand-in files (`*_headless.rs`) were eliminated in favor of clean
 * module boundaries and trait/hook abstractions so headless and GUI builds
 * compile the same source files without cfg-divergent stubs.
 */
describe("headless builds avoid *_headless.rs stand-in files", () => {
  const src = path.join(REPO_ROOT, "src-tauri", "src");

  function findHeadlessStandIns(dir: string, rel = ""): string[] {
    const found: string[] = [];
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const nextRel = rel ? `${rel}/${entry.name}` : entry.name;
      if (entry.isDirectory()) {
        found.push(...findHeadlessStandIns(path.join(dir, entry.name), nextRel));
      } else if (entry.name.endsWith("_headless.rs")) {
        found.push(nextRel);
      }
    }
    return found.sort();
  }

  it("contains zero *_headless.rs stand-in files under src-tauri/src", () => {
    expect(findHeadlessStandIns(src)).toEqual([]);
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
