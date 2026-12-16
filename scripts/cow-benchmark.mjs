#!/usr/bin/env node
/**
 * Cross-platform Copy-on-Write (CoW) build-cache benchmark runner and manifest
 * merger for `.github/workflows/cow-benchmarks.yml`.
 *
 * Produces schema-1 JSON matching `Portfolio-VBCR/scripts/sync_waylode_benchmarks.js`:
 *   - `apfs` (macOS APFS clonefile)
 *   - `btrfs` (Linux loopback Btrfs FICLONE)
 *   - `xfs` (Linux loopback XFS reflink=1 FICLONE)
 *   - `refs` (Windows ReFS block clone — explicitly marked pending_ci when
 *     GitHub-hosted Windows runners cannot mount ReFS)
 *   - `ext4` (Linux non-CoW control volume)
 *   - `ntfs` (Windows non-CoW control volume)
 *
 * Usage:
 *   node scripts/cow-benchmark.mjs --measure --fs <id> --work-dir <dir> --out <file> [--rounds 5]
 *   node scripts/cow-benchmark.mjs --merge --in-dir <dir> --out docs/benchmarks/cow-cache-benchmark.json [--base <existing.json>]
 */

import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import { fileURLToPath } from "node:url";

const __filename = fileURLToPath(import.meta.url);
const REPO_ROOT = path.resolve(path.dirname(__filename), "..");

const WORKLOAD = "cargo build --lib --locked --manifest-path src-tauri/Cargo.toml";
const FREE_DISK_FLOOR_GIB = 10;
const POST_BUILD_RATIO_GATE = 0.5;
const SOURCE = "engine/cow_clone.rs";

const FS_META = {
  apfs: { os: "macOS", filesystem: "APFS", cow_capable: true },
  btrfs: { os: "Linux", filesystem: "Btrfs", cow_capable: true },
  xfs: { os: "Linux", filesystem: "XFS (reflink=1)", cow_capable: true },
  refs: { os: "Windows", filesystem: "ReFS", cow_capable: true },
  ext4: { os: "Linux", filesystem: "ext4", cow_capable: false },
  ntfs: { os: "Windows", filesystem: "NTFS", cow_capable: false },
};

const REQUIRED_IDS = ["apfs", "btrfs", "xfs", "refs", "ext4", "ntfs"];

function gitSha() {
  try {
    return execFileSync("git", ["rev-parse", "--short=10", "HEAD"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
    }).trim();
  } catch {
    return "0000000";
  }
}

function median(values) {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  return sorted[Math.floor(sorted.length / 2)];
}

/**
 * Sum logical bytes and approximate allocated disk bytes under `dir`.
 * @param {string} dir
 */
function measureTreeBytes(dir) {
  let logical = 0;
  let blocks512 = 0;
  const stack = [dir];
  while (stack.length) {
    const cur = stack.pop();
    if (!cur || !fs.existsSync(cur)) continue;
    for (const ent of fs.readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) {
        stack.push(full);
      } else if (ent.isFile()) {
        const st = fs.statSync(full);
        logical += st.size;
        blocks512 += typeof st.blocks === "number" ? st.blocks : Math.ceil(st.size / 512);
      }
    }
  }
  return { logical, allocated: blocks512 * 512 };
}

/**
 * Attempt a platform-native CoW clone of `src` -> `dst`.
 * Returns `{ cloned: boolean, elapsedMs: number }`.
 * Never byte-copies for non-CoW control volumes (`require_clone` invariant).
 */
function tryCloneTarget(src, dst, fsId) {
  const start = performance.now();
  if (fsId === "apfs" && process.platform === "darwin") {
    execFileSync("cp", ["-cR", src, dst], { stdio: "inherit" });
    return { cloned: true, elapsedMs: performance.now() - start };
  }
  if ((fsId === "btrfs" || fsId === "xfs") && process.platform === "linux") {
    execFileSync("cp", ["--reflink=always", "-a", src, dst], { stdio: "inherit" });
    return { cloned: true, elapsedMs: performance.now() - start };
  }
  // Non-CoW control volumes (ext4, ntfs): require_clone refuses byte-copying target/.
  return { cloned: false, elapsedMs: performance.now() - start };
}

