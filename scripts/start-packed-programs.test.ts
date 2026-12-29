// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";

const SCRIPT = fileURLToPath(new URL("./start-packed-programs.sh", import.meta.url));
const made: string[] = [];
afterEach(() => made.splice(0).forEach((dir) => rmSync(dir, { recursive: true, force: true })));

/** A stage folder of stand-in programs, and a `file` that says `kind` of each. */
function run(programs: Record<string, string>, target: string, kind = "ELF, static-pie linked") {
  const dir = mkdtempSync(path.join(tmpdir(), "packed-"));
  made.push(dir);
  for (const [name, body] of Object.entries({ ...programs, file: `echo "${kind}"` })) {
    writeFileSync(path.join(dir, name), `#!/bin/sh\n${body}\n`);
    chmodSync(path.join(dir, name), 0o755);
  }
  return spawnSync("bash", [SCRIPT, dir, target, ...Object.keys(programs)], {
    encoding: "utf8",
    env: { ...process.env, PATH: `${dir}:${process.env.PATH}` },
    timeout: 30_000,
  });
}

describe.skipIf(process.platform === "win32")("start-packed-programs.sh", () => {
  const good = 'test "$1" = --version';

  it("starts every program with its version call", () => {
    expect(run({ wl: good, devmap: good }, "x86_64-unknown-linux-musl").status).toBe(0);
    expect(run({ wl: good, devmap: "exit 3" }, "x86_64-unknown-linux-musl").status).not.toBe(0);
  });

  it("refuses a musl program that needs a loader, though it starts here", () => {
    for (const kind of ["ELF, dynamically linked, interpreter /lib/ld-musl-x86_64.so.1", "ELF, static-pie linked, interpreter /lib/ld"]) {
      const result = run({ wl: good }, "aarch64-unknown-linux-musl", kind);
      expect(result.status, kind).toBe(1);
      expect(result.stdout).toContain("not statically linked");
    }
  });

  it("says which programs it did not start, and starts the bridge without a version call", () => {
    const result = run({ "manvi-desktop": "exit 9", "manvi-proxy-bridge": "exit 2" }, "x86_64-unknown-linux-musl");
    expect(result.status, result.stdout).toBe(0);
    expect(result.stdout).toContain("manvi-desktop was NOT started");
    expect(run({ "manvi-proxy-bridge": "exit 127" }, "x86_64-unknown-linux-musl").status).toBe(1);
  });

  it("is what both headless jobs run on their stage folder before they pack it", () => {
    const release = readFileSync(new URL("../.github/workflows/release.yml", import.meta.url), "utf8");
    const calls = [...release.matchAll(/bash scripts\/start-packed-programs\.sh "\$STAGE_DIR" "\$TARGET" .*\n\s+ASSET="waylode-(cli|suite)-/g)];
    expect(calls.map((call) => call[1])).toEqual(["cli", "suite"]);
  });
});
