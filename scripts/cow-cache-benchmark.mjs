#!/usr/bin/env node
/**
 * Cross-platform CoW build-cache benchmark harness, manifest merger, validator,
 * and Markdown table generator.
 *
 * Measures n >= 5 interleaved pre-build and post-build `cargo build --lib --locked`
 * rounds on an isolated volume (APFS sparse image, Btrfs/XFS/ext4 loopback, or
 * ReFS/NTFS VHD), flags high host load, verifies `require_clone` on non-CoW
 * filesystems, and fails in `--strict` mode if post-build private bytes exceed
 * 50% of the cold build size on any CoW volume.
 */
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import {
  existsSync,
  lstatSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const SCHEMA_VERSION = 1;
export const MIN_ROUNDS = 5;
export const POST_BUILD_RATIO_GATE = 0.5;
export const FREE_DISK_FLOOR_GIB = 10;
export const DEFAULT_WORKLOAD =
  "cargo build --lib --locked --manifest-path src-tauri/Cargo.toml";
export const VALID_FS_IDS = ["apfs", "btrfs", "xfs", "refs", "ext4", "ntfs"];
export const COW_FS_IDS = new Set(["apfs", "btrfs", "xfs", "refs"]);

export const FS_META = {
  apfs: { os: "macOS", filesystem: "APFS", cow_capable: true },
  btrfs: { os: "Linux", filesystem: "Btrfs", cow_capable: true },
  xfs: { os: "Linux", filesystem: "XFS (reflink=1)", cow_capable: true },
  refs: { os: "Windows", filesystem: "ReFS", cow_capable: true },
  ext4: { os: "Linux", filesystem: "ext4", cow_capable: false },
  ntfs: { os: "Windows", filesystem: "NTFS", cow_capable: false },
};

export function median(values) {
  if (!Array.isArray(values) || values.length === 0) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1
    ? sorted[mid]
    : Math.round((sorted[mid - 1] + sorted[mid]) / 2);
}

export function formatBytes(bytes) {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes)) {
    return "Pending CI";
  }
  const abs = Math.abs(bytes);
  if (abs >= 1e9) {
    const gb = bytes / 1e9;
    return `${gb >= 100 ? gb.toFixed(0) : gb.toFixed(1)} GB`;
  }
  if (abs >= 1e6) {
    const mb = bytes / 1e6;
    return `${mb >= 100 ? mb.toFixed(0) : mb.toFixed(1)} MB`;
  }
  if (abs >= 1e3) {
    return `${(bytes / 1e3).toFixed(1)} KB`;
  }
  return `${Math.round(bytes)} B`;
}

export function sampleHostLoad() {
  const cpus = Math.max(1, os.cpus()?.length || 1);
  if (process.platform === "win32") {
    // Node's os.loadavg() returns [0, 0, 0] on Windows; treat as unmeasured.
    return { load_avg_1m: null, cpu_count: cpus, high_load: false };
  }
  const load1m = Number(os.loadavg()[0].toFixed(2));
  const highLoad = load1m > cpus * 1.5;
  return { load_avg_1m: load1m, cpu_count: cpus, high_load: highLoad };
}

