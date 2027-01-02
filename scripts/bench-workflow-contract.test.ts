// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, readFileSync, readdirSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { discoverBenches, parseBenchManifest } from "./bench-manifest.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const WORKFLOW_PATH = path.join(REPO_ROOT, ".github", "workflows", "benches.yml");
const CARGO_TOML_PATH = path.join(REPO_ROOT, "src-tauri", "Cargo.toml");
const BENCHES_DIR = path.join(REPO_ROOT, "src-tauri", "benches");
const IDLE_TRIM_SOAK_PATH = path.join(REPO_ROOT, "src-tauri", "benches", "idle_trim_soak.rs");
const IDLE_TRIM_LIB_PATH = path.join(REPO_ROOT, "src-tauri", "src", "idle_trim.rs");

interface MatrixEntry {
  os: string;
  runner_class?: string;
  baseline?: string;
  profile_lto?: string;
  profile_codegen_units?: string;
}

/** One pair of matching YAML quotes off a scalar: `"off"` and `off` are the same value. */
const unquote = (value: string): string => value.replace(/^(["'])(.*)\1$/, "$2");

/** Parse `matrix.include` entries from `.github/workflows/benches.yml`. */
function parseMatrixInclude(yaml: string): MatrixEntry[] {
  const includeBlock = /include:\n((?:[ \t]+.*\n)+)/.exec(yaml);
  if (!includeBlock) return [];
  const entries: MatrixEntry[] = [];
  let current: Partial<MatrixEntry> | null = null;
  for (const rawLine of includeBlock[1].split("\n")) {
    const line = rawLine.replace(/#.*$/, "");
    if (!line.trim()) continue;
    const indent = line.search(/\S/);
    // Stop when dedenting back out of the `include:` list.
    if (indent <= 6) break;
    const itemMatch = /^\s*-\s+([a-z_]+):\s*(.+?)\s*$/.exec(line);
    if (itemMatch) {
      if (current?.os) entries.push(current as MatrixEntry);
      current = { [itemMatch[1]]: unquote(itemMatch[2]) };
      continue;
    }
    const kvMatch = /^\s+([a-z_]+):\s*(.+?)\s*$/.exec(line);
    if (kvMatch && current) {
      (current as Record<string, string>)[kvMatch[1]] = unquote(kvMatch[2]);
    }
  }
  if (current?.os) entries.push(current as MatrixEntry);
  return entries;
}

describe("nightly benchmark workflow contract (.github/workflows/benches.yml)", () => {
  const workflow = readFileSync(WORKFLOW_PATH, "utf8");

  it("triggers only on schedule and workflow_dispatch (never pull_request or push)", () => {
    const onBlock = workflow.slice(0, workflow.search(/^jobs:/m));
    expect(onBlock).toMatch(/^\s+schedule:/m);
    expect(onBlock).toMatch(/^\s+workflow_dispatch:/m);
    expect(onBlock).not.toMatch(/^\s+pull_request:/m);
    expect(onBlock).not.toMatch(/^\s+push:/m);
  });

  it("maps every matrix entry to an explicit runner_class and committed baseline without cross-comparing local macOS timings", () => {
    const entries = parseMatrixInclude(workflow);
    expect(entries.length, "benches.yml must define matrix.include entries").toBeGreaterThanOrEqual(2);

    const byOs = new Map(entries.map((entry) => [entry.os, entry]));
    expect(byOs.has("ubuntu-latest")).toBe(true);
    expect(byOs.has("macos-latest")).toBe(true);

    expect(byOs.get("ubuntu-latest")?.runner_class).toBe("linux-x86_64");
    expect(byOs.get("ubuntu-latest")?.baseline).toBe("src-tauri/benches/baselines/linux-x86_64.json");

    expect(byOs.get("macos-latest")?.runner_class).toBe("macos-latest");
    expect(byOs.get("macos-latest")?.baseline).toBe("src-tauri/benches/baselines/macos-latest.json");

    for (const entry of entries) {
      expect(entry.runner_class, `${entry.os} missing runner_class`).toBeTruthy();
      expect(entry.baseline, `${entry.os} missing baseline`).toBeTruthy();
      expect(entry.runner_class).not.toBe("local-macos-aarch64");

      const fullPath = path.join(REPO_ROOT, entry.baseline!);
      expect(existsSync(fullPath), `committed baseline ${entry.baseline} is missing`).toBe(true);
      const parsed = JSON.parse(readFileSync(fullPath, "utf8"));
      expect(parsed.runner_class).toBe(entry.runner_class);
    }

    expect(workflow).toMatch(/GITPULSE_BENCH_RUNNER_CLASS:\s*\$\{\{\s*matrix\.runner_class\s*\}\}/);
  });

  it("fails on missing baselines unless workflow_dispatch bootstrap_baseline is explicitly enabled", () => {
    expect(workflow).toMatch(/bootstrap_baseline:/);
    const compareStep = workflow.slice(workflow.indexOf("Compare against the committed baseline"));
    expect(compareStep).toMatch(/baseline="\$\{\{\s*matrix\.baseline\s*\}\}"/);
    expect(compareStep).toMatch(/BOOTSTRAP_BASELINE/);
    expect(compareStep).toMatch(/exit 1/);
  });

  it("does not swallow extended benchmark failures with || true and uploads bench-results/**/*.json", () => {
    const extendedStepStart = workflow.indexOf("Run extended real-repo and idle-soak benchmarks");
    const uploadStepStart = workflow.indexOf("Upload bench reports");
    const compareStepStart = workflow.indexOf("Compare against the committed baseline");
    expect(extendedStepStart).toBeGreaterThan(-1);
    expect(uploadStepStart).toBeGreaterThan(extendedStepStart);
    expect(compareStepStart).toBeGreaterThan(uploadStepStart);

    const extendedStep = workflow.slice(extendedStepStart, uploadStepStart);
    expect(extendedStep).toContain("--bench idle_trim_soak");
    expect(extendedStep).toContain("--bench real_repo_commit_graph");
    expect(extendedStep).not.toMatch(/\|\|\s*true\b/);
    expect(extendedStep).toMatch(/failed=1/);
    expect(extendedStep).toMatch(/exit "\$failed"/);

    const uploadStep = workflow.slice(uploadStepStart, compareStepStart);
    expect(uploadStep).toMatch(/path:\s*bench-results\/\*\*\/\*\.json/);
  });

  it("uses live macOS physical footprint (proc_pid_rusage) instead of monotonic ru_maxrss in idle_trim_soak", () => {
    const soakSrc = readFileSync(IDLE_TRIM_SOAK_PATH, "utf8");
    const libSrc = readFileSync(IDLE_TRIM_LIB_PATH, "utf8");
    expect(soakSrc).not.toMatch(/ru_maxrss/);
    expect(soakSrc).toMatch(/current_rss_bytes/);
    expect(libSrc).toMatch(/pub fn current_rss_bytes/);
    expect(libSrc).toMatch(/proc_pid_rusage/);
    expect(libSrc).toMatch(/ri_phys_footprint/);
  });

  it("enforces Cargo.toml manifest parity across all 36 src-tauri benchmarks and 4 waylode-term headless benchmarks with zero hardcoded BENCHES list", () => {
    expect(workflow).not.toMatch(/^\s+BENCHES:/m);
    expect(workflow).toContain("node scripts/bench-manifest.mjs");

    const manifest = parseBenchManifest(CARGO_TOML_PATH);
    expect(manifest.length).toBe(36);

    const rsFiles = readdirSync(BENCHES_DIR)
      .filter((f) => f.endsWith(".rs"))
      .map((f) => f.replace(/\.rs$/, ""))
      .sort();
    expect(manifest.map((b) => b.name)).toEqual(rsFiles);

    for (const bench of manifest) {
      const src = readFileSync(path.join(BENCHES_DIR, `${bench.name}.rs`), "utf8");
      expect(src, `${bench.name}.rs must use the shared benches/common/mod.rs harness`).toContain("mod common;");
    }

    const linuxTier1Benches = discoverBenches({ manifestPath: CARGO_TOML_PATH, platform: "linux" }).filter(
      (b) => b.group !== "production",
    );
    const macosTier1Benches = discoverBenches({ manifestPath: CARGO_TOML_PATH, platform: "macos" }).filter(
      (b) => b.group !== "production",
    );
    const productionBenches = discoverBenches({ manifestPath: CARGO_TOML_PATH, group: "production" });
    expect(linuxTier1Benches.length).toBe(38);
    expect(macosTier1Benches.length).toBe(39);
    expect(productionBenches.map((b) => b.name)).toEqual(["fleet_coordination_production"]);
  });

  it("enables --strict-new in Tier 1 and covers 38 Linux benches + 39 counter-only macOS benches", () => {
    const tier1Block = workflow.slice(0, workflow.indexOf("benches-dedicated-macos:"));
    expect(tier1Block).toMatch(/node scripts\/bench-compare\.mjs[^\n]*--strict-new/);

    const linuxBaseline = JSON.parse(
      readFileSync(path.join(REPO_ROOT, "src-tauri/benches/baselines/linux-x86_64.json"), "utf8"),
    );
    const linuxExpected = discoverBenches({ manifestPath: CARGO_TOML_PATH, platform: "linux" })
      .filter((b) => b.group !== "production")
      .map((b) => b.name);
    expect(Object.keys(linuxBaseline.benches).sort()).toEqual(linuxExpected);

    const macosLatestBaseline = JSON.parse(
      readFileSync(path.join(REPO_ROOT, "src-tauri/benches/baselines/macos-latest.json"), "utf8"),
    );
    const macosExpected = discoverBenches({ manifestPath: CARGO_TOML_PATH, platform: "macos" })
      .filter((b) => b.group !== "production")
      .map((b) => b.name);
    expect(macosLatestBaseline.counter_only).toBe(true);
    expect(Object.keys(macosLatestBaseline.benches).sort()).toEqual(macosExpected);
  });

  it("defines a hardened, independent Tier 2 dedicated-macos-aarch64 job with full mode, 1.35x ratio, and live footprint capture", () => {
    const tier2Start = workflow.indexOf("benches-dedicated-macos:");
    const parityStart = workflow.indexOf("benches-competitor-parity:");
    expect(tier2Start, "missing Tier 2 benches-dedicated-macos job").toBeGreaterThan(-1);
    expect(parityStart, "missing benches-competitor-parity job").toBeGreaterThan(tier2Start);
    const tier1 = workflow.slice(0, tier2Start);
    const tier2 = workflow.slice(tier2Start, parityStart);

    // Tier 1 must never depend on Tier 2 (or vice versa).
    expect(tier1).not.toMatch(/\bneeds:\s*benches-dedicated-macos/);
    expect(tier2).not.toMatch(/\bneeds:\s*benches\b/);

    // Hardened self-hosted trigger: trusted repo + main ref + explicit dispatch only.
    // Never on a schedule: a run waits a day for a runner that is not online, then counts as cancelled.
    const tier2If = tier2.slice(tier2.indexOf("if: >-"), tier2.indexOf("runs-on:"));
    expect(tier2If).toMatch(/github\.event_name == 'workflow_dispatch' &&\s+inputs\.run_dedicated_macos == true/);
    expect(tier2If).not.toMatch(/schedule/);
    expect(tier2).toMatch(/github\.repository == 'bharathvbcr\/WayLode'/);
    expect(tier2).toMatch(/github\.ref == 'refs\/heads\/main'/);
    expect(tier2).toMatch(/runs-on:\s*\[self-hosted,\s*macOS,\s*ARM64,\s*dedicated-macos-aarch64\]/);
    expect(tier2).toMatch(/GITPULSE_BENCH_RUNNER_CLASS:\s*dedicated-macos-aarch64/);

    // Full mode (no --smoke on standard cargo bench loop), tight 1.35x ratio + per-metric resource gates + --strict-new.
    expect(tier2).toMatch(/node scripts\/bench-manifest\.mjs --group standard --platform macos/);
    expect(tier2).toMatch(
      /node scripts\/bench-compare\.mjs[^\n]*--ratio 1\.35[^\n]*--cpu-ratio [0-9.]+[^\n]*--rss-ratio [0-9.]+[^\n]*--disk-ratio [0-9.]+[^\n]*--strict-new/,
    );

    // Live footprint soak + reproducible competitor parity, startup, and terminal E2E release capture harnesses.
    expect(tier2).toMatch(/node scripts\/bench-idle-soak\.mjs --live-footprint/);
    expect(tier2).toMatch(/node scripts\/bench-competitor-parity\.mjs[^\n]*--require-waylode/);
    expect(tier2).toMatch(/node scripts\/bench-startup\.mjs/);
    expect(tier2).toMatch(/node scripts\/bench-terminal-e2e\.mjs[^\n]*--rounds 7[^\n]*--refresh 60/);
    const tier1Job = workflow.slice(workflow.indexOf("\njobs:"), tier2Start);
    expect(tier1Job).not.toMatch(/bench-terminal-e2e\.mjs/);

    expect(tier2).toMatch(/node scripts\/perf-snapshot\.mjs[\s\S]*?--require-parity/);
    expect(tier1).toMatch(/node scripts\/perf-snapshot\.mjs/);

    // Pinned plain-Git OSS competitor (`git-town`) with SHA-256 verification and native Rust interleaved runner env vars.
    expect(tier2).toMatch(/git-town_macos_arm_64\.tar\.gz/);
    expect(tier2).toMatch(/shasum -a 256 -c -/);
    expect(tier2).toMatch(/GITPULSE_BENCH_COMPETITOR_TOOL="git-town"/);
    expect(tier2).toMatch(/GITPULSE_BENCH_COMPETITOR_JSON="\$WAYLODE_DEDICATED_REPORTS_DIR\/fleet_competitor_oss\.json"/);
    expect(tier2).toMatch(/GITPULSE_BENCH_COMPETITOR_MD="\$WAYLODE_DEDICATED_REPORTS_DIR\/fleet_competitor_oss\.md"/);
    expect(tier2).not.toMatch(/bench-fleet-competitor\.mjs/);
    expect(tier1).not.toMatch(/GITPULSE_BENCH_COMPETITOR_TOOL/);
    expect(tier1).not.toMatch(/GITPULSE_BENCH_COMPETITOR_CMD/);
    expect(tier1).not.toMatch(/bench-fleet-competitor\.mjs/);

    // Dedicated baseline exists, covers all 39 Tier 1/2 macOS benches, has time_gated: true rows, and is gated by --check-baseline.
    expect(tier2).toMatch(/node scripts\/bench-compare\.mjs --check-baseline "\$baseline"/);
    expect(tier2).toMatch(/--require-complete-metrics/);
    const dedicatedPath = path.join(REPO_ROOT, "src-tauri/benches/baselines/dedicated-macos-aarch64.json");
    expect(existsSync(dedicatedPath), "dedicated-macos-aarch64.json must be committed").toBe(true);
    const dedicated = JSON.parse(readFileSync(dedicatedPath, "utf8"));
    expect(dedicated.runner_class).toBe("dedicated-macos-aarch64");
    const macosExpected = discoverBenches({ manifestPath: CARGO_TOML_PATH, platform: "macos" })
      .filter((b) => b.group !== "production")
      .map((b) => b.name);
    expect(Object.keys(dedicated.benches).sort()).toEqual(macosExpected);
    const timeGatedRows = Object.values<any>(dedicated.benches).flatMap((b) =>
      Object.values<any>(b.rows).filter((r) => r.time_gated === true),
    );
    expect(timeGatedRows.length).toBeGreaterThan(0);
  });

  it("does not say in the docs that the hand-started Tier 2 job runs by itself", () => {
    const text = readFileSync(path.join(REPO_ROOT, "docs", "WHY_WAYLODE.md"), "utf8");
    const about = text.split("\n").filter((line) => line.includes("bench-idle-soak.mjs"));
    expect(about.length, "docs/WHY_WAYLODE.md no longer names the Tier 2 harnesses").toBeGreaterThan(0);
    for (const line of about) {
      expect(line).not.toMatch(/\b(automatic(ally)?|nightly|scheduled|every night)\b/i);
      expect(line).toMatch(/\b(by hand|manually started)\b/);
    }
  });

  it("defines a hosted ubuntu-latest benches-competitor-parity job independent of Tier 2 with pinned tools and production bench", () => {
    const parityStart = workflow.indexOf("benches-competitor-parity:");
    expect(parityStart, "missing benches-competitor-parity job").toBeGreaterThan(-1);
    const parity = workflow.slice(parityStart);

    expect(parity).toMatch(/runs-on:\s*ubuntu-latest/);
    expect(parity).toMatch(/CARGO_BUILD_JOBS:\s*2/);
    expect(parity).toMatch(/timeout-minutes:\s*\d+/);
    expect(parity).not.toMatch(/\bneeds:\s*benches-dedicated-macos/);

    // Pinned plain-Git OSS binaries with SHA-256 verification (git-town, wt, gtr).
    expect(parity).toMatch(/git-town_linux_intel_64\.tar\.gz/);
    expect(parity).toMatch(/worktrunk-x86_64-unknown-linux-musl\.tar\.xz/);
    expect(parity).toMatch(/git-worktree-runner-v3\.3\.1\.tar\.gz/);
    expect(parity).toMatch(/sha256sum -c -/);

    // Runs fleet_coordination per competitor, production bench via manifest, and bench-competitor-parity.mjs.
    expect(parity).toMatch(/for tool in git-town wt gtr/);
    expect(parity).toMatch(/node scripts\/bench-manifest\.mjs --group production --platform linux/);
    expect(parity).toMatch(/node scripts\/bench-competitor-parity\.mjs/);
    expect(parity).toMatch(/name:\s*bench-competitor-parity-linux/);

    // Production bench source never bypasses SpawnGate and keeps verify_in_scratch enabled.
    const prodSrc = readFileSync(path.join(BENCHES_DIR, "fleet_coordination_production.rs"), "utf8");
    const prodCode = prodSrc
      .split("\n")
      .filter((line) => !/^\s*\/\//.test(line))
      .join("\n");
    expect(prodCode).not.toContain("run_process_with_unlimited_spawn_rate");
    expect(prodCode).toContain("build_waylode_fixture(n, true)");
    expect(prodCode).toContain("run_waylode_arm(&scale.waylode, true)");
  });

  it("exercises active watchers, host-load sampler ticks, and Keep-Awake polling during pre_hibernation in idle_trim_soak.rs", () => {
    const soakSrc = readFileSync(IDLE_TRIM_SOAK_PATH, "utf8");
    expect(soakSrc).toMatch(/RepoFileWatcher::watch_repo/);
    expect(soakSrc).toMatch(/OsSensor::new/);
    expect(soakSrc).toMatch(/ProcessScanner::os/);
    expect(soakSrc).toMatch(/bench_active_workbench_runs_cached/);
    expect(soakSrc).toMatch(/\.counter\("active_watchers"/);
    expect(soakSrc).toMatch(/\.counter\("sampler_ticks"/);
    expect(soakSrc).toMatch(/\.counter\("keep_awake_polls"/);
  });

  it("keeps every run: block safe for macOS /bin/bash 3.2 and BSD tools", () => {
    // Every macOS job that reached the bench step in December 2026 died on
    // `mapfile: command not found` (exit 127): macOS runs /bin/bash 3.2.
    const code = workflow
      .split("\n")
      .filter((line) => !/^\s*#/.test(line))
      .join("\n");
    const bash4 = [
      /\b(mapfile|readarray|coproc)\b/, // bash 4.0
      /\b(declare|local|typeset)\s+-\w*[Anlu]\b/, // associative arrays, namerefs, case attributes
      /\$\{[\w[\]@*#]+(,,?|\^\^?)[^}]*\}/, // case-changing expansions
      /\$\{\w+@[QEPAa]\}/, // bash 4.4 transformations
      /\[-\d+\]\}/, // negative array index (bash 4.3)
      /\[\[\s+-v\b/, // [[ -v ]] (bash 4.2)
      /\bwait -n\b/, // bash 4.3
      /&>>|\|&/, // bash 4.0 redirections
      /%\([^)]*\)T/, // printf time format (bash 4.2)
    ];
    const gnuOnly = [/\bsed -i\b/, /\bgrep -P\b/, /\breadlink -f\b/, /\btimeout \d/, /\bdate -d\b/, /\bstat -c\b/, /\bxargs -r\b/, /\bbase64 -w\b/];
    for (const pattern of [...bash4, ...gnuOnly]) expect(code, String(pattern)).not.toMatch(pattern);
  });

  it("builds the timed Linux benches with the shipped release profile", () => {
    // Linux rows are time-gated, so its benches must measure what ships. Only
    // the counter-only macos-latest class may build with cheaper settings.
    const cargo = readFileSync(CARGO_TOML_PATH, "utf8");
    const release = /^\[profile\.release\]\n([\s\S]*?)(?=^\[)/m.exec(cargo)?.[1] ?? "";
    const lto = /^lto\s*=\s*"?([a-z]+)"?/m.exec(release)?.[1];
    const units = /^codegen-units\s*=\s*(\d+)/m.exec(release)?.[1];
    expect(lto, "Cargo.toml [profile.release] lto").toBeTruthy();
    expect(units, "Cargo.toml [profile.release] codegen-units").toBeTruthy();
    const matrix = parseMatrixInclude(workflow);
    const linux = matrix.find((entry) => entry.runner_class === "linux-x86_64");
    expect(linux?.profile_lto).toBe(lto);
    expect(linux?.profile_codegen_units).toBe(units);
    for (const entry of matrix) {
      if (entry.profile_lto === lto && entry.profile_codegen_units === units) continue;
      const baseline = JSON.parse(readFileSync(path.join(REPO_ROOT, entry.baseline ?? ""), "utf8"));
      expect(baseline.counter_only, `${entry.runner_class} builds another profile, so it must be counter-only`).toBe(true);
    }
    // `cargo bench` builds with the bench profile, which inherits release
    // unless set itself: pin both in the Tier 1 job.
    const tier1 = workflow.slice(0, workflow.indexOf("benches-dedicated-macos:"));
    for (const profile of ["RELEASE", "BENCH"]) {
      expect(tier1).toMatch(new RegExp(`^\\s+CARGO_PROFILE_${profile}_LTO: \\$\\{\\{ matrix\\.profile_lto \\}\\}$`, "m"));
      expect(tier1).toMatch(
        new RegExp(`^\\s+CARGO_PROFILE_${profile}_CODEGEN_UNITS: \\$\\{\\{ matrix\\.profile_codegen_units \\}\\}$`, "m"),
      );
    }
  });

  it("hands the PTY benches the daemon Cargo built for them", () => {
    // The hermetic test environment scrubs WAYLODE_PTYD / GITPULSE_PTYD before
    // main, so an exported path never reached terminal_pty or idle_wakeups and
    // both failed on every run until the harness named the daemon itself.
    const common = readFileSync(path.join(BENCHES_DIR, "common", "mod.rs"), "utf8");
    expect(common).toMatch(/binary:\s*Some\(env!\("CARGO_BIN_EXE_waylode-ptyd"\)\.into\(\)\)/);
  });
});
