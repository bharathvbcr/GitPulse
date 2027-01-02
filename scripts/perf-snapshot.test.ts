// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  SNAPSHOT_SCHEMA,
  buildAttestedSnapshot,
  validateSnapshot,
} from "./perf-snapshot.mjs";

function sampleRustResults(overrides: Record<string, any> = {}) {
  return {
    graph_diff: {
      schema: 1,
      bench: "graph_diff",
      commit: "abcdef1234567890abcdef1234567890abcdef12",
      os: "macos",
      arch: "aarch64",
      cpu_count: 18,
      runner_class: "dedicated-macos-aarch64",
      smoke: false,
      methodology: { noise_floor_ns: 1200 },
      host: { start: { load: { status: "value", value: [1.4, 1.3, 1.2] } } },
      rows: {
        "lane_solver linear 100k": {
          n: 7,
          time_gated: true,
          min_ns: 34_510_041,
          p50_ns: 35_100_000,
          p95_ns: 36_200_000,
          max_ns: 36_500_000,
          spread_ns: 1_689_959,
          counters: { rows: 100000, connections: 99999 },
          metrics: {},
        },
      },
      ...overrides,
    },
  };
}

function sampleParityReport() {
  return {
    schema: 1,
    bench: "competitor_parity_oss",
    commit: "abcdef1234567890abcdef1234567890abcdef12",
    os: "macos",
    arch: "aarch64",
    cpu_count: 18,
    runner_class: "dedicated-macos-aarch64",
    methodology: {
      repo: "GitPulse",
      interleaved_ab: true,
      noise_floor_ns: 240_000,
      paid_accounts_required: 0,
      tools_detected: [
        { id: "git", name: "Git CLI", version: "git version 2.50.0", headless_runnable: true },
        { id: "waylode", name: "Waylode (local build)", version: "local build", headless_runnable: true },
        { id: "git-town", name: "git-town", version: "24.3.0", headless_runnable: true },
      ],
    },
    rows: {
      "waylode status --json": {
        n: 7,
        min_ns: 14_000_000,
        p50_ns: 14_800_000,
        p95_ns: 16_000_000,
        max_ns: 16_500_000,
        spread_ns: 2_000_000,
        counters: { output_bytes: 512 },
        metrics: { noise_floor_ns: 240_000 },
      },
      "waylode commit-graph --limit 2000 --json": {
        n: 7,
        min_ns: 45_000_000,
        p50_ns: 46_000_000,
        p95_ns: 49_000_000,
        max_ns: 50_000_000,
        spread_ns: 4_000_000,
        counters: { output_bytes: 256 },
        metrics: { noise_floor_ns: 240_000 },
      },
      "git status --porcelain=v2": {
        n: 7,
        min_ns: 22_000_000,
        p50_ns: 23_000_000,
        p95_ns: 25_000_000,
        max_ns: 26_000_000,
        spread_ns: 3_000_000,
        counters: { output_bytes: 1200 },
        metrics: { noise_floor_ns: 240_000 },
      },
      "git-town status": {
        n: 7,
        min_ns: 18_000_000,
        p50_ns: 19_000_000,
        p95_ns: 21_000_000,
        max_ns: 22_000_000,
        spread_ns: 3_000_000,
        counters: { output_bytes: 64 },
        metrics: { noise_floor_ns: 240_000 },
      },
    },
  };
}

describe("perf-snapshot (schema-2 CI-attested telemetry store)", () => {
  it("builds and validates a complete CI-attested schema-2 manifest with parity", () => {
    const manifest = buildAttestedSnapshot({
      results: sampleRustResults(),
      parity: sampleParityReport(),
      requireParity: true,
      attestation: {
        github_run_id: "9876543210",
        github_sha: "abcdef1234567890abcdef1234567890abcdef12",
        runner_name: "mac-studio-dedicated-01",
      },
    });
    expect(manifest.schema).toBe(SNAPSHOT_SCHEMA);
    expect(manifest.status).toBe("attested");
    expect(manifest.attestation.github_run_id).toBe("9876543210");
    expect(manifest.attestation.measured_rows).toBe(1);
    expect(manifest.attestation.stub_rows).toBe(0);
    expect(manifest.attestation.host_load1).toBe(1.4);
    const row = manifest.benches.graph_diff.rows["lane_solver linear 100k"];
    expect(row.p50_ns).toBe(35_100_000);
    expect(row.p95_ns).toBe(36_200_000);
    expect(row.spread_ns).toBe(1_689_959);
    expect(row.noise_floor_ns).toBe(1200);
    expect(validateSnapshot(manifest, { requireParity: true }).ok).toBe(true);
  });

  it("rejects local-* runner classes masquerading as attested CI runs", () => {
    const manifest = buildAttestedSnapshot({
      results: sampleRustResults(),
      attestation: {
        github_run_id: "9876543210",
        github_sha: "abcdef1234567890",
        runner_name: "mac-studio-dedicated-01",
      },
    });
    manifest.runner_class = "local-macos-aarch64";
    manifest.attestation.runner_class = "local-macos-aarch64";
    const verdict = validateSnapshot(manifest);
    expect(verdict.ok).toBe(false);
    expect(verdict.errors.join("\n")).toMatch(/local host class/);
  });

  it("rejects undisclosed min_ns=1 stubs and mismatched measured/stub counts", () => {
    const manifest = buildAttestedSnapshot({
      results: sampleRustResults(),
      attestation: {
        github_run_id: "9876543210",
        github_sha: "abcdef1234567890",
        runner_name: "mac-studio-dedicated-01",
      },
    });
    manifest.benches.graph_diff.rows["stub_row"] = {
      n: 7,
      time_gated: true,
      min_ns: 1,
      p50_ns: 1,
      p95_ns: 1,
      max_ns: 1,
      spread_ns: 0,
      noise_floor_ns: 1200,
      counters: {},
    };
    const verdict = validateSnapshot(manifest);
    expect(verdict.ok).toBe(false);
    expect(verdict.errors.join("\n")).toMatch(/time_gated row has stub min_ns=1/);
    expect(verdict.errors.join("\n")).toMatch(/attestation\.stub_rows/);
  });

  it("rejects missing Waylode commit-graph or status parity rows", () => {
    const parity = sampleParityReport();
    delete (parity.rows as Record<string, any>)["waylode commit-graph --limit 2000 --json"];
    expect(() =>
      buildAttestedSnapshot({
        results: sampleRustResults(),
        parity,
        requireParity: true,
        attestation: {
          github_run_id: "9876543210",
          github_sha: "abcdef1234567890",
          runner_name: "mac-studio-dedicated-01",
        },
      }),
    ).toThrow(/waylode commit-graph --limit 2000 --json/);
  });

  it("rejects pending_attestation manifests that contain benches or parity rows", () => {
    const badPending = {
      schema: 2,
      runner_class: "dedicated-macos-aarch64",
      os: "macos",
      arch: "aarch64",
      status: "pending_attestation",
      pending_reason: "awaiting run",
      benches: { graph_diff: { rows: {} } },
      parity: { rows: {} },
    };
    const verdict = validateSnapshot(badPending);
    expect(verdict.ok).toBe(false);
    expect(verdict.errors.join("\n")).toMatch(/must not contain benches/);
    expect(verdict.errors.join("\n")).toMatch(/must not contain parity/);
  });
});