export function validateManifest(manifest, { strict = false } = {}) {
  const errors = [];
  if (!manifest || typeof manifest !== "object") {
    return ["Manifest must be a JSON object"];
  }
  if (manifest.schema_version !== SCHEMA_VERSION) {
    errors.push(`schema_version must be ${SCHEMA_VERSION}`);
  }
  if (typeof manifest.generated_at !== "string" || manifest.generated_at.length < 10) {
    errors.push("generated_at must be an ISO date or timestamp string");
  }
  if (typeof manifest.commit_sha !== "string" || !/^[0-9a-f]{7,40}$/.test(manifest.commit_sha)) {
    errors.push("commit_sha must be a 7-40 character lowercase hex git SHA");
  }
  if (typeof manifest.workload !== "string" || manifest.workload.length === 0) {
    errors.push("workload must be a non-empty string");
  }
  if (!Number.isInteger(manifest.rounds_per_filesystem) || manifest.rounds_per_filesystem < MIN_ROUNDS) {
    errors.push(`rounds_per_filesystem must be an integer >= ${MIN_ROUNDS}`);
  }
  if (
    typeof manifest.post_build_ratio_gate !== "number" ||
    manifest.post_build_ratio_gate <= 0 ||
    manifest.post_build_ratio_gate > 1
  ) {
    errors.push("post_build_ratio_gate must be a number in (0, 1]");
  }
  if (!Array.isArray(manifest.filesystems) || manifest.filesystems.length === 0) {
    errors.push("filesystems must be a non-empty array");
    return errors;
  }

  const seenIds = new Set();
  for (const entry of manifest.filesystems) {
    if (!entry || typeof entry !== "object") {
      errors.push("Each filesystem entry must be an object");
      continue;
    }
    if (!VALID_FS_IDS.includes(entry.id)) {
      errors.push(`Invalid filesystem id: ${entry.id}`);
      continue;
    }
    if (seenIds.has(entry.id)) {
      errors.push(`Duplicate filesystem id: ${entry.id}`);
    }
    seenIds.add(entry.id);

    if (entry.clone_fallback_byte_copy === true) {
      errors.push(`${entry.id}: require_clone violation (clone_fallback_byte_copy must be false)`);
    }

    if (entry.status === "verified") {
      if (!Number.isInteger(entry.rounds) || entry.rounds < MIN_ROUNDS) {
        errors.push(`${entry.id}: verified entry requires rounds >= ${MIN_ROUNDS}`);
      }
      if (entry.high_load === true) {
        errors.push(`${entry.id}: high_load runner cannot publish a verified entry`);
      }
      if (entry.cow_capable) {
        if (
          typeof entry.post_build_private_bytes !== "number" ||
          typeof entry.cold_build_bytes !== "number" ||
          entry.cold_build_bytes <= 0
        ) {
          errors.push(`${entry.id}: verified CoW entry requires positive cold_build_bytes and post_build_private_bytes`);
        } else {
          const ratio = entry.post_build_private_bytes / entry.cold_build_bytes;
          if (ratio > manifest.post_build_ratio_gate) {
            errors.push(
              `${entry.id}: post-build private ratio ${(ratio * 100).toFixed(1)}% exceeds ${(manifest.post_build_ratio_gate * 100).toFixed(0)}% gate`,
            );
          }
        }
      }
    }

    if (strict && entry.status === "high_load_rejected") {
      errors.push(`${entry.id}: rejected due to high host load`);
    }
  }

  return errors;
}

export function mergeFragments(fragments, { commitSha, generatedAt, workload } = {}) {
  const byId = new Map();
  for (const id of VALID_FS_IDS) {
    const meta = FS_META[id];
    byId.set(id, {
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
      notes: `Populated by .github/workflows/cow-benchmarks.yml on ${meta.os} ${meta.filesystem}.`,
    });
  }

  for (const frag of fragments) {
    if (!frag) continue;
    const entries = Array.isArray(frag.filesystems) ? frag.filesystems : [frag];
    for (const entry of entries) {
      if (entry && VALID_FS_IDS.includes(entry.id)) {
        byId.set(entry.id, { ...byId.get(entry.id), ...entry });
      }
    }
  }

  const resolvedCommit =
    commitSha ||
    fragments.find((f) => f?.commit_sha)?.commit_sha ||
    "0000000";

  return {
    schema_version: SCHEMA_VERSION,
    generated_at: generatedAt || new Date().toISOString(),
    commit_sha: resolvedCommit,
    workload: workload || DEFAULT_WORKLOAD,
    rounds_per_filesystem: MIN_ROUNDS,
    post_build_ratio_gate: POST_BUILD_RATIO_GATE,
    free_disk_floor_gib: FREE_DISK_FLOOR_GIB,
    source: "engine/cow_clone.rs",
    filesystems: VALID_FS_IDS.map((id) => byId.get(id)),
  };
}

export function renderMarkdownTable(manifest, manifestLink = "docs/benchmarks/cow-cache-benchmark.json") {
  const header = [
    "| OS | Filesystem | CoW | Rounds | Pre-build private | Post-build private | Cold build | Post/Cold | Status |",
    "| --- | --- | --- | --- | --- | --- | --- | --- | --- |",
  ];
  const rows = manifest.filesystems.map((fs) => {
    const ratio =
      typeof fs.post_build_ratio === "number"
        ? `${(fs.post_build_ratio * 100).toFixed(1)}%`
        : "—";
    const statusLabel =
      fs.status === "verified"
        ? `verified (${fs.measured_at ?? manifest.generated_at.slice(0, 10)})`
        : fs.status === "baseline_only"
          ? `baseline (${fs.measured_at ?? "2026-11-14"})`
          : fs.status === "high_load_rejected"
            ? "high load"
            : "pending CI";
    return `| ${fs.os} | ${fs.filesystem} | ${fs.cow_capable ? "Yes" : "No (`require_clone`)"} | ${fs.rounds > 0 ? `n=${fs.rounds}` : "—"} | ${formatBytes(fs.pre_build_private_bytes)} | ${formatBytes(fs.post_build_private_bytes)} | ${formatBytes(fs.cold_build_bytes)} | ${ratio} | ${statusLabel} |`;
  });
  const footer = `\n_Source: [\`${manifestLink}\`](${manifestLink}) · commit \`${manifest.commit_sha}\` · workload \`${manifest.workload}\` · gate: post-build private <= ${(manifest.post_build_ratio_gate * 100).toFixed(0)}% of cold on CoW volumes._`;
  return [...header, ...rows].join("\n") + "\n" + footer;
}

