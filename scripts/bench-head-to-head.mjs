#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Head-to-head desktop benchmark on Linux: the same outside observer for every app.
 *
 * Each app gets a copy of a prepared profile (or an empty one) and its own virtual display (Xvfb), opens the
 * same repository, and is judged only by what reaches the screen. No app is
 * asked whether it is ready, so none can flatter itself.
 *
 *   first_window  spawn until the picture first changes
 *   ready         spawn until the picture reaches, and stays in, the state it
 *                 has at the end of a fixed watch. The watch is the same length
 *                 for every app, so a still splash screen is not "loaded"
 *   graph         the same, for the commit list alone (`graphRect`)
 *   status        a tracked file is modified, until the part of the window that
 *                 lists changed files changes (`statusRect`), so a clock or a
 *                 gauge elsewhere does not count. Each round waits a
 *                 different time first, so an app that polls is met at
 *                 different points of its cycle
 *   scroll        distinct pictures per second while the wheel turns
 *   memory        proportional resident memory (PSS) of the app's whole process
 *                 tree, at the end of the watch
 *
 * Runs are interleaved: every round runs each app once, and the starting app
 * moves on by one each round, so drift on the host reaches all of them.
 *
 * The config lists apps and repositories (see docs/parity/runs/README.md):
 *   { "apps": [{ "id", "name", "version", "argv": ["...", "{repo}"], "env": {},
 *                "profile": "<folder copied in, may hold {repoId}>",
 *                "scrollAt": [x, y], "statusRect": [x, y, width, height],
 *                "graphRect": [x, y, width, height] }],
 *     "repos": [{ "id", "url", "path", "touch": "<tracked file>",
 *                 "watchMs": 15000 }] }
 *
 * Read an app's licence before adding it. Some forbid benchmarking.
 *
 * Usage:
 *   node scripts/bench-head-to-head.mjs --config <file> --json <file>
 *     [--rounds 5] [--shots <dir>] [--app <id>] [--repo <id>]
 *
 * Xvfb draws in software, so scroll rates compare apps under software drawing
 * and are not what a machine with a GPU shows.
 */

import { spawn, spawnSync } from "node:child_process";
import { closeSync, cpSync, fstatSync, mkdirSync, mkdtempSync, openSync, readFileSync, readSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { isolatedEnv, summarizeNs } from "./bench-startup.mjs";

const WIDTH = 1440;
const HEIGHT = 900;
const POLL_MS = 8;
const SETTLE_MS = 2500;
const WATCH_MS = 15_000;
/** The picture is compared in tiles of this many samples each way. */
const TILE = 8;
/** Two pictures are the same state when at most this share of tiles differ: a gauge or a caret may tick. */
export const SAME_STATE = 0.02;
const STATUS_TIMEOUT_MS = 20_000;
const SCROLL_MS = 3000;
/** Fewer changed samples than this is a blinking caret or a spinner tick, not a new picture. */
export const MIN_CHANGED = 40;

const sleep = (/** @type {number} */ ms) => new Promise((r) => setTimeout(r, ms));
const now = () => Number(process.hrtime.bigint()) / 1e6;

/**
 * How many sampled pixels differ between two frames.
 * @param {Uint32Array} a @param {Uint32Array} b
 */
export function changedSamples(a, b) {
  let n = 0;
  for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) n += 1;
  return n;
}

/**
 * One number per tile of a frame, so a whole startup can be kept in memory.
 * @param {Uint32Array} frame @param {number} columns samples per row
 */
export function tiles(frame, columns) {
  const across = Math.ceil(columns / TILE);
  const out = new Uint32Array(across * Math.ceil(frame.length / columns / TILE));
  for (let i = 0; i < frame.length; i += 1) {
    const t = Math.floor(Math.floor(i / columns) / TILE) * across + Math.floor((i % columns) / TILE);
    out[t] = Math.imul(out[t] ^ frame[i], 16777619) + 1;
  }
  return out;
}