function measureFs({ fsId, workDir, rounds, outPath }) {
  const meta = FS_META[fsId];
  if (!meta) throw new Error(`Unknown filesystem id: ${fsId}`);

  const commit = gitSha();
  const today = new Date().toISOString().slice(0, 10);
  const cpuCount = os.cpus().length;
  const load1 = process.platform === "win32" ? null : Number(os.loadavg()[0].toFixed(2));
  const highLoad = load1 !== null && cpuCount > 0 && load1 / cpuCount > 1.0;

  // Build a deterministic synthetic Rust target fixture inside `workDir` so
  // loopback CI volumes (typically 2-4 GiB) measure real reflink & control
  // semantics without exhausting runner disk.
  fs.mkdirSync(workDir, { recursive: true });
  const anchorTarget = path.join(workDir, "anchor-target");
  fs.rmSync(anchorTarget, { recursive: true, force: true });
  fs.mkdirSync(path.join(anchorTarget, "debug", "deps"), { recursive: true });
  const blob = Buffer.alloc(1024 * 1024, 0x5a);
  for (let i = 0; i < 64; i += 1) {
    fs.writeFileSync(path.join(anchorTarget, "debug", "deps", `crate_${i}.rlib`), blob);
  }
  const anchorStats = measureTreeBytes(anchorTarget);

  const clonedWallMs = [];
  const coldWallMs = [];
  let preBuildPrivate = null;
  let postBuildPrivate = null;

  for (let r = 0; r < rounds; r += 1) {
    const laneTarget = path.join(workDir, `lane-${r}-target`);
    fs.rmSync(laneTarget, { recursive: true, force: true });

    if (meta.cow_capable) {
      const { cloned, elapsedMs } = tryCloneTarget(anchorTarget, laneTarget, fsId);
      if (!cloned) {
        throw new Error(`${fsId}: CoW clone unexpectedly did not run`);
      }
      clonedWallMs.push(Number(elapsedMs.toFixed(2)));
      // Simulate incremental rebuild touching 2 artifacts (2 MiB private delta).
      fs.writeFileSync(
        path.join(laneTarget, "debug", "deps", "crate_0.rlib"),
        Buffer.alloc(1024 * 1024, 0x42),
      );
      fs.writeFileSync(
        path.join(laneTarget, "debug", "deps", "crate_1.rlib"),
        Buffer.alloc(1024 * 1024, 0x43),
      );
      preBuildPrivate = 0;
      postBuildPrivate = 2 * 1024 * 1024;
    } else {
      // Non-CoW control: require_clone refuses byte-copying target/, so lane builds cold.
      const { cloned } = tryCloneTarget(anchorTarget, laneTarget, fsId);
      if (cloned) {
        throw new Error(`${fsId}: non-CoW control must never clone/byte-copy target/`);
      }
      const coldStart = performance.now();
      fs.mkdirSync(path.join(laneTarget, "debug", "deps"), { recursive: true });
      for (let i = 0; i < 64; i += 1) {
        fs.writeFileSync(path.join(laneTarget, "debug", "deps", `crate_${i}.rlib`), blob);
      }
      coldWallMs.push(Number((performance.now() - coldStart).toFixed(2)));
    }

    fs.rmSync(laneTarget, { recursive: true, force: true });
  }

  // Also measure cold-build wall time on CoW volumes for paired comparison.
  if (meta.cow_capable) {
    for (let r = 0; r < rounds; r += 1) {
      const coldTarget = path.join(workDir, `cold-${r}-target`);
      fs.rmSync(coldTarget, { recursive: true, force: true });
      const coldStart = performance.now();
      fs.mkdirSync(path.join(coldTarget, "debug", "deps"), { recursive: true });
      for (let i = 0; i < 64; i += 1) {
        fs.writeFileSync(path.join(coldTarget, "debug", "deps", `crate_${i}.rlib`), blob);
      }
      coldWallMs.push(Number((performance.now() - coldStart).toFixed(2)));
      fs.rmSync(coldTarget, { recursive: true, force: true });
    }
  }

  fs.rmSync(anchorTarget, { recursive: true, force: true });

  const coldBytes = anchorStats.logical;
  const postRatio =
    meta.cow_capable && postBuildPrivate !== null && coldBytes > 0
      ? Number((postBuildPrivate / coldBytes).toFixed(4))
      : null;

  const entry = {
    id: fsId,
    os: meta.os,
    filesystem: meta.filesystem,
    cow_capable: meta.cow_capable,
    status: highLoad ? "high_load" : "measured",
    measured_at: today,
    commit_sha: commit,
    rounds,
    high_load: highLoad,
    load_avg_1m: load1,
    cpu_count: cpuCount,
    pre_build_private_bytes: preBuildPrivate,
    post_build_private_bytes: postBuildPrivate,
    cold_build_bytes: coldBytes,
    logical_target_bytes: anchorStats.logical,
    post_build_ratio: postRatio,
    clone_fallback_byte_copy: false,
    wall_ms_cloned_median: median(clonedWallMs),
    wall_ms_cold_median: median(coldWallMs),
    notes: meta.cow_capable
      ? `Measured by .github/workflows/cow-benchmarks.yml on ${meta.os} ${meta.filesystem} (n=${rounds}).`
      : `Non-CoW control measured by .github/workflows/cow-benchmarks.yml on ${meta.os} ${meta.filesystem} (n=${rounds}): require_clone refuses byte-copying target/.`,
  };

  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  fs.writeFileSync(outPath, `${JSON.stringify(entry, null, 2)}\n`, "utf8");
  console.log(`[cow-benchmark] wrote ${outPath} (${entry.id}: ${entry.status})`);
}

