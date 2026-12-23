// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { createHash } from "node:crypto";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { check, findSibling } from "./vendor-crates.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const CONTRACTS_DIR = path.join(REPO_ROOT, "contracts");
const DEVCOUNCIL_ROOT = process.env.GITPULSE_DEVCOUNCIL_ROOT ?? findSibling("DevCouncil", REPO_ROOT);
const DEVCOUNCIL_LAPPI_DIR = path.join(DEVCOUNCIL_ROOT, "protocols", "lappi");
const DEVCOUNCIL_DC_LAPPI_SRC = path.join(DEVCOUNCIL_ROOT, "rust", "dc-lappi", "src");
const VENDORED_DC_LAPPI_DIR = path.join(REPO_ROOT, "src-tauri", "vendored", "dc-lappi");
const VENDORED_DC_LAPPI_SRC = path.join(VENDORED_DC_LAPPI_DIR, "src");

const LAPPI_CONTRACT_MIRRORS: ReadonlyArray<{ local: string; canonical: string }> = [
  { local: "lappi.wire.schema.json", canonical: "wire.schema.json" },
  { local: "lappi.tasks.schema.json", canonical: "tasks.schema.json" },
  { local: "lappi.caller-record.schema.json", canonical: "caller-record.schema.json" },
  { local: "lappi.pr-triage.v1.schema.json", canonical: "pr-triage.v1.schema.json" },
  { local: "lappi.golden.v1.json", canonical: "golden.v1.json" },
];

function requireDevCouncilParity(): boolean {
  return process.env.GITPULSE_REQUIRE_DEVCOUNCIL_PARITY === "1";
}

function listRustSources(dir: string, prefix = ""): string[] {
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    const rel = prefix ? path.posix.join(prefix, entry.name) : entry.name;
    if (entry.isDirectory()) {
      out.push(...listRustSources(path.join(dir, entry.name), rel));
    } else if (entry.isFile()) {
      out.push(rel);
    }
  }
  return out;
}

function parseChecksums(text: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const rawLine of text.split("\n")) {
    const line = rawLine.trim();
    if (!line) continue;
    const match = /^([0-9a-f]{64})\s{2}(.+)$/.exec(line);
    if (!match) {
      throw new Error(`malformed CHECKSUMS line: ${JSON.stringify(rawLine)}`);
    }
    out.set(match[2], match[1]);
  }
  return out;
}