/**
 * The tiles that lie inside a part of the window.
 * @param {number[]} rect x, y, width and height in pixels
 */
export function tilesIn([left, top, width, height]) {
  const side = TILE * 3;
  const across = Math.ceil(WIDTH / side);
  const out = [];
  for (let y = Math.ceil(top / side); (y + 1) * side <= top + height; y += 1) {
    for (let x = Math.ceil(left / side); (x + 1) * side <= left + width; x += 1) out.push(y * across + x);
  }
  return out;
}

/**
 * When the window first drew, and when it reached the state it ended in.
 * @param {{ at: number, tiles: Uint32Array }[]} states every picture seen, in order
 */
export function startupTimes(states) {
  if (states.length === 0) return null;
  const end = states[states.length - 1].tiles;
  let ready = states.length - 1;
  while (ready > 0 && changedSamples(states[ready - 1].tiles, end) <= end.length * SAME_STATE) ready -= 1;
  return { firstWindowMs: states[0].at, readyMs: states[ready].at };
}

/**
 * Every app once per round; the order rotates.
 * @template T @param {T[]} apps @param {number} rounds
 */
export function schedule(apps, rounds) {
  return Array.from({ length: rounds }, (_, r) => apps.map((_a, i) => apps[(i + r) % apps.length]));
}

/** Reads the Xvfb framebuffer file. Sampling every 3rd pixel of every 3rd row sees one changed glyph. */
class Screen {
  /** @param {string} file */
  constructor(file) {
    this.fd = openSync(file, "r");
    const size = fstatSync(this.fd).size;
    this.raw = Buffer.alloc(size);
    readSync(this.fd, this.raw, 0, size, 0);
    // XWD header: size at 0, bytes per line at 48, colour map entries at 76 (12 bytes each).
    this.stride = this.raw.readUInt32BE(48);
    this.offset = this.raw.readUInt32BE(0) + this.raw.readUInt32BE(76) * 12;
  }
  /** @param {number[]} rect x, y, width and height of the part to read */
  frame([left, top, width, height] = [0, 0, WIDTH, HEIGHT]) {
    readSync(this.fd, this.raw, 0, this.raw.length, 0);
    const out = new Uint32Array(Math.ceil(width / 3) * Math.ceil(height / 3));
    let n = 0;
    for (let y = top; y < top + height; y += 3) {
      const row = this.offset + y * this.stride;
      for (let x = left; x < left + width; x += 3) out[n++] = this.raw.readUInt32LE(row + x * 4) & 0xffffff;
    }
    return out;
  }
  /** Binary PPM, readable by most image tools. */
  ppm() {
    this.frame();
    const body = Buffer.alloc(WIDTH * HEIGHT * 3);
    let n = 0;
    for (let y = 0; y < HEIGHT; y += 1) {
      for (let x = 0; x < WIDTH; x += 1) {
        const p = this.raw.readUInt32LE(this.offset + y * this.stride + x * 4);
        body[n++] = (p >> 16) & 255;
        body[n++] = (p >> 8) & 255;
        body[n++] = p & 255;
      }
    }
    return Buffer.concat([Buffer.from(`P6\n${WIDTH} ${HEIGHT}\n255\n`), body]);
  }
  close() {
    closeSync(this.fd);
  }
}

/**
 * Keeps every distinct picture for a fixed time.
 * @param {Screen} screen @param {number} start @param {number} watchMs @param {Uint32Array} blank
 */
async function watchStartup(screen, start, watchMs, blank) {
  /** @type {{ at: number, tiles: Uint32Array }[]} */
  const states = [];
  let last = blank;
  while (now() - start < watchMs) {
    const frame = screen.frame();
    const at = now() - start;
    if (changedSamples(last, frame) >= MIN_CHANGED) {
      states.push({ at, tiles: tiles(frame, Math.ceil(WIDTH / 3)) });
      last = frame;
    }
    await sleep(POLL_MS);
  }
  return states;
}