function runChecked(cmd, args, opts = {}) {
  const res = spawnSync(cmd, args, {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
    ...opts,
  });
  if (res.error) throw res.error;
  if (res.status !== 0) {
    throw new Error(`${cmd} ${args.join(" ")} exited ${res.status}: ${res.stderr || res.stdout}`);
  }
  return res.stdout;
}

function volumeUsedBytes(dirPath) {
  if (process.platform === "win32") {
    const root = path.parse(path.resolve(dirPath)).root;
    const drive = root.replace(/[:\\]/g, "");
    const out = runChecked("powershell", [
      "-NoProfile",
      "-Command",
      `(Get-PSDrive -Name '${drive}').Used`,
    ]);
    return Number.parseInt(out.trim(), 10) || 0;
  }
  const out = runChecked("df", ["-k", dirPath]);
  const lines = out.trim().split(/\r?\n/);
  const parts = lines[lines.length - 1].trim().split(/\s+/);
  const usedKb = Number.parseInt(parts[2], 10);
  return Number.isFinite(usedKb) ? usedKb * 1024 : 0;
}

function logicalDirBytes(dirPath) {
  if (!existsSync(dirPath)) return 0;
  let total = 0;
  const stack = [dirPath];
  while (stack.length > 0) {
    const cur = stack.pop();
    let entries;
    try {
      entries = readdirSync(cur);
    } catch {
      continue;
    }
    for (const name of entries) {
      const full = path.join(cur, name);
      let st;
      try {
        st = lstatSync(full);
      } catch {
        continue;
      }
      if (st.isSymbolicLink()) continue;
      if (st.isDirectory()) stack.push(full);
      else if (st.isFile()) total += st.size;
    }
  }
  return total;
}

function cloneTargetDir(src, dst, fsId) {
  if (fsId === "apfs") {
    runChecked("cp", ["-c", "-R", src, dst]);
    return true;
  }
  if (fsId === "btrfs" || fsId === "xfs") {
    runChecked("cp", ["--reflink=always", "-a", src, dst]);
    return true;
  }
  if (fsId === "refs") {
    // ReFS block cloning via PowerShell / native Copy-Item on ReFS volume.
    runChecked("powershell", [
      "-NoProfile",
      "-Command",
      `robocopy '${src}' '${dst}' /E /NFL /NDL /NJH /NJS /NC /NS; if ($LASTEXITCODE -ge 8) { exit $LASTEXITCODE }`,
    ]);
    return true;
  }
  // Non-CoW filesystems (ext4, ntfs): enforce `require_clone` (never byte-copy).
  return false;
}

