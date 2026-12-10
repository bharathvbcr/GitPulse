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
];

/** Crates that exist only for opt-in desktop tests (`gui-test`). */
const GUI_TEST_CRATES = ["tao", "gtk"];

/** Desktop crates forbidden from any `[dev-dependencies]` or target-scoped `dev-dependencies` table. */
const FORBIDDEN_DEV_GUI_CRATES = ["tauri", "tao", "wry", "gtk", "webkit2gtk"];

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

/** Every dependency entry for `crate`, across all `dependencies` / `build-dependencies` tables (excluding `dev-dependencies`). */
function dependencyEntries(crate: string, manifest = cargo): string[] {
  const out: string[] = [];
  const lines = manifest.split("\n");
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

/** Forbidden GUI crates found in `[dev-dependencies]` or any `[target.*.dev-dependencies]` table. */
export function devDependencyGuiCrates(manifest: string, forbidden: readonly string[] = FORBIDDEN_DEV_GUI_CRATES): string[] {
  const found: string[] = [];
  const lines = manifest.split("\n");
  let section = "";
  for (const raw of lines) {
    const line = raw.trim();
    if (line.startsWith("#")) continue;
    const header = /^\[(.+)\]$/.exec(line);
    if (header) {
      section = header[1];
      continue;
    }
    if (!/(^|\.)dev-dependencies$/.test(section)) continue;
    for (const crate of forbidden) {
      if (new RegExp(`^${crate.replace(/-/g, "[-]")}\\s*=`).test(line)) {
        found.push(`[${section}] ${crate}`);
      }
    }
  }
  return found;
}

describe("the gui feature owns every GUI-only crate", () => {
  const features = table("features");
  const guiList = /^\s*gui\s*=\s*\[([^\]]*)\]/ms.exec(features)?.[1] ?? "";
  const guiTestList = /^\s*gui-test\s*=\s*\[([^\]]*)\]/ms.exec(features)?.[1] ?? "";

  it("is on by default, and default never enables gui-test", () => {
    expect(features).toMatch(/^\s*default\s*=\s*\[[^\]]*"gui"/m);
    const defaultList = /^\s*default\s*=\s*\[([^\]]*)\]/ms.exec(features)?.[1] ?? "";
    expect(defaultList).not.toContain('"gui-test"');
  });

  it("exposes gui-test as an opt-in feature enabling gui, tauri/test, tao, wry, and gtk", () => {
    for (const item of ['"gui"', '"tauri/test"', '"dep:tao"', '"dep:wry"', '"dep:gtk"']) {
      expect(guiTestList, `gui-test must include ${item}`).toContain(item);
    }
  });

  for (const crate of GUI_CRATES) {
    it(`${crate} is optional and listed only under desktop features`, () => {
      const entries = dependencyEntries(crate);
      expect(entries.length, `${crate} must be declared`).toBeGreaterThan(0);
      for (const entry of entries) {
        expect(entry, `${crate} must be optional`).toMatch(/optional\s*=\s*true/);
      }
      expect(guiList, `${crate} must be enabled by the gui feature`).toContain(`"dep:${crate}"`);
      // No feature outside gui / gui-test may switch it on: that would resurrect it headless.
      const others = features
        .replace(/^\s*gui\s*=\s*\[[^\]]*\]/ms, "")
        .replace(/^\s*gui-test\s*=\s*\[[^\]]*\]/ms, "");
      expect(others).not.toContain(`dep:${crate}`);
    });
  }

  for (const crate of GUI_TEST_CRATES) {
    it(`${crate} is optional and enabled only by gui-test`, () => {
      const entries = dependencyEntries(crate);
      expect(entries.length, `${crate} must be declared`).toBeGreaterThan(0);
      for (const entry of entries) {
        expect(entry, `${crate} must be optional`).toMatch(/optional\s*=\s*true/);
      }
      expect(guiTestList, `${crate} must be enabled by gui-test`).toContain(`"dep:${crate}"`);
      expect(guiList, `${crate} must not be enabled by production gui`).not.toContain(`"dep:${crate}"`);
      const others = features.replace(/^\s*gui-test\s*=\s*\[[^\]]*\]/ms, "");
      expect(others).not.toContain(`dep:${crate}`);
    });
  }

  it("forbids desktop crates in [dev-dependencies] and target-scoped dev-dependencies", () => {
    expect(devDependencyGuiCrates(cargo)).toEqual([]);
    // Self-test: prove a desktop crate added to either table fails the contract.
    for (const crate of FORBIDDEN_DEV_GUI_CRATES) {
      expect(
        devDependencyGuiCrates(`[dev-dependencies]\n${crate} = "1"\n`),
        `must catch ${crate} in [dev-dependencies]`,
      ).toEqual([`[dev-dependencies] ${crate}`]);
      expect(
        devDependencyGuiCrates(`[target.'cfg(target_os = "linux")'.dev-dependencies]\n${crate} = "1"\n`),
        `must catch ${crate} in target-scoped dev-dependencies`,
      ).toEqual([`[target.'cfg(target_os = "linux")'.dev-dependencies] ${crate}`]);
    }
  });

  it("keeps the GUI binary, webview_regressions example, and every desktop test behind gui / gui-test", () => {
    const bin = /\[\[bin\]\]\s*name = "waylode"\s*path = "src\/main\.rs"([\s\S]*?)(?=\n\[|$)/.exec(cargo)?.[1] ?? "";
    expect(bin).toMatch(/required-features\s*=\s*\["gui"\]/);
    const example =
      /\[\[example\]\]\s*name = "webview_regressions"\s*path = "examples\/webview_regressions\.rs"([\s\S]*?)(?=\n\[|$)/.exec(cargo)?.[1] ?? "";
    expect(example).toMatch(/required-features\s*=\s*\["gui-test"\]/);
  });

  it("gates every integration test and bench that names Tauri, GTK, TAO, WRY, or a gui-only module", () => {
    const guiOnly =
      /(^|[^"\w])(tauri::|use tauri|tauri_plugin|gtk::|use gtk|tao::|use tao|wry::|use wry|waylode_lib::(commands|mavi|native_rendering|host_platform|desktop|context|run\b))|quiet_app/;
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
        if (!/required-features\s*=\s*\["gui(?:-test)?"\]/.test(block)) missing.push(`${dir}/${file}`);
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
      if (/node scripts\/check-headless-tests\.mjs/.test(script)) {
        commands.push(`cargo ${CARGO_ARGS.join(" ")}`);
      }
    }
    commands.push(...ci.split("\n").filter((line) => /cargo test/.test(line)));
    const runs = commands.some((line) => line.includes("--no-default-features") && /--test\s+trust_cli_process/.test(line));
    expect(runs, "no ci.yml step combines --no-default-features with --test trust_cli_process").toBe(true);
  });

  it("runs Headless Build Check and Headless Tests in a dedicated GTK-free Linux CI job", () => {
    const script = readFileSync(path.join(REPO_ROOT, "scripts", "check-headless-tests.mjs"), "utf8");
    expect(script).toContain("--no-default-features");
    expect(script).toContain("headless_build::");
    const headlessJob = /\n  rust-headless:\n([\s\S]*?)(?=\n  [a-z][a-z-]*:\n|$)/.exec(ci)?.[1] ?? "";
    expect(headlessJob, "ci.yml must define a dedicated rust-headless job").not.toBe("");
    expect(headlessJob).toContain("runs-on: ubuntu-latest");
    expect(headlessJob).not.toContain("libgtk-3-dev");
    expect(headlessJob).not.toContain("libwebkit2gtk-4.1-dev");
    expect(headlessJob).toMatch(/name: Headless Build Check\s+if: \$\{\{ !cancelled\(\) \}\}\s+run: bun run check:headless/);
    expect(headlessJob).toMatch(/name: Headless Tests\s+if: \$\{\{ !cancelled\(\) \}\}\s+run: bun run check:headless-tests/);
  });
});