/**
 * Waits until nothing in a part of the screen has changed for `quietMs`.
 * Null when it never held still, because a change after that proves nothing.
 * @param {Screen} screen @param {number[]} rect @param {number} quietMs @param {number} timeoutMs
 */
async function holdStill(screen, rect, quietMs, timeoutMs) {
  const start = now();
  let since = start;
  let last = screen.frame(rect);
  while (now() - since < quietMs && now() - start < timeoutMs) {
    const frame = screen.frame(rect);
    if (changedSamples(last, frame) > 0) since = now();
    last = frame;
    await sleep(POLL_MS);
  }
  return now() - since >= quietMs ? last : null;
}

/** Undoes the run in progress when the harness itself is stopped. @type {(() => void) | null} */
let abandon = null;

/** @param {string} marker an environment entry every process of the app inherits */
function processTree(marker) {
  const pids = [];
  for (const pid of readdirSync("/proc")) {
    if (!/^\d+$/.test(pid)) continue;
    try {
      if (readFileSync(`/proc/${pid}/environ`, "latin1").split("\0").includes(marker)) pids.push(Number(pid));
    } catch {
      // Gone, or not ours.
    }
  }
  return pids;
}

/** @param {number[]} pids */
function pssBytes(pids) {
  let total = 0;
  for (const pid of pids) {
    try {
      total += Number(/^Pss:\s+(\d+) kB/m.exec(readFileSync(`/proc/${pid}/smaps_rollup`, "utf8"))?.[1] ?? 0) * 1024;
    } catch {
      // Exited while being read.
    }
  }
  return total;
}

/**
 * How long a round waits before the file change. Without this every round hits
 * an app that polls at the same point of its cycle, and N rounds are one sample.
 * @param {number} round
 */
export const statusDelayMs = (round) => (round * 2_300) % 10_000;