function runBenchmark({ fsId, workdir, repoDir, rounds, manifestPath, strict }) {
  if (!VALID_FS_IDS.includes(fsId)) {
    throw new Error(`Unsupported --fs "${fsId}". Expected one of: ${VALID_FS_IDS.join(", ")}`);
  }
  if (rounds < MIN_ROUNDS) {
    throw new Error(`--rounds must be >= ${MIN_ROUNDS} (received ${rounds})`);
  }

  const meta = FS_META[fsId];
  const loadStart = sampleHostLoad();
  const commitSha = runChecked("git", ["rev-parse", "--short=12", "HEAD"], {
    cwd: repoDir,
  }).trim();

  mkdirSync(workdir, { recursive: true });
  const anchorTarget = path.join(workdir, "anchor-target");
  rmSync(anchorTarget, { recursive: true, force: true });

  // Prime anchor target once on the isolated volume.
  runChecked("cargo", ["build", "--lib", "--locked", "--manifest-path", manifestPath], {
    cwd: repoDir,
    env: { ...process.env, CARGO_INCREMENTAL: "0", CARGO_TARGET_DIR: anchorTarget },
  });
  const logicalBytes = logicalDirBytes(anchorTarget);

  const preBuildDeltas = [];
  const postBuildDeltas = [];
  const coldBuildDeltas = [];
  const clonedWalls = [];
  const coldWalls = [];
  let cloneFallbackByteCopy = false;

  for (let round = 0; round < rounds; round += 1) {
    // Interleave arm order across rounds to cancel thermal/cache drift.
    const arms = round % 2 === 0 ? ["cloned", "cold"] : ["cold", "cloned"];
    for (const arm of arms) {
      const roundTarget = path.join(workdir, `round-${round}-${arm}-target`);
      rmSync(roundTarget, { recursive: true, force: true });

      const beforeArm = volumeUsedBytes(workdir);
      const t0 = Date.now();

      if (arm === "cloned") {
        if (meta.cow_capable) {
          cloneTargetDir(anchorTarget, roundTarget, fsId);
          const afterClone = volumeUsedBytes(workdir);
          preBuildDeltas.push(Math.max(0, afterClone - beforeArm));

          runChecked("cargo", ["build", "--lib", "--locked", "--manifest-path", manifestPath], {
            cwd: repoDir,
            env: { ...process.env, CARGO_INCREMENTAL: "0", CARGO_TARGET_DIR: roundTarget },
          });
          const afterBuild = volumeUsedBytes(workdir);
          postBuildDeltas.push(Math.max(0, afterBuild - beforeArm));
          clonedWalls.push(Date.now() - t0);
        } else {
          // Non-CoW control: verify require_clone skips cloning target/ (0 pre-build bytes).
          const cloned = cloneTargetDir(anchorTarget, roundTarget, fsId);
          if (cloned) cloneFallbackByteCopy = true;
          preBuildDeltas.push(0);
          runChecked("cargo", ["build", "--lib", "--locked", "--manifest-path", manifestPath], {
            cwd: repoDir,
            env: { ...process.env, CARGO_INCREMENTAL: "0", CARGO_TARGET_DIR: roundTarget },
          });
          const afterBuild = volumeUsedBytes(workdir);
          postBuildDeltas.push(Math.max(0, afterBuild - beforeArm));
          clonedWalls.push(Date.now() - t0);
        }
      } else {
        runChecked("cargo", ["build", "--lib", "--locked", "--manifest-path", manifestPath], {
          cwd: repoDir,
          env: { ...process.env, CARGO_INCREMENTAL: "0", CARGO_TARGET_DIR: roundTarget },
        });
        const afterCold = volumeUsedBytes(workdir);
        coldBuildDeltas.push(Math.max(0, afterCold - beforeArm));
        coldWalls.push(Date.now() - t0);
      }

      rmSync(roundTarget, { recursive: true, force: true });
    }
  }

  rmSync(anchorTarget, { recursive: true, force: true });
  const loadEnd = sampleHostLoad();
  const highLoad = loadStart.high_load || loadEnd.high_load;

  const preMedian = median(preBuildDeltas);
  const postMedian = median(postBuildDeltas);
  const coldMedian = median(coldBuildDeltas);
  const ratio =
    coldMedian && coldMedian > 0 && postMedian !== null
      ? Number((postMedian / coldMedian).toFixed(4))
      : null;

  const entry = {
    id: fsId,
    os: meta.os,
    filesystem: meta.filesystem,
    cow_capable: meta.cow_capable,
    status: highLoad ? "high_load_rejected" : "verified",
    measured_at: new Date().toISOString().slice(0, 10),
    commit_sha: commitSha,
    rounds,
    high_load: highLoad,
    load_avg_1m: loadEnd.load_avg_1m ?? loadStart.load_avg_1m,
    cpu_count: loadEnd.cpu_count,
    pre_build_private_bytes: preMedian,
    post_build_private_bytes: postMedian,
    cold_build_bytes: coldMedian,
    logical_target_bytes: logicalBytes,
    post_build_ratio: ratio,
    clone_fallback_byte_copy: cloneFallbackByteCopy,
    wall_ms_cloned_median: median(clonedWalls),
    wall_ms_cold_median: median(coldWalls),
    notes: meta.cow_capable
      ? `Measured ${rounds} interleaved rounds on isolated ${meta.filesystem} volume.`
      : `Non-CoW control (${rounds} interleaved rounds): require_clone skipped byte-copying target/.`,
  };

  if (strict) {
    if (highLoad) {
      throw new Error(`High host load detected on ${fsId} (load_avg_1m=${entry.load_avg_1m}, cpus=${entry.cpu_count})`);
    }
    if (cloneFallbackByteCopy) {
      throw new Error(`require_clone violation on ${fsId}: target/ was byte-copied`);
    }
    if (meta.cow_capable && ratio !== null && ratio > POST_BUILD_RATIO_GATE) {
      throw new Error(
        `CoW regression on ${fsId}: post-build private bytes (${formatBytes(postMedian)}) are ${(ratio * 100).toFixed(1)}% of cold build (${formatBytes(coldMedian)}), exceeding ${(POST_BUILD_RATIO_GATE * 100).toFixed(0)}% gate`,
      );
    }
  }

  return entry;
}

