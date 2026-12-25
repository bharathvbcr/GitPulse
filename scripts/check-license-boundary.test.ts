// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SCRIPT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "check-license-boundary.sh");
const PROP_ID = ["LicenseRef", "Waylode", "Proprietary"].join("-");
const SPDX_KEY = ["SPDX", "License", "Identifier"].join("-");

describe("check-license-boundary.sh", () => {
  it("passes on a clean tree containing only MIT OR Apache-2.0 annotations", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-boundary-pass-"));
    try {
      mkdirSync(path.join(dir, "src"), { recursive: true });
      writeFileSync(
        path.join(dir, "src", "clean.rs"),
        `// ${SPDX_KEY}: MIT OR Apache-2.0\npub fn ok() {}\n`,
      );
      const res = spawnSync("bash", [SCRIPT, "--root", dir], { encoding: "utf8" });
      expect(res.status).toBe(0);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("rejects a source file annotated with the proprietary Labs license", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-boundary-fail-"));
    try {
      mkdirSync(path.join(dir, "src"), { recursive: true });
      writeFileSync(
        path.join(dir, "src", "leaked.rs"),
        `// ${SPDX_KEY}: ${PROP_ID}\npub fn secret() {}\n`,
      );
      const res = spawnSync("bash", [SCRIPT, "--root", dir], { encoding: "utf8" });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain("FORBIDDEN proprietary SPDX annotation in: src/leaked.rs");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("rejects a REUSE.toml entry or LICENSES file referencing the proprietary Labs license", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-boundary-toml-"));
    try {
      mkdirSync(path.join(dir, "LICENSES"), { recursive: true });
      writeFileSync(path.join(dir, "LICENSES", `${PROP_ID}.txt`), "Proprietary\n");
      writeFileSync(path.join(dir, "REUSE.toml"), `${SPDX_KEY} = "${PROP_ID}"\n`);
      const res = spawnSync("bash", [SCRIPT, "--root", dir], { encoding: "utf8" });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain(`FORBIDDEN proprietary license file: LICENSES/${PROP_ID}.txt`);
      expect(res.stderr).toContain("FORBIDDEN proprietary SPDX annotation in: REUSE.toml");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("rejects every proprietary Waylode license id, in SPDX headers, manifests and LICENSES", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-boundary-variant-"));
    const variant = ["LicenseRef", "Waylode", "Labs", "Proprietary"].join("-");
    try {
      mkdirSync(path.join(dir, "LICENSES"), { recursive: true });
      writeFileSync(path.join(dir, "LICENSES", `${variant}.txt`), "Proprietary\n");
      writeFileSync(path.join(dir, "leaked.rs"), `// ${SPDX_KEY}: ${variant}\n`);
      writeFileSync(path.join(dir, "Cargo.toml"), `[package]\nlicense = "${variant}"\n`);
      writeFileSync(path.join(dir, "package.json"), `{\n  "license": "${variant}"\n}\n`);
      const res = spawnSync("bash", [SCRIPT, "--root", dir], { encoding: "utf8" });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain(`FORBIDDEN proprietary license file: LICENSES/${variant}.txt`);
      for (const rel of ["leaked.rs", "Cargo.toml", "package.json"]) {
        expect(res.stderr).toContain(`FORBIDDEN proprietary SPDX annotation in: ${rel}`);
      }
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