/** @param {any} app @param {any} repo @param {string | null} shot @param {number} round */
async function runOnce(app, repo, shot, round) {
  const part = app.graphRect ? tilesIn(app.graphRect) : null;
  // No tiles would compare equal in every picture, and time nothing.
  if (part?.length === 0) throw new Error(`${app.id}: graphRect is smaller than one tile`);
  const touched = path.join(repo.path, repo.touch);
  const original = readFileSync(touched);
  const dir = mkdtempSync(path.join(os.tmpdir(), "h2h-"));
  const display = `:${90 + Math.floor(Number(process.hrtime.bigint() % 900n))}`;
  const xvfb = spawn("Xvfb", [display, "-screen", "0", `${WIDTH}x${HEIGHT}x24`, "-fbdir", dir, "-nolisten", "tcp"], { stdio: "ignore" });
  const marker = `H2H_RUN=${path.basename(dir)}`;
  const signalApp = (/** @type {NodeJS.Signals} */ signal) => {
    for (const pid of processTree(marker)) {
      try {
        process.kill(pid, signal);
      } catch {
        // Already gone.
      }
    }
  };
  abandon = () => {
    try {
      writeFileSync(touched, original);
    } finally {
      signalApp("SIGKILL");
      xvfb.kill();
      rmSync(dir, { recursive: true, force: true });
    }
  };
  /** @type {Screen | null} */
  let screen = null;
  try {
    for (let i = 0; !screen; i += 1) {
      try {
        screen = new Screen(path.join(dir, "Xvfb_screen0"));
        if (screen.stride === 0) throw new Error("not ready");
      } catch (error) {
        screen = null;
        if (i > 200) throw error;
        await sleep(25);
      }
    }
    await sleep(300);
    const profile = path.join(dir, "profile");
    if (app.profile) cpSync(app.profile.replaceAll("{repoId}", repo.id), profile, { recursive: true });
    const env = { ...isolatedEnv(profile), DISPLAY: display, LIBGL_ALWAYS_SOFTWARE: "1", [marker.split("=")[0]]: marker.split("=")[1] };
    const argv = app.argv.map((/** @type {string} */ a) => a.replaceAll("{repo}", repo.path));
    const blank = screen.frame();
    const start = now();
    const child = spawn(argv[0], argv.slice(1), { env: { ...env, ...app.env }, cwd: repo.path, stdio: "ignore" });
    /** @type {Error | null} */
    let failed = null;
    child.on("error", (e) => (failed = e));
    const watchMs = repo.watchMs ?? WATCH_MS;
    const states = await watchStartup(screen, start, watchMs, blank);
    if (failed) throw failed;
    const times = startupTimes(states);
    if (!times) throw new Error("nothing was drawn");
    const graph = part && startupTimes(states.map((s) => ({ at: s.at, tiles: Uint32Array.from(part, (t) => s.tiles[t]) })));
    const memory = pssBytes(processTree(marker));
    if (shot) writeFileSync(shot, screen.ppm());

    // Wheel over the middle of the window, where every app here lists commits.
    const at = app.scrollAt ?? [WIDTH / 2, HEIGHT / 2];
    const xdo = (/** @type {(string | number)[]} */ ...args) => spawnSync("xdotool", args.map(String), { env: { ...process.env, DISPLAY: display } });
    xdo("mousemove", ...at);
    await sleep(500);
    const wheel = spawn("xdotool", ["click", "--repeat", "180", "--delay", "16", "5"], { env: { ...process.env, DISPLAY: display }, stdio: "ignore" });
    let frames = 0;
    let last = screen.frame();
    const scrollStart = now();
    while (now() - scrollStart < SCROLL_MS) {
      const frame = screen.frame();
      if (changedSamples(last, frame) >= MIN_CHANGED) {
        frames += 1;
        last = frame;
      }
      await sleep(1);
    }
    wheel.kill();
    if (shot) writeFileSync(shot.replace(/\.ppm$/, "-scrolled.ppm"), screen.ppm());

    // Let that part hold still first, so the change seen is the file's.
    // With no such part named, or one that never holds still, this is not measured.
    // The round's own wait comes before that, so nothing can change between the
    // quiet picture and the file.
    await sleep(500 + statusDelayMs(round));
    const rect = app.statusRect;
    const before = rect ? await holdStill(screen, rect, SETTLE_MS, 10_000) : null;
    /** @type {number | null} */
    let statusMs = null;
    if (before) {
      const statusStart = now();
      writeFileSync(touched, Buffer.concat([original, Buffer.from("\nbench\n")]));
      while (statusMs === null && now() - statusStart < STATUS_TIMEOUT_MS) {
        if (changedSamples(before, screen.frame(rect)) >= MIN_CHANGED) statusMs = now() - statusStart;
        else await sleep(POLL_MS);
      }
      await sleep(400);
      if (shot) writeFileSync(shot.replace(/\.ppm$/, "-status.ppm"), screen.ppm());
    }
    return {
      ...times,
      // False when the last state arrived in the closing seconds: the watch was too short to trust.
      held: times.readyMs < watchMs - SETTLE_MS,
      graphMs: graph && graph.readyMs < watchMs - SETTLE_MS ? graph.readyMs : null,
      memoryBytes: memory,
      scrollFps: (frames * 1000) / SCROLL_MS,
      statusMs,
    };
  } finally {
    try {
      writeFileSync(touched, original);
    } finally {
      signalApp("SIGTERM");
      await sleep(400);
      signalApp("SIGKILL");
      await sleep(400);
      screen?.close();
      xvfb.kill();
      await sleep(100);
      rmSync(dir, { recursive: true, force: true });
      abandon = null;
    }
  }
}