describe("mirrored Lappi contract bundle", () => {
  const checksums = parseChecksums(readFileSync(path.join(CONTRACTS_DIR, "CHECKSUMS"), "utf8"));

  it("fails loudly if DevCouncil parity is required but the sibling checkout is absent", () => {
    if (requireDevCouncilParity()) {
      expect(
        existsSync(DEVCOUNCIL_LAPPI_DIR),
        `GITPULSE_REQUIRE_DEVCOUNCIL_PARITY=1 set, but ${DEVCOUNCIL_LAPPI_DIR} is absent`,
      ).toBe(true);
    }
  });

  for (const { local, canonical } of LAPPI_CONTRACT_MIRRORS) {
    it(`contracts/${local} matches its SHA-256 digest in contracts/CHECKSUMS`, () => {
      const localPath = path.join(CONTRACTS_DIR, local);
      expect(existsSync(localPath), `missing mirrored contract ${localPath}`).toBe(true);
      const recorded = checksums.get(local);
      expect(recorded, `${local} is not recorded in contracts/CHECKSUMS`).toBeDefined();
      const actual = createHash("sha256").update(readFileSync(localPath)).digest("hex");
      expect(actual).toBe(recorded);
    });

    it(`contracts/${local} matches DevCouncil/protocols/lappi/${canonical} when sibling checkout is present`, () => {
      const canonicalPath = path.join(DEVCOUNCIL_LAPPI_DIR, canonical);
      if (!existsSync(canonicalPath)) {
        if (requireDevCouncilParity()) {
          throw new Error(`DevCouncil parity bypassed: missing ${canonicalPath}`);
        }
        return;
      }
      const localBytes = readFileSync(path.join(CONTRACTS_DIR, local), "utf8");
      const canonicalBytes = readFileSync(canonicalPath, "utf8");
      expect(
        localBytes,
        `contracts/${local} drifted from canonical DevCouncil/protocols/lappi/${canonical}`,
      ).toBe(canonicalBytes);
    });
  }

  it("vendored dc-lappi crate matches DevCouncil/rust/dc-lappi and fails when parity checks are bypassed", () => {
    expect(existsSync(path.join(VENDORED_DC_LAPPI_DIR, "Cargo.toml")), "missing vendored/dc-lappi/Cargo.toml").toBe(
      true,
    );
    expect(existsSync(VENDORED_DC_LAPPI_SRC), "missing vendored/dc-lappi/src").toBe(true);

    const vendorResult = check({ GITPULSE_DEVCOUNCIL_ROOT: DEVCOUNCIL_ROOT });
    const dcLappi = vendorResult.crates.find((crate) => crate.name === "dc-lappi");
    expect(dcLappi, "dc-lappi is missing from VENDOR.json").toBeDefined();
    expect(dcLappi?.edited ?? [], "vendored dc-lappi was edited locally").toEqual([]);

    if (!existsSync(DEVCOUNCIL_DC_LAPPI_SRC)) {
      if (requireDevCouncilParity()) {
        throw new Error(`DevCouncil parity bypassed: missing ${DEVCOUNCIL_DC_LAPPI_SRC}`);
      }
      expect(dcLappi?.upstream).toBe("unavailable");
      return;
    }

    expect(dcLappi?.upstream, "vendored dc-lappi drifted from DevCouncil/rust/dc-lappi").toBe("matches");
    const vendoredFiles = listRustSources(VENDORED_DC_LAPPI_SRC);
    const upstreamFiles = listRustSources(DEVCOUNCIL_DC_LAPPI_SRC);
    expect(vendoredFiles).toEqual(upstreamFiles);
    for (const rel of upstreamFiles) {
      const localBytes = readFileSync(path.join(VENDORED_DC_LAPPI_SRC, rel), "utf8");
      const upstreamBytes = readFileSync(path.join(DEVCOUNCIL_DC_LAPPI_SRC, rel), "utf8");
      expect(localBytes, `vendored/dc-lappi/src/${rel} drifted from DevCouncil/rust/dc-lappi/src/${rel}`).toBe(
        upstreamBytes,
      );
    }
  });

  it("wire schema, caller-record schema, and golden vectors agree on all canonical constants", () => {
    const wire = JSON.parse(readFileSync(path.join(CONTRACTS_DIR, "lappi.wire.schema.json"), "utf8"));
    const record = JSON.parse(
      readFileSync(path.join(CONTRACTS_DIR, "lappi.caller-record.schema.json"), "utf8"),
    );
    const prTriage = JSON.parse(
      readFileSync(path.join(CONTRACTS_DIR, "lappi.pr-triage.v1.schema.json"), "utf8"),
    );
    const golden = JSON.parse(readFileSync(path.join(CONTRACTS_DIR, "lappi.golden.v1.json"), "utf8"));

    expect(golden.wire_constants.max_payload_bytes).toBe(wire["x-lappi-wire"].max_payload_bytes);
    expect(golden.wire_constants.socket_env).toBe(wire["x-lappi-wire"].socket_env);
    expect(golden.wire_constants.default_socket_relative_to_home).toBe(
      wire["x-lappi-wire"].default_socket_relative_to_home,
    );
    expect(golden.wire_constants.outcomes).toEqual(wire["x-lappi-wire"].outcomes);
    expect(golden.wire_constants.unavailable_reasons).toEqual(
      wire["x-lappi-wire"].unavailable_reasons,
    );

    expect(golden.caller_record_constants).toEqual(record["x-lappi-caller-record"]);
    expect(golden.caller_record_constants.store_file_extension).toBe(".jsonl");
    expect(golden.pr_triage_constants).toEqual(prTriage["x-lappi-pr-triage"]);

    const tasks = JSON.parse(readFileSync(path.join(CONTRACTS_DIR, "lappi.tasks.schema.json"), "utf8"));
    expect(golden.task_registry).toEqual(tasks["x-lappi-tasks"]);
    expect(tasks["x-lappi-tasks"].tasks["code.defect_class"]).toBeDefined();
    expect(tasks["x-lappi-tasks"].tasks["pr.triage.v1"]).toBeDefined();
    expect(tasks["x-lappi-tasks"].tasks["gitpulse.commit_type"]).toBeDefined();
    expect(wire.$defs.task_code_defect_class).toBeDefined();
    expect(wire.$defs.task_pr_triage_v1).toBeDefined();
    expect(wire.$defs.task_gitpulse_commit_type).toBeDefined();
    expect(golden.pr_triage_vectors.request_vectors.length).toBeGreaterThan(0);
    expect(golden.pr_triage_vectors.reply_vectors.length).toBeGreaterThan(0);
    expect(golden.pr_triage_vectors.caller_record_vectors.length).toBeGreaterThan(0);
    expect(golden.pr_triage_request_vectors.length).toBeGreaterThan(0);
    expect(golden.pr_triage_reply_vectors.length).toBeGreaterThan(0);
  });
});