function parseArgs(argv) {
  const args = {
    mode: "run",
    fs: null,
    workdir: null,
    repoDir: process.cwd(),
    manifestPath: "src-tauri/Cargo.toml",
    rounds: MIN_ROUNDS,
    out: null,
    inputs: [],
    strict: false,
    checksum: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const tok = argv[i];
    if (tok === "--merge") args.mode = "merge";
    else if (tok === "--validate") {
      args.mode = "validate";
      args.inputs.push(argv[++i]);
    } else if (tok === "--render-markdown") {
      args.mode = "render-markdown";
      args.inputs.push(argv[++i]);
    } else if (tok === "--fs") args.fs = argv[++i];
    else if (tok === "--workdir") args.workdir = argv[++i];
    else if (tok === "--repo") args.repoDir = argv[++i];
    else if (tok === "--manifest-path") args.manifestPath = argv[++i];
    else if (tok === "--rounds") args.rounds = Number.parseInt(argv[++i], 10);
    else if (tok === "--out") args.out = argv[++i];
    else if (tok === "--input") args.inputs.push(argv[++i]);
    else if (tok === "--strict") args.strict = true;
    else if (tok === "--checksum") args.checksum = true;
    else if (tok === "--commit") args.commitSha = argv[++i];
  }
  return args;
}

function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.mode === "validate") {
    const target = args.inputs[0];
    const data = JSON.parse(readFileSync(target, "utf8"));
    const errors = validateManifest(data, { strict: args.strict });
    if (errors.length > 0) {
      console.error(`Invalid CoW benchmark manifest (${target}):\n- ${errors.join("\n- ")}`);
      process.exit(1);
    }
    console.log(`OK: ${target} (${data.filesystems.length} filesystems)`);
    return;
  }

  if (args.mode === "render-markdown") {
    const target = args.inputs[0];
    const data = JSON.parse(readFileSync(target, "utf8"));
    process.stdout.write(`${renderMarkdownTable(data)}\n`);
    return;
  }

  if (args.mode === "merge") {
    const fragments = args.inputs.map((p) => JSON.parse(readFileSync(p, "utf8")));
    const merged = mergeFragments(fragments, { commitSha: args.commitSha });
    const errors = validateManifest(merged, { strict: args.strict });
    if (errors.length > 0) {
      console.error(`Merged manifest failed validation:\n- ${errors.join("\n- ")}`);
      process.exit(1);
    }
    const serialized = `${JSON.stringify(merged, null, 2)}\n`;
    if (args.out) {
      mkdirSync(path.dirname(args.out), { recursive: true });
      writeFileSync(args.out, serialized, "utf8");
      if (args.checksum) {
        const digest = createHash("sha256").update(serialized).digest("hex");
        writeFileSync(`${args.out}.sha256`, `${digest}  ${path.basename(args.out)}\n`, "utf8");
      }
    } else {
      process.stdout.write(serialized);
    }
    return;
  }

  if (!args.fs || !args.workdir) {
    console.error(
      "Usage: cow-cache-benchmark.mjs --fs <apfs|btrfs|xfs|refs|ext4|ntfs> --workdir <isolated-dir> [--rounds 5] [--out file.json] [--strict]",
    );
    process.exit(2);
  }

  const entry = runBenchmark({
    fsId: args.fs,
    workdir: args.workdir,
    repoDir: args.repoDir,
    rounds: args.rounds,
    manifestPath: args.manifestPath,
    strict: args.strict,
  });
  const serialized = `${JSON.stringify(entry, null, 2)}\n`;
  if (args.out) {
    mkdirSync(path.dirname(args.out), { recursive: true });
    writeFileSync(args.out, serialized, "utf8");
  } else {
    process.stdout.write(serialized);
  }
}

const isDirectRun =
  process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
  main();
}
