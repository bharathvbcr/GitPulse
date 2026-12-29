// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// The sign-macos job's own lines, taken out of sign-installers.yml and run on
// stand-in programs with an ad-hoc signature.

import { spawnSync } from "node:child_process";
import { chmodSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { gunzipSync } from "node:zlib";
import { afterEach, describe, expect, it } from "vitest";
import { parseWorkflowYaml } from "./check-workflows.mjs";

const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");

function signStep(): string {
  const at = (node: unknown, key: string) => (node instanceof Map ? node.get(key) : undefined);
  const text = (node: unknown) => (node as { value?: string } | undefined)?.value?.trim();
  const job = at(at(parseWorkflowYaml(read("../.github/workflows/sign-installers.yml")), "jobs"), "sign-macos");
  const step = (at(job, "steps") as unknown[]).find(
    (candidate) => text(at(candidate, "name")) === "Sign, Package (.pkg) & Notarize macOS Installers",
  );
  expect(text(at(step, "shell"))).toBe("bash");
  return (at(step, "run") as { value: string }).value;
}

/** The lines from the first one holding `from` through the next one holding `to`. */
function lines(script: string, from: string, to: string): string {
  const all = script.split("\n");
  const start = all.findIndex((line) => line.includes(from));
  const end = all.findIndex((line, index) => index >= start && line.includes(to));
  expect(start, `no line with ${from}`).toBeGreaterThanOrEqual(0);
  expect(end, `no line with ${to} after ${from}`).toBeGreaterThanOrEqual(start);
  return all.slice(start, end + 1).join("\n");
}

const signing = () => lines(signStep(), 'find "$APP_PATH/Contents/MacOS"', "codesign --verify --deep --strict");
const archiving = () => lines(signStep(), 'tar -czf "$OUT_DIR/$TAR_NAME"', 'tar -czf "$OUT_DIR/$TAR_NAME"');

const MAIN = (JSON.parse(read("../src-tauri/tauri.conf.json")) as { mainBinaryName: string }).mainBinaryName;
const BINARIES = [...read("../src-tauri/Cargo.toml").matchAll(/^\[\[bin\]\]\nname = "([^"]+)"/gm)].map((m) => m[1]);
const HELPERS = BINARIES.filter((name) => name !== MAIN);

/** Every header name in a tar: bsdtar's own listing folds ._ entries away. */
function entryNames(tar: Buffer): string[] {
  const names: string[] = [];
  for (let at = 0; at + 512 <= tar.length && tar[at] !== 0; ) {
    names.push(tar.toString("utf8", at, at + 100).replace(/\0.*$/s, ""));
    const size = parseInt(tar.toString("ascii", at + 124, at + 136).trim() || "0", 8);
    at += 512 + Math.ceil(size / 512) * 512;
  }
  return names;
}

const scratch: string[] = [];
afterEach(() => {
  for (const dir of scratch.splice(0)) rmSync(dir, { recursive: true, force: true });
});
function temporary(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "waylode-sign-test-"));
  scratch.push(dir);
  return dir;
}

/** The job's shell: GitHub runs `shell: bash` this way. */
const bash = (script: string, env: Record<string, string>) =>
  spawnSync("/bin/bash", ["--noprofile", "--norc", "-eo", "pipefail", "-c", `set -euo pipefail\n${script}`], {
    encoding: "utf8",
    // bsdtar leaves ._ entries out whenever COPYFILE_DISABLE is set, even to nothing.
    env: { ...process.env, COPYFILE_DISABLE: undefined, ...env },
    timeout: 60_000,
  });

it("leaves the main program out of the helper signing loop", () => {
  expect(HELPERS.length).toBeGreaterThan(0);
  expect(signing().split("\n")[0]).toContain(` ! -name ${MAIN} `);
});

it("keeps AppleDouble files out of the signed app archive", () => {
  expect(archiving().trim()).toMatch(/^COPYFILE_DISABLE=1 tar /);
});

// codesign, BSD find and BSD tar's copyfile are macOS only.
describe.runIf(process.platform === "darwin")("the sign-macos lines on stand-in programs", () => {
  it("signs every helper, never the main program on its own, and the bundle verifies", { timeout: 90_000 }, () => {
    const dir = temporary();
    const app = path.join(dir, "Waylode.app");
    const macos = path.join(app, "Contents", "MacOS");
    mkdirSync(macos, { recursive: true });
    writeFileSync(
      path.join(app, "Contents", "Info.plist"),
      `<?xml version="1.0" encoding="UTF-8"?>\n<plist version="1.0"><dict><key>CFBundleExecutable</key><string>${MAIN}</string><key>CFBundleIdentifier</key><string>dev.vbcr.waylode.stand-in</string><key>CFBundlePackageType</key><string>APPL</string></dict></plist>\n`,
    );
    for (const name of BINARIES) {
      const file = path.join(macos, name);
      copyFileSync("/usr/bin/true", file);
      chmodSync(file, 0o755);
      expect(spawnSync("/usr/bin/codesign", ["--remove-signature", file]).status).toBe(0);
    }
    const log = path.join(dir, "signed.log");
    // Records each signing target, then runs the real codesign. An ad-hoc
    // signature asks no timestamp server.
    const wrapper = `codesign() {
      local args=() last
      for last in "$@"; do [ "$last" = "--timestamp" ] || args+=("$last"); done
      if [ "$1" != "--verify" ]; then printf '%s\\n' "$last" >> "$SIGN_LOG"; fi
      /usr/bin/codesign "\${args[@]}"
    }\n`;
    const result = bash(wrapper + signing(), { APP_PATH: app, APPLE_SIGNING_IDENTITY: "-", SIGN_LOG: log });
    expect(result.stderr).not.toContain("is not signed at all");
    expect(result.status, result.stderr).toBe(0);
    const signed = readFileSync(log, "utf8").trim().split("\n");
    expect(signed.slice(0, -1).map((file) => path.basename(file)).sort()).toEqual([...HELPERS].sort());
    expect(signed.at(-1)).toBe(app);
  });

  it("archives a file with an extended attribute without a ._ entry", () => {
    const dir = temporary();
    const work = path.join(dir, "work");
    const out = path.join(dir, "out");
    mkdirSync(path.join(work, "Waylode.app"), { recursive: true });
    mkdirSync(out);
    const file = path.join(work, "Waylode.app", "file");
    writeFileSync(file, "stand-in");
    expect(spawnSync("/usr/bin/xattr", ["-w", "dev.vbcr.stand-in", "1", file]).status).toBe(0);
    const result = bash(archiving(), { OUT_DIR: out, WORK_DIR: work, TAR_NAME: "app.tar.gz" });
    expect(result.status, result.stderr).toBe(0);
    const names = entryNames(gunzipSync(readFileSync(path.join(out, "app.tar.gz"))));
    expect(names).toContain("Waylode.app/file");
    expect(names.filter((name) => path.basename(name).startsWith("._"))).toEqual([]);
  });
});
