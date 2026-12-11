/**
 * Headless Cargo workspace contract: `waylode-core` (library plus `wayloded`,
 * `waylode-mcp`, `waylode-hook`, and `waylode-ptyd`) must have ZERO desktop or
 * GUI crates in any dependency section (`[dependencies]`, `[build-dependencies]`,
 * `[dev-dependencies]`, or target-specific tables), and must be verified on a
 * GTK/WebKit-free Linux CI job and container stage.
 */
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { CARGO_ARGS } from "./check-headless-tests.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const workspaceCargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "Cargo.toml"), "utf8");
const coreCargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "waylode-core", "Cargo.toml"), "utf8");
const desktopCargo = readFileSync(path.join(REPO_ROOT, "src-tauri", "waylode-desktop", "Cargo.toml"), "utf8");
const coreBuildRs = readFileSync(path.join(REPO_ROOT, "src-tauri", "waylode-core", "build.rs"), "utf8");

/** Crates that exist exclusively for the desktop shell and must never appear in waylode-core. */
const GUI_CRATES = [
  "tauri",
  "tauri-build",
  "tao",
  "wry",
  "rfd",
  "gtk",
  "webkit2gtk",
  "tauri-plugin-opener",
  "tauri-plugin-autostart",
  "tauri-plugin-single-instance",
];

/** Every dependency entry for `crate`, across ALL dependency tables including dev and build. */
function allDependencyEntries(manifest: string, crate: string): string[] {
  const out: string[] = [];
  const lines = manifest.split("\n");
  let section = "";
  for (let i = 0; i < lines.length; i += 1) {
    const header = /^\s*\[(.+)\]\s*$/.exec(lines[i]);
    if (header) {
      section = header[1];
      continue;
    }
    if (!/(^|\.)(build-|dev-)?dependencies$/.test(section)) continue;
    const entry = new RegExp(`^\\s*${crate.replace(/-/g, "[-]")}\\s*=\\s*(.*)$`).exec(lines[i]);
    if (!entry) continue;
    let text = entry[1];
    let depth = (text.match(/[{[]/g) ?? []).length - (text.match(/[}\]]/g) ?? []).length;
    while (depth > 0 && i + 1 < lines.length) {
      i += 1;
      text += lines[i];
      depth += (lines[i].match(/[{[]/g) ?? []).length - (lines[i].match(/[}\]]/g) ?? []).length;
    }
    out.push(`[${section}] ${crate} = ${text}`);
  }
  return out;
}

describe("src-tauri Cargo workspace splits waylode-core and waylode-desktop", () => {
  it("declares a Cargo workspace with waylode-core, waylode-desktop, and root patches", () => {
    expect(workspaceCargo).toMatch(/^\s*\[workspace\]/m);
    expect(workspaceCargo).toContain('"waylode-core"');
    expect(workspaceCargo).toContain('"waylode-desktop"');
    expect(workspaceCargo).toMatch(/^\s*\[patch\.crates-io\]/m);
  });

  for (const crate of GUI_CRATES) {
    it(`waylode-core/Cargo.toml has zero ${crate} entries in any dependency section`, () => {
      expect(allDependencyEntries(coreCargo, crate)).toEqual([]);
    });
  }

  it("waylode-desktop/Cargo.toml exclusively owns the desktop crates and waylode binary", () => {
    for (const crate of ["tauri", "tauri-build", "tao", "wry", "rfd", "gtk"]) {
      expect(
        allDependencyEntries(desktopCargo, crate).length,
        `${crate} must be declared in waylode-desktop/Cargo.toml`,
      ).toBeGreaterThan(0);
    }
    expect(desktopCargo).toMatch(/\[\[bin\]\]\s*name = "waylode"\s*path = "\.\.\/src\/main\.rs"/);
  });

  it("waylode-core/Cargo.toml declares the four headless binaries", () => {
    for (const name of ["wayloded", "waylode-mcp", "waylode-hook", "waylode-ptyd"]) {
      expect(coreCargo).toMatch(new RegExp(`\\[\\[bin\\]\\]\\s*name = "${name}"`));
    }
  });

  it("waylode-core/build.rs never invokes tauri_build", () => {
    expect(coreBuildRs).not.toContain("tauri_build");
  });
});

describe("trait boundaries replace *_headless.rs stand-in modules", () => {
  const src = path.join(REPO_ROOT, "src-tauri", "src");

  for (const removed of [
    "desktop_headless.rs",
    "workbench/notifications_headless.rs",
    "workbench/external_changes_headless.rs",
  ]) {
    it(`${removed} has been removed in favor of host.rs traits`, () => {
      expect(existsSync(path.join(src, removed))).toBe(false);
    });
  }

  it("host.rs defines DesktopHost, NotificationBridge, and ExternalChangesHost", () => {
    const hostRs = readFileSync(path.join(src, "host.rs"), "utf8");
    expect(hostRs).toContain("pub trait DesktopHost");
    expect(hostRs).toContain("pub trait NotificationBridge");
    expect(hostRs).toContain("pub trait ExternalChangesHost");
  });
});

describe("headless CI job, scripts, and container stage verify GTK-free Linux", () => {
  const pkg = JSON.parse(readFileSync(path.join(REPO_ROOT, "package.json"), "utf8")) as {
    scripts: Record<string, string>;
  };
  const ci = readFileSync(path.join(REPO_ROOT, ".github", "workflows", "ci.yml"), "utf8");
  const containerfile = readFileSync(path.join(REPO_ROOT, "Containerfile.linux-test"), "utf8");

  it("check:headless checks -p waylode-core --all-targets with --locked", () => {
    const script = pkg.scripts["check:headless"];
    expect(script).toBeDefined();
    expect(script).toContain("-p waylode-core");
    expect(script).toContain("--locked");
    expect(script).toContain("--all-targets");
  });

  it("check-headless-tests.mjs tests -p waylode-core including --lib and integration tests", () => {
    const joined = CARGO_ARGS.join(" ");
    expect(joined).toContain("-p waylode-core");
    expect(joined).toContain("--lib");
    expect(joined).toContain("--test trust_cli_process");
    expect(joined).toContain("--test headless_wiring_process");
    expect(joined).toContain("--test mcp_stdio");
  });

  it("ci.yml has a dedicated GTK-free rust-headless-linux job without GTK3 or WebKit2GTK", () => {
    const start = ci.indexOf("  rust-headless-linux:");
    expect(start, "ci.yml must define rust-headless-linux").toBeGreaterThan(-1);
    const nextJob = ci.indexOf("\n  rust-lint:", start);
    const jobBlock = nextJob > start ? ci.slice(start, nextJob) : ci.slice(start);
    expect(jobBlock).not.toContain("libgtk-3-dev");
    expect(jobBlock).not.toContain("libwebkit2gtk-4.1-dev");
    expect(jobBlock).toContain("bun run check:headless");
    expect(jobBlock).toContain("bun run check:headless-tests");
  });

  it("Containerfile.linux-test defines a GTK-free headless stage before desktop", () => {
    const headlessStart = containerfile.indexOf("AS headless");
    const desktopStart = containerfile.indexOf("AS desktop");
    expect(headlessStart).toBeGreaterThan(-1);
    expect(desktopStart).toBeGreaterThan(headlessStart);
    const headlessStage = containerfile.slice(headlessStart, desktopStart);
    expect(headlessStage).not.toContain("libgtk-3-dev");
    expect(headlessStage).not.toContain("libwebkit2gtk-4.1-dev");
  });
});