/** @param {any[]} runs @param {string} field */
function summary(runs, field) {
  const values = runs.map((r) => r[field]).filter((v) => typeof v === "number");
  if (values.length === 0) return null;
  const s = summarizeNs(values);
  return { n: s.n, min: s.min_ns, median: s.p50_ns, max: s.max_ns, spread: s.max_ns - s.min_ns };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {Record<string, string>} */
  const opts = { rounds: "5" };
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i].replace(/^--/, "");
    if (!["config", "json", "rounds", "shots", "app", "repo"].includes(key)) throw new Error(`unknown argument: ${argv[i]}`);
    if (argv[i + 1] === undefined) throw new Error(`${argv[i]} requires a value`);
    opts[key] = argv[i + 1];
  }
  if (!opts.config || !opts.json) throw new Error("--config and --json are required");
  const rounds = Number(opts.rounds);
  if (!Number.isInteger(rounds) || rounds < 1) throw new Error("--rounds takes a whole number above 0");
  return { ...opts, config: opts.config, json: opts.json, shots: opts.shots, app: opts.app, repo: opts.repo, rounds };
}

/** @param {string[]} argv */
async function main(argv) {
  const opts = parseArgs(argv);
  for (const signal of /** @type {const} */ (["SIGINT", "SIGTERM"])) {
    process.once(signal, () => {
      abandon?.();
      process.exit(1);
    });
  }
  const config = JSON.parse(readFileSync(opts.config, "utf8"));
  const apps = config.apps.filter((/** @type {any} */ a) => !opts.app || a.id === opts.app);
  const repos = config.repos.filter((/** @type {any} */ r) => !opts.repo || r.id === opts.repo);
  if (opts.shots) mkdirSync(opts.shots, { recursive: true });
  /** @type {any[]} */
  const results = [];
  for (const repo of repos) {
    /** @type {Map<string, any[]>} */
    const runs = new Map(apps.map((/** @type {any} */ a) => [a.id, []]));
    for (const [round, order] of schedule(apps, opts.rounds).entries()) {
      for (const app of /** @type {any[]} */ (order)) {
        const shot = opts.shots && round === 0 ? path.join(opts.shots, `${repo.id}-${app.id}.ppm`) : null;
        let run;
        try {
          run = await runOnce(app, repo, shot, round);
        } catch (error) {
          run = { error: String(error) };
        }
        runs.get(app.id)?.push(run);
        console.log(`${repo.id} round ${round + 1} ${app.id} ${JSON.stringify(run)}`);
      }
    }
    for (const app of apps) {
      const list = runs.get(app.id) ?? [];
      results.push({
        app: app.id,
        repo: repo.id,
        first_window_ms: summary(list, "firstWindowMs"),
        // Only runs that reached a lasting state; the rest stay in `runs`.
        ready_ms: summary(list.filter((/** @type {any} */ r) => r.held), "readyMs"),
        ready_held: list.every((/** @type {any} */ r) => r.held === true),
        graph_ms: summary(list, "graphMs"),
        memory_bytes: summary(list, "memoryBytes"),
        scroll_fps: summary(list, "scrollFps"),
        status_ms: summary(list, "statusMs"),
        runs: list,
      });
    }
  }
  // The default 1 MiB of output cuts the file list of a large repository short.
  const git = (/** @type {string} */ cwd, /** @type {string[]} */ ...args) => spawnSync("git", args, { cwd, encoding: "utf8", maxBuffer: 2 ** 28 }).stdout.trim();
  writeFileSync(
    opts.json,
    `${JSON.stringify(
      {
        schema: 1,
        date: new Date().toISOString().slice(0, 10),
        rounds: opts.rounds,
        host: { os: `${os.type()} ${os.release()}`, arch: process.arch, cpu: os.cpus()[0]?.model, cpus: os.cpus().length, memory_bytes: os.totalmem(), load1: os.loadavg()[0] },
        display: `Xvfb ${WIDTH}x${HEIGHT}, software drawing`,
        apps: apps.map((/** @type {any} */ a) => ({ id: a.id, name: a.name, version: a.version, sha256: a.sha256 })),
        repos: repos.map((/** @type {any} */ r) => ({ id: r.id, url: r.url, head: git(r.path, "rev-parse", "HEAD"), commits: Number(git(r.path, "rev-list", "--count", "HEAD")), files: git(r.path, "ls-files").split("\n").length })),
        results,
      },
      null,
      2,
    )}\n`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main(process.argv.slice(2));