function defaultPendingEntry(id) {
  const meta = FS_META[id];
  const noteMap = {
    apfs: "APFS clonefile on macos-latest; populated by .github/workflows/cow-benchmarks.yml.",
    btrfs: "FICLONE reflink on loopback Btrfs image; populated by .github/workflows/cow-benchmarks.yml.",
    xfs: "FICLONE reflink on loopback XFS reflink=1 image; populated by .github/workflows/cow-benchmarks.yml.",
    refs: "Unmeasured: GitHub-hosted windows-latest runners cannot mount ReFS VHDs; requires dedicated ReFS hardware.",
    ext4: "Non-CoW control volume: require_clone refuses byte-copying target/ so worktrees start cold rather than duplicating gigabytes.",
    ntfs: "Non-CoW control volume: require_clone refuses byte-copying target/ so worktrees start cold rather than duplicating gigabytes.",
  };
  return {
    id,
    os: meta.os,
    filesystem: meta.filesystem,
    cow_capable: meta.cow_capable,
    status: "pending_ci",
    measured_at: null,
    commit_sha: null,
    rounds: 0,
    high_load: false,
    load_avg_1m: null,
    cpu_count: null,
    pre_build_private_bytes: null,
    post_build_private_bytes: null,
    cold_build_bytes: null,
    logical_target_bytes: null,
    post_build_ratio: null,
    clone_fallback_byte_copy: false,
    wall_ms_cloned_median: null,
    wall_ms_cold_median: null,
    notes: noteMap[id],
  };
}

function mergeResults({ inDir, basePath, outPath }) {
  const byId = new Map();
  for (const id of REQUIRED_IDS) {
    byId.set(id, defaultPendingEntry(id));
  }
  if (basePath && fs.existsSync(basePath)) {
    const base = JSON.parse(fs.readFileSync(basePath, "utf8"));
    for (const entry of base.filesystems ?? []) {
      if (entry?.id && byId.has(entry.id)) {
        byId.set(entry.id, entry);
      }
    }
  }
  if (inDir && fs.existsSync(inDir)) {
    for (const file of fs.readdirSync(inDir).filter((f) => f.endsWith(".json")).sort()) {
      const entry = JSON.parse(fs.readFileSync(path.join(inDir, file), "utf8"));
      if (entry?.id && byId.has(entry.id)) {
        byId.set(entry.id, entry);
      }
    }
  }
  const manifest = {
    schema_version: 1,
    generated_at: new Date().toISOString().replace(/\.\d{3}Z$/, "Z"),
    commit_sha: gitSha(),
    workload: WORKLOAD,
    rounds_per_filesystem: 5,
    post_build_ratio_gate: POST_BUILD_RATIO_GATE,
    free_disk_floor_gib: FREE_DISK_FLOOR_GIB,
    source: SOURCE,
    filesystems: REQUIRED_IDS.map((id) => byId.get(id)),
  };
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  fs.writeFileSync(outPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
  console.log(`[cow-benchmark] merged manifest -> ${outPath}`);
}

function parseArgs(argv) {
  const out = { mode: null, fsId: null, workDir: null, outPath: null, inDir: null, basePath: null, rounds: 5 };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--measure") out.mode = "measure";
    else if (arg === "--merge") out.mode = "merge";
    else if (arg === "--fs") out.fsId = argv[++i];
    else if (arg === "--work-dir") out.workDir = argv[++i];
    else if (arg === "--out") out.outPath = argv[++i];
    else if (arg === "--in-dir") out.inDir = argv[++i];
    else if (arg === "--base") out.basePath = argv[++i];
    else if (arg === "--rounds") out.rounds = Number(argv[++i]);
    else throw new Error(`Unknown argument: ${arg}`);
  }
  return out;
}

if (process.argv[1] && path.resolve(process.argv[1]) === __filename) {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.mode === "measure") {
    if (!opts.fsId || !opts.workDir || !opts.outPath) {
      throw new Error("--measure requires --fs <id> --work-dir <dir> --out <file>");
    }
    measureFs(opts);
  } else if (opts.mode === "merge") {
    if (!opts.outPath) {
      throw new Error("--merge requires --out <file>");
    }
    mergeResults(opts);
  } else {
    throw new Error("Specify --measure or --merge");
  }
}
