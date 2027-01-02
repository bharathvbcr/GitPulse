// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFile, spawn, spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, rmSync } from "node:fs";
import { mkdtemp, rm } from "node:fs/promises";
import { constants, tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";
import { createServer } from "vite";

const run = promisify(execFile);
const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const BROWSER_HARNESSES = Object.freeze(["diagnostics", "devmap", "pull-requests", "search", "conflicts", "uncommitted", "diff-history", "sidebar-graph", "reflog", "coverage", "health", "blame", "branches", "hygiene", "palette", "status", "tasks", "task-materials", "task-runs", "onboarding", "firebase", "delivery", "terminal", "terminal-shift", "impact", "secrets", "markdown", "html-preview", "svg-preview", "asset-viewer", "repo-tabs", "scroll-cue", "agent-composer", "agents", "agent-capacity", "repo-churn", "diff", "file-tree", "file-viewer", "editor-groups", "editor-margin", "github-panel", "fleet", "tab-switch", "send-to-agent", "frame-rate", "mutation-routing", "browser-session", "primitives", "settings", "appearance", "hidden-pane", "overview", "mavi", "rust-terminal", "terminal-rust"]);

/** `terminal-rust` is `terminal.html` on the engine the app uses by default; the page alone keeps xterm. */
export const pageOf = (/** @type {string} */ harness) => (harness === "terminal-rust" ? "terminal" : harness);

/**
 * How long one page may take, from server start to verdict.
 *
 * The cap is a hang detector, not a speed target. Every page fits a minute
 * except `tasks`, which drives the whole board — each editor, sheet, view and
 * route guard — through real waits, and already used ~56 of its 60 seconds on
 * an idle host. `tab-switch` mounts the whole App and makes ~80 settled waits,
 * which the WebKit runner's clamped timers stretch past a minute. `terminal`
 * runs the dock through its input, fit, renderer and synchronized-output
 * phases in one page, each with settled waits; the fit phase alone took ~72 s
 * and the synchronized-output phase (two seconds of frames in each of four
 * arms plus the real session) ~59 s cold. `coverage` took 48-53 s of its 60 on
 * the Linux runner (cold dependency optimisation, 163 checks) and timed out once
 * in three; it passed six of six with the cap lifted. `health` spends about 30
 * of its seconds in the auto-scan lifecycle checks, which wait out the product's
 * real 1.5 s settle a dozen times on purpose: 53 s on the development Mac, 57 s
 * and 61-69 s on the macOS CI runner with window focus on and off (probe runs
 * 44370388488: verdicts at 56.8, 56.7, 69.2 and 60.5 s), which a minute cannot
 * hold. `tasks` was 688 sequential checks, each behind real settled waits: 141 s
 * on the development Mac and 168 s (focus on) and 194 s (focus off) on the CI
 * runner, with every section within the same ratio of its local time. The 27
 * checks that watch the board for flicker (`harness/tasksChecks.js`, "A change
 * must not make the board blink") wait out refusals and the product's own
 * 1.5 s spacing on purpose and add about 45-60 s: 200 s of the old 300 on a
 * loaded development Mac, and an estimated 320 s on the Linux runner, so `tasks`
 * has 480. `repo-tabs`
 * runs 191 sequential checks plus a 12-phase rAF measurement loop (~45-62 s on
 * headless software WebKitGTK), and `terminal` took 243-270 s under software
 * WebKitGTK before about 58 checks were added. With 497 checks on Linux and 498
 * on the Mac, `terminal-rust` took 375.2 s and 396.4 s on the CI runners (run
 * 51909973285), and `terminal` took 365.7 s and 387.9 s. `terminal-rust` has 517
 * checks since, so 480 left too little for a slow runner and both have 580. That
 * is just under the 590 a scaled deadline may reach: the native runners refuse
 * more than 600.
 * `overview` runs 15 scenarios, and one that is stuck waits 40 s of its own, so it
 * has 120 to name two of them. `rust-terminal` opens some 200 terminals: 9 to 22 s
 * on a development Mac, and 113 s there without a graphics card, so it has 480 too.
 * A page that is long by design gets its own number here; the rest keep the minute, so a hang anywhere else is
 * still caught as fast.
 */
export const DEFAULT_DEADLINE_SECONDS = 60;
export const HARNESS_DEADLINE_SECONDS = Object.freeze(/** @type {Record<string, number>} */ ({ tasks: 480, health: 120, "tab-switch": 120, terminal: 580, "terminal-rust": 580, "terminal-shift": 120, "rust-terminal": 480, coverage: 120, "repo-tabs": 120, overview: 120 }));

/**
 * @param {string} harness
 * @param {Record<string, string | undefined>} [env]
 */
export function harnessDeadlineSeconds(harness, env = process.env) {
  const base = HARNESS_DEADLINE_SECONDS[harness] ?? DEFAULT_DEADLINE_SECONDS;
  const rawScale = env.GITPULSE_HARNESS_DEADLINE_SCALE;
  if (!rawScale) return base;
  const scale = Number(rawScale);
  if (!Number.isFinite(scale) || scale < 1 || scale > 5) return base;
  return Math.min(590, Math.ceil(base * scale));
}

/**
 * Watches the requests a page makes, so one that stops says on which side: a
 * request the server never answered, or a page that asked for nothing more.
 * @param {() => string} since seconds since the start, for the last request
 */
export function requestLog(since) {
  let count = 0;
  let last = "none";
  /** @type {Map<object, string>} */
  const open = new Map();
  let cut = 0;
  return {
    /** @param {{ url?: string }} request @param {import("node:events").EventEmitter & { writableFinished?: boolean }} response */
    seen(request, response) {
      count++;
      const url = request.url ?? "unknown";
      last = `${url} at ${since()}s`;
      open.set(response, url);
      response.once("close", () => {
        open.delete(response);
        if (!response.writableFinished) cut++;
      });
    },
    summary() {
      const waiting = [...open.values()];
      const more = waiting.length > 5 ? ` and ${waiting.length - 5} more` : "";
      return `${count} HTTP requests; last: ${last}; ${waiting.length ? `not answered: ${waiting.slice(0, 5).join(", ")}${more}` : "all answered"}${cut ? `; ${cut} cut off` : ""}`;
    },
  };
}

/** Rows a complete harness run reports; fewer means it stopped early. */
export const MIN_VERDICT_ROWS = 24;

/** The row floor for a run. A `?only=` filter runs part of the page by design,
 * so it is held to "at least one row, all passing" and its verdict says it was
 * filtered; it is never what the gate runs.
 * @param {string | undefined} [query]
 */
export function verdictRowFloor(query = process.env.GITPULSE_HARNESS_QUERY) {
  return query && /(^|&)only=/.test(query) ? 1 : MIN_VERDICT_ROWS;
}

/** What the gate appends to every harness URL: the caller's
 * `GITPULSE_HARNESS_QUERY`, and `render=software` when the native Linux
 * webview is told to render without a GPU (`LIBGL_ALWAYS_SOFTWARE=1`, as on
 * the CI runners). A page with a time budget reads it and says on its row
 * which budget it held a frame to (harness/frameBudget.ts).
 * @param {string} engine
 * @param {Record<string, string | undefined>} [env]
 * @param {string} [platform]
 */
export function harnessQuery(engine, env = process.env, platform = process.platform) {
  // Only the gate says how a page renders: a `render` the caller passed is
  // dropped, so it can neither claim nor hide software rendering. The page
  // reads it with URLSearchParams, which decodes keys (`%72ender` is
  // `render`), so the same parser decides what is dropped.
  // A URL parser drops ASCII tabs and newlines before it reads anything (`ren\tder` arrives as `render`), so
  // they go first here too.
  const query = (env.GITPULSE_HARNESS_QUERY ?? "").replace(/[\t\n\r]/g, "");
  const parts = query.split("&").filter(part => part && !new URLSearchParams(part).has("render"));
  if (engine === "webview" && platform === "linux" && env.LIBGL_ALWAYS_SOFTWARE === "1") parts.push("render=software");
  return parts.map(part => `&${part}`).join("");
}

/** A missing/partial verdict is a failure, even when Chrome exits normally.
 * @param {string} html
 * @param {number} [minRows]
 */
export function readBrowserVerdict(html, minRows = MIN_VERDICT_ROWS) {
  const encoded = /<html\b[^>]*\bdata-gp-result="([^"]*)"/.exec(html)?.[1];
  if (!encoded) throw new Error("Browser did not finish the diagnostics harness");
  /** @type {unknown} */
  const result = JSON.parse(decodeURIComponent(encoded));
  if (!result || typeof result !== "object" || !("results" in result) || !Array.isArray(result.results)) {
    throw new Error("Invalid browser verdict");
  }
  /** @type {unknown[]} */
  const rows = result.results;
  if (rows.length < minRows || rows.some(row => !row || typeof row !== "object" || !("pass" in row) || row.pass !== true)) {
    const error = new Error(`Browser regressions failed: ${JSON.stringify(result)}`);
    /** @type {any} */ (error).failedChecks = failedCheckNames(result, rows, minRows);
    throw error;
  }
  if ("genuineObserverShapes" in result && Array.isArray(result.genuineObserverShapes) && result.genuineObserverShapes.length) {
    console.log("genuineObserverShapes", JSON.stringify(result.genuineObserverShapes[0]));
  }
  // A harness that measured its own headroom says so on the way past. A green
  // run on a runner nobody can log into otherwise reports only that the margin
  // was positive, which is what let a fixture pass here and fail there.
  if ("diagnostics" in result && typeof result.diagnostics === "string") console.log("diagnostics:", result.diagnostics);
  return `${rows.length}/${rows.length} browser regressions passed${minRows < MIN_VERDICT_ROWS ? " (filtered run, not the gate)" : ""}`;
}

export function chromeBinary() {
  return process.env.CHROME_BIN || (process.platform === "darwin"
    ? "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
    : process.platform === "win32" ? "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe" : "google-chrome");
}

/**
 * Which browser engine executes the harness pages:
 * - `chrome`: headless Chromium/Chrome (cross-platform baseline)
 * - `webkit`: macOS system WKWebView via `scripts/webkit-regressions.swift`
 * - `webview`: GitPulse's Rust `tao`+`wry` runner (`examples/webview_regressions.rs`),
 *   driving WebKitGTK 4.1 on Linux (X11/Xvfb or headless Wayland) and WebView2 on Windows
 *
 * `--native` picks the OS's real shipping webview engine (`webkit` on macOS,
 * `webview` on Linux and Windows).
 *
 * @typedef {"chrome" | "webkit" | "webview"} BrowserEngine
 * @param {string[]} argv
 * @param {NodeJS.Platform} [platform]
 * @returns {BrowserEngine}
 */
export function resolveEngine(argv, platform = process.platform) {
  const webkit = argv.includes("--webkit");
  const native = argv.includes("--native");
  const webview = argv.includes("--webview");
  const engineIndex = argv.indexOf("--engine");
  const explicit = engineIndex === -1 ? null : argv[engineIndex + 1];
  const flags = [webkit && "--webkit", native && "--native", webview && "--webview", explicit !== null && "--engine"].filter(Boolean);
  if (flags.length > 1) throw new Error(`Use at most one engine selector (${flags.join(", ")})`);
  if (explicit !== null) {
    if (explicit === "chrome") return "chrome";
    if (explicit === "webkit") {
      if (platform !== "darwin") throw new Error("The WebKit regression runner requires macOS");
      return "webkit";
    }
    if (explicit === "webview") return "webview";
    if (explicit === "native") return platform === "darwin" ? "webkit" : "webview";
    throw new Error(`Unknown browser engine ${JSON.stringify(explicit)}; use chrome, webkit, webview, or native`);
  }
  if (webkit) {
    if (platform !== "darwin") throw new Error("The WebKit regression runner requires macOS");
    return "webkit";
  }
  if (webview) return "webview";
  if (native) return platform === "darwin" ? "webkit" : "webview";
  return "chrome";
}

/**
 * Human-readable engine name for error messages and CI annotations.
 * @param {BrowserEngine} engine
 * @param {NodeJS.Platform} [platform]
 */
export function engineDisplayName(engine, platform = process.platform) {
  if (engine === "chrome") return "Chrome";
  if (engine === "webkit") return "WebKit";
  if (platform === "linux") return "WebKitGTK";
  if (platform === "win32") return "WebView2";
  if (platform === "darwin") return "WKWebView (wry)";
  return "WebView";
}

/**
 * Path to the compiled `webview_regressions` example binary.
 * Honors `GITPULSE_WEBVIEW_RUNNER_BIN` and `CARGO_TARGET_DIR`.
 *
 * @param {NodeJS.Platform} [platform]
 * @param {Record<string, string | undefined>} [env]
 * @param {string} [repoRoot]
 */
export function nativeRunnerBinary(platform = process.platform, env = process.env, repoRoot = REPO_ROOT) {
  if (env.GITPULSE_WEBVIEW_RUNNER_BIN) return path.resolve(env.GITPULSE_WEBVIEW_RUNNER_BIN);
  const exe = platform === "win32" ? "webview_regressions.exe" : "webview_regressions";
  const targetDir = env.CARGO_TARGET_DIR
    ? path.resolve(repoRoot, env.CARGO_TARGET_DIR)
    : path.join(repoRoot, "src-tauri", "target");
  return path.join(targetDir, "debug", "examples", exe);
}

/** The locale the pages' checks are written in: "4,740", and `docs` sorted ahead of `README.md`. */
export const HARNESS_LOCALE = "en_US.UTF-8";

/**
 * The environment the native runner starts in.
 *
 * WebKitGTK takes the locale it formats and sorts text in from the
 * environment. The ubuntu runner image, like a bare container, has
 * `LANG=C.UTF-8`; the engine then resolves `en-US-u-va-posix`, a count reads
 * "4740" and names sort by code point, and the impact, secrets, file-tree and
 * fleet pages failed on that in every Linux run on main. So on Linux the
 * runner is started under {@link HARNESS_LOCALE}, whatever the caller's shell
 * has; the runner refuses a host where that did not take
 * (`host_refusal` in examples/webview_regressions.rs). WebView2 takes its
 * locale from Windows, not from these variables, so nothing is set there.
 *
 * @param {string} profileDir
 * @param {Record<string, string | undefined>} [env]
 * @param {NodeJS.Platform} [platform]
 * @returns {Record<string, string | undefined>}
 */
export function nativeRunnerEnv(profileDir, env = process.env, platform = process.platform) {
  const locale = platform === "linux" ? { LANG: HARNESS_LOCALE, LC_ALL: HARNESS_LOCALE } : {};
  return { ...env, ...locale, GITPULSE_WEBVIEW_PROFILE: profileDir };
}

/**
 * Ensures the Rust `tao`+`wry` regression runner is built once before the
 * harness loop runs.
 * @param {boolean} rebuild
 */
async function ensureNativeRunner(rebuild = false) {
  const binary = nativeRunnerBinary();
  if (!rebuild && existsSync(binary)) return binary;
  if (process.env.GITPULSE_WEBVIEW_RUNNER_BIN) {
    throw new Error(`GITPULSE_WEBVIEW_RUNNER_BIN does not exist: ${binary}`);
  }
  console.log("Building native webview runner (src-tauri example webview_regressions)...");
  await new Promise((resolve, reject) => {
    const child = spawn(
      "cargo",
      ["build", "--manifest-path", "src-tauri/Cargo.toml", "--locked", "--example", "webview_regressions"],
      { cwd: REPO_ROOT, stdio: "inherit" },
    );
    child.once("error", reject);
    child.once("exit", (code) => (code === 0 ? resolve(undefined) : reject(new Error(`cargo build --example webview_regressions exited ${code}`))));
  });
  if (!existsSync(binary)) {
    throw new Error(`Expected built native webview runner at ${binary}, but it was not found`);
  }
  return binary;
}

/** How Chrome is started. Chrome is its own process group, so its helpers can
 * be ended with it.
 *
 * `--enable-unsafe-swiftshader` lets a host with no GPU (the CI Linux runner)
 * fall back to software WebGL, which Chrome otherwise refuses. Without it the
 * terminal page's GPU checks stop at "this browser can create a WebGL2
 * context", which was reproduced here with `--disable-gpu`. Where a GPU
 * exists the flag changes nothing.
 * @param {string} chrome @param {string} profile @param {string} url
 */
export function chromeLaunch(chrome, profile, url) {
  return {
    file: chrome,
    args: [
      "--headless", `--user-data-dir=${profile}`, "--no-first-run",
      "--no-default-browser-check", "--disable-background-networking", "--window-size=1400,1000",
      "--enable-unsafe-swiftshader",
      url,
    ],
    /** @type {import('node:child_process').StdioOptions} */
    stdio: ["ignore", "ignore", "ignore"],
  };
}

/** The pid to signal to end Chrome's group, or null when it must not be signalled.
 *
 * The watchdog fires long after it was told Chrome's pid, so that number may
 * have been recycled. A `process.kill(-0)` is `kill(0)` (the watchdog's own
 * group) and `-1` is every process the user owns, so the id is checked, and the
 * process must still be a group leader whose command line carries this run's
 * unique profile directory. `readProcess` answers `{ pgid, command }` for a pid
 * or null when it is gone. Windows has no group to name, so only the id rule and
 * liveness apply there.
 * @param {number} chrome @param {string} profile @param {string} platform
 * @param {number} self @param {(pid: number) => ({ pgid: number, command: string } | null)} readProcess
 * @returns {number | null}
 */
export function chromeVictim(chrome, profile, platform, self, readProcess) {
  if (!Number.isInteger(chrome) || chrome <= 1 || chrome === self) return null;
  if (typeof profile !== "string" || profile.length < 2) return null;
  const info = readProcess(chrome);
  if (!info) return null;
  if (platform === "win32") return chrome;
  if (info.pgid !== chrome || !info.command.includes(profile)) return null;
  return -chrome;
}

/** Runs in its own process, polling the runner and the browser. When the
 * runner is gone it ends Chrome's whole process group and removes the profile.
 * It exits as soon as either side is gone, so it never outlives the pair.
 */
const WATCHDOG = `
const runner = Number(process.argv[1]), chrome = Number(process.argv[2]), profile = process.argv[3];
const alive = pid => {
  try {
    process.kill(pid, 0);
    if (process.platform === "linux") {
      try {
        const status = require("node:fs").readFileSync("/proc/" + pid + "/status", "utf8");
        if (/^State:\\s*Z/m.test(status)) return false;
      } catch {}
    }
    return true;
  } catch (e) {
    return e.code === "EPERM";
  }
};
const readProcess = pid => {
  try {
    const out = require("node:child_process").execFileSync("ps", ["-o", "pgid=,command=", "-p", String(pid)], { encoding: "utf8" }).trim();
    const match = /^(\\d+)\\s+(.*)$/s.exec(out);
    return match ? { pgid: Number(match[1]), command: match[2] } : null;
  } catch { return null; }
};
${chromeVictim.toString()}
const tick = setInterval(() => {
  if (alive(runner)) { if (!alive(chrome)) process.exit(0); return; }
  clearInterval(tick);
  const victim = chromeVictim(chrome, profile, process.platform, process.pid, readProcess);
  if (victim !== null) {
    try { process.kill(victim, "SIGKILL"); } catch {}
  } else if (alive(chrome)) {
    const info = readProcess(chrome);
    if (info && info.command.includes(profile)) {
      try { process.kill(chrome, "SIGKILL"); } catch {}
    }
  }
  try { require("node:fs").rmSync(profile, { recursive: true, force: true, maxRetries: 5 }); } catch {}
  process.exit(0);
}, 200);
`;

/** Starts Chrome so that it cannot outlive this runner.
 *
 * `finally` covers every way a harness ends inside this process, but not this
 * process being killed — Ctrl-C, a CI step timeout, a SIGKILL — and a plain
 * headless Chrome survives its parent: one was found still running three days
 * after its run. `--remote-debugging-pipe` does not help: measured with Chrome
 * 154, the browser keeps running after the pipe's other end closes. So a
 * detached watchdog, which SIGKILL of the runner cannot reach, ends it.
 * @param {string} chrome @param {string} profile @param {string} url
 */
export function startChrome(chrome, profile, url) {
  const launch = chromeLaunch(chrome, profile, url);
  const child = spawn(launch.file, launch.args, { stdio: launch.stdio, detached: process.platform !== "win32" });
  if (child.pid) {
    spawn(process.execPath, ["-e", WATCHDOG, String(process.pid), String(child.pid), profile], { detached: true, stdio: "ignore" }).unref();
  }
  return child;
}

/** How much of a browser runner's stderr an early exit reports. */
const STDERR_KEPT = 2000;

/** The error for a browser that ended before writing a verdict. It carries
 * what the runner printed: the WebKit runner refuses a host it cannot measure
 * (Reduce Motion on) with a reason, and a bare exit code hid it.
 * @param {string} engine @param {number | null} code @param {string} stderr @param {NodeJS.Signals | null} [signal]
 */
export function browserExitMessage(engine, code, stderr, signal = null) {
  const said = stderr.trim();
  const status = code !== null ? String(code) : signal ? `signal ${signal}` : "null";
  return `${engine} exited before the verdict (${status})${said ? `: ${said}` : ""}`;
}

/** What a signal or an uncaught error must still undo: the live browser and
 * its profile. `finally` does it for every other exit.
 * @type {Set<() => void>}
 */
const live = new Set();

function undoLive() {
  for (const undo of live) {
    try { undo(); } catch { /* the next one still runs */ }
  }
  live.clear();
}

/** Terminates a child process and its process group/tree (Unix PGID or Windows `taskkill /T`).
 * @param {import('node:child_process').ChildProcess | undefined} child
 * @param {boolean} groupLeader
 */
function killBrowserProcess(child, groupLeader) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  if (groupLeader && typeof child.pid === "number" && child.pid > 1) {
    if (process.platform === "win32") {
      try {
        const res = spawnSync("taskkill", ["/T", "/F", "/PID", String(child.pid)], { stdio: "ignore", timeout: 5_000 });
        if (res.status === 0) return;
      } catch { /* fall through to direct kill */ }
    } else {
      try { process.kill(-child.pid, "SIGKILL"); return; } catch { /* fall through to direct kill */ }
    }
  }
  try { child.kill("SIGKILL"); } catch { /* already gone */ }
}

/**
 * Waits for a killed child process to close without hanging forever if an
 * escaped grandchild (e.g. WebKitGTK/bwrap helper) still holds the stderr pipe.
 * @param {import('node:child_process').ChildProcess} child
 * @param {number} [graceMs]
 * @param {number} [maxWaitMs]
 */
export function waitForProcessClose(child, graceMs = 250, maxWaitMs = 3_000) {
  if (child.exitCode !== null || child.signalCode !== null) {
    child.stderr?.destroy();
    return Promise.resolve();
  }
  return new Promise((resolve) => {
    let settled = false;
    /** @type {ReturnType<typeof setTimeout> | undefined} */
    let exitTimer;
    const finish = () => {
      if (settled) return;
      settled = true;
      clearTimeout(exitTimer);
      clearTimeout(hardTimer);
      child.off("close", finish);
      child.off("exit", onExit);
      child.stderr?.destroy();
      resolve(undefined);
    };
    const onExit = () => {
      exitTimer = setTimeout(finish, graceMs);
      exitTimer.unref?.();
    };
    const hardTimer = setTimeout(finish, maxWaitMs);
    hardTimer.unref?.();
    child.once("close", finish);
    child.once("exit", onExit);
  });
}

/**
 * Removes an ephemeral temp directory. On Windows, `msedgewebview2.exe` can hold
 * profile file handles briefly after teardown, so retry patiently and warn
 * rather than failing an already-passing run on lingering EBUSY/EPERM.
 * @param {string} targetPath
 */
async function removeTempDirSafe(targetPath) {
  try {
    await rm(targetPath, { recursive: true, force: true, maxRetries: 10, retryDelay: 150 });
  } catch (error) {
    const code = /** @type {NodeJS.ErrnoException} */ (error)?.code;
    if (process.platform === "win32" && (code === "EBUSY" || code === "EPERM" || code === "ENOTEMPTY")) {
      console.warn(`Warning: could not fully remove temp dir ${targetPath} (${code}); continuing.`);
      return;
    }
    throw error;
  }
}

/** How long the first start of the Swift tools on a machine may take. */
export const SWIFT_COLD_START_MS = 120_000;

/** Starts the Swift tools once, before any page's deadline runs. Their first
 * start on a fresh machine reads the whole toolchain from disk: it took more
 * than the 10 seconds a page allows for it, and the first page of a sweep
 * failed without being opened.
 * @param {BrowserEngine} engine
 * @param {(file: string, args: string[], options: { timeout: number }) => Promise<unknown>} [start]
 */
export async function warmSwiftToolchain(engine, start = run) {
  if (engine !== "webkit") return;
  try {
    await start("xcrun", ["swift", "--version"], { timeout: SWIFT_COLD_START_MS });
  } catch (error) {
    const killed = /** @type {any} */ (error)?.killed === true;
    const reason = killed ? `no answer within ${SWIFT_COLD_START_MS / 1000} seconds` : error instanceof Error ? error.message : String(error);
    throw new Error(`The Swift tools did not start: ${reason}`, { cause: error });
  }
}

/** @param {string} harness @param {BrowserEngine} engine @param {string | null} [nativeBinary] @param {string | null} [sharedViteCacheDir] */
async function runHarness(harness, engine, nativeBinary = null, sharedViteCacheDir = null) {
  const seconds = harnessDeadlineSeconds(harness);
  const profile = await mkdtemp(path.join(tmpdir(), "gitpulse-browser-"));
  const detachedGroup = engine === "chrome" || engine === "webview";
  const undo = () => {
    killBrowserProcess(browser, detachedGroup);
    rmSync(profile, { recursive: true, force: true, maxRetries: 3 });
  };
  live.add(undo);
  /** @type {import('vite').ViteDevServer | undefined} */
  let server;
  const reportPath = `/__gp_result/${randomUUID()}`;
  /** @type {import('node:child_process').ChildProcess | undefined} */
  let browser;
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let deadline;
  const started = Date.now();
  const since = () => ((Date.now() - started) / 1000).toFixed(1);
  const requests = requestLog(since);
  /** The page's own account of how far it got (harness/progress.ts), with when. */
  const progress = { first: "", last: "" };
  /** When the server finished starting, for the timing line. */
  let listening = "";
  /** @type {import('vite').Plugin} */
  const receiver = { name: "gitpulse-browser-verdict" };
  /** @type {(err: Error) => void} */
  let rejectCompleted = () => {};
  const startDeadline = () => {
    clearTimeout(deadline);
    deadline = setTimeout(
      () => rejectCompleted(new Error(`Browser did not finish within ${seconds} seconds (${requests.summary()}; ${progress.last ? `page progress: ${progress.last}` : "the page reported no check"}${listening ? `; server listening at ${listening}s` : "; server not yet listening"})`)),
      seconds * 1000,
    );
  };
  const completed = new Promise((resolve, reject) => {
    rejectCompleted = reject;
    if (engine !== "webview") startDeadline();
    receiver.configureServer = (server) => {
      server.middlewares.use((request, response, next) => { requests.seen(request, response); next(); });
      server.middlewares.use(reportPath.replace("/__gp_result/", "/__gp_progress/"), (request, response) => {
        let body = "";
        request.setEncoding("utf8");
        request.on("data", chunk => { if (body.length < 4096) body += chunk; });
        request.on("end", () => {
          response.end("ok");
          try {
            const beat = JSON.parse(body);
            const text = `${beat.count} checks at ${since()}s, last: ${String(beat.name).slice(0, 160)}`;
            if (process.env.GITPULSE_HARNESS_BEATS) console.log("beat:", text);
            progress.first ||= text;
            progress.last = text;
          } catch { /* advisory */ }
        });
      });
      server.middlewares.use(reportPath, (request, response) => {
      if (request.method !== "POST") { response.statusCode = 405; response.end(); return; }
      let html = "";
      request.setEncoding("utf8");
      request.on("data", chunk => {
        html += chunk;
        if (html.length > 8 * 1024 * 1024) { request.destroy(); reject(new Error("Browser verdict exceeded 8 MiB")); }
      });
      request.on("error", reject);
      request.on("end", () => {
        response.end("received");
        try { resolve(readBrowserVerdict(html, verdictRowFloor())); } catch (error) { reject(error); }
      });
      });
    };
  });
  // Attach a handler before server startup can fail or exceed the deadline.
  void completed.catch(() => {});
  try {
    const sharedCache = Boolean(process.env.GITPULSE_VITE_CACHE_DIR || sharedViteCacheDir);
    const optimizeEntries = process.env.GITPULSE_HARNESS_ENTRIES_ONLY === "1"
      ? [`harness/${pageOf(harness)}.html`]
      : sharedCache
        ? ["harness/*.html", "src/lib/components/**/*.svelte"]
        : [`harness/${pageOf(harness)}.html`, "src/lib/components/**/*.svelte"];
    server = await createServer({
      plugins: [receiver],
      cacheDir: process.env.GITPULSE_VITE_CACHE_DIR || sharedViteCacheDir || path.join(profile, "vite-cache"),
      // Production has explicit entry points, and fixtures select components
      // dynamically. Discover their dependencies before any fixture starts.
      optimizeDeps: {
        entries: optimizeEntries,
      },
      // One-shot regression harnesses never use HMR; disabling the watcher keeps
      // chokidar out of large scratch target directories and nested worktrees.
      server: { host: "127.0.0.1", port: 0, strictPort: false, hmr: false, watch: null },
    });
    await server.listen();
    listening = since();
    const address = server.httpServer?.address();
    if (!address || typeof address === "string") throw new Error("Vite did not bind a test port");
    // Wait for Vite's cold dependency optimizer before loading the harness HTML
    // in the native webview, draining each warmup response body so sockets are
    // never left half-open. The page deadline starts once warmup finishes.
    if (engine === "webview") {
      try {
        const htmlRes = await fetch(`http://127.0.0.1:${address.port}/harness/${pageOf(harness)}.html`, {
          signal: AbortSignal.timeout(180_000),
        });
        const htmlText = await htmlRes.text();
        const extraWarmPaths = ["/src/app.css"];
        if (/<script\b[^>]*type=["']module["'][^>]*>(?!\s*<\/script>)/i.test(htmlText)
          && !/<script\b[^>]*type=["']module["'][^>]*\bsrc=/i.test(htmlText)) {
          extraWarmPaths.unshift(`/harness/${pageOf(harness)}.html?html-proxy&index=0.js`);
        }
        for (const warmPath of extraWarmPaths) {
          const res = await fetch(`http://127.0.0.1:${address.port}${warmPath}`, {
            signal: AbortSignal.timeout(180_000),
          });
          await res.text();
        }
        await server.waitForRequestsIdle?.();
      } catch {
        // Warmup is best-effort; the browser load and verdict still govern pass/fail.
      }
      startDeadline();
    }
    const chrome = chromeBinary();
    const runnerBin = engine === "webview" ? (nativeBinary ?? nativeRunnerBinary()) : "";
    const version = engine === "webkit"
      ? await run("xcrun", ["swift", "--version"], { timeout: 10_000 })
      : engine === "webview"
        ? await run(runnerBin, ["--version"], { timeout: 10_000 })
        : await run(chrome, ["--version"], { timeout: 10_000 });
    console.log(version.stdout.trim());
    const url = `http://127.0.0.1:${address.port}/harness/${pageOf(harness)}.html?check=1&report=${reportPath}${harness === "terminal-rust" ? "&engine=rust" : ""}${harnessQuery(engine)}`;
    /** The runner's own words, kept so an early exit can say why. */
    let stderr = "";
    if (engine === "webkit") {
      // The Swift runner ends itself five seconds after this page's deadline.
      browser = execFile("xcrun", ["swift", fileURLToPath(new URL("./webkit-regressions.swift", import.meta.url)), url, String(seconds + 5)],
        { timeout: (seconds + 5) * 1000, maxBuffer: 1024 * 1024, killSignal: "SIGKILL" });
      browser.stderr?.on("data", chunk => { stderr = (stderr + chunk).slice(-STDERR_KEPT); });
    } else if (engine === "webview") {
      browser = spawn(runnerBin, [url, String(seconds + 5)], {
        stdio: ["ignore", "ignore", "pipe"],
        detached: process.platform !== "win32",
        env: nativeRunnerEnv(path.join(profile, "webview-profile")),
      });
      browser.stderr?.on("data", chunk => { stderr = (stderr + chunk).slice(-STDERR_KEPT); });
    } else {
      browser = startChrome(chrome, profile, url);
    }
    const label = engineDisplayName(engine);
    const exited = new Promise((_, reject) => {
      browser?.once("error", reject);
      // `close` fires after the stderr pipe has drained, so the reason the
      // runner printed is in hand; a grandchild still holding the pipe must
      // not hold the report back, so `exit` reports anyway a moment later.
      const report = (/** @type {number | null} */ code, /** @type {NodeJS.Signals | null} */ signal = null) =>
        reject(new Error(browserExitMessage(label, code, stderr, signal)));
      browser?.once("close", report);
      browser?.once("exit", (code, signal) => setTimeout(() => report(code, signal), 1000).unref());
    });
    const verdict = await Promise.race([completed, exited]);
    // Where each page's time goes, so a deadline is set from a measurement.
    console.log(`${verdict} [timing: server listening ${listening}s; first beat ${progress.first || "none"}; verdict ${since()}s of ${seconds}s]`);
    // The native runner's own report of the host it measured (examples/webview_regressions.rs).
    if (engine === "webview") console.log(stderr.match(/^host probe: .*$/m)?.[0] ?? "host probe: not received before the verdict");
  } finally {
    clearTimeout(deadline);
    // A browser ended by a signal has no exit code; waiting for its `close`
    // again would wait forever — and an escaped grandchild holding stderr open
    // must not block teardown either.
    if (browser && browser.exitCode === null && browser.signalCode === null) {
      const closed = waitForProcessClose(browser);
      killBrowserProcess(browser, detachedGroup);
      await closed;
    } else {
      browser?.stderr?.destroy();
    }
    await server?.close();
    await removeTempDirSafe(profile);
    live.delete(undo);
  }
}

/** The names a failed verdict reports: failing checks, then crashes and
 * unexpected native commands. What a reader needs from a 300 KiB JSON line.
 * @param {any} result
 * @param {unknown[]} rows
 * @param {number} [minRows]
 * @returns {string[]}
 */
export function failedCheckNames(result, rows, minRows = MIN_VERDICT_ROWS) {
  const names = rows
    .filter(row => !row || typeof row !== "object" || /** @type {any} */ (row).pass !== true)
    .map(row => String(/** @type {any} */ (row)?.name ?? "(unnamed check)"));
  if (rows.length < minRows) names.push(`only ${rows.length} checks reported (at least ${minRows} expected)`);
  for (const crash of Array.isArray(result?.crashes) ? result.crashes : []) names.push(`crash: ${JSON.stringify(crash)}`);
  const unexpected = Array.isArray(result?.unexpected) ? [...new Set(result.unexpected)] : [];
  if (unexpected.length) names.push(`unexpected commands: ${unexpected.join(", ")}`);
  return names;
}

/** A GitHub Actions error annotation. Annotations are attached to the check
 * run, so they can be read without the job log, whose tail is all the API
 * returns and which the Rust tests fill long after these steps.
 * @param {string} title
 * @param {string} message
 */
export function annotation(title, message) {
  const escape = (/** @type {string} */ text, /** @type {boolean} */ property) => {
    let out = text.replace(/%/g, "%25").replace(/\r/g, "%0D").replace(/\n/g, "%0A");
    if (property) out = out.replace(/:/g, "%3A").replace(/,/g, "%2C");
    return out;
  };
  return `::error title=${escape(title, true)}::${escape(message, false)}`;
}

/** `--all` derives the run from BROWSER_HARNESSES so a new harness is guarded the
 * moment it is registered. Hand-listed subsets are how `palette` went unrun: it
 * was runnable and failing for a release while no caller named it.
 */
async function main() {
  const engine = resolveEngine(process.argv.slice(2));
  const nativeBinary = engine === "webview" ? await ensureNativeRunner(process.argv.includes("--rebuild-native")) : null;
  await warmSwiftToolchain(engine);
  const label = engineDisplayName(engine);
  const harnessIndex = process.argv.indexOf("--harness");
  if (process.argv.includes("--all")) {
    if (harnessIndex !== -1) throw new Error("Use either --all or --harness, not both");
    // Share one ephemeral Vite dependency cache across the sweep when the
    // caller did not pass GITPULSE_VITE_CACHE_DIR so Vite optimizes deps once
    // rather than 47 times.
    const ownedViteCache = process.env.GITPULSE_VITE_CACHE_DIR
      ? null
      : await mkdtemp(path.join(tmpdir(), "gitpulse-vite-cache-"));
    const cleanupCache = () => {
      if (ownedViteCache) rmSync(ownedViteCache, { recursive: true, force: true, maxRetries: 3 });
    };
    if (ownedViteCache) live.add(cleanupCache);
    // Every harness runs. Stopping at the first failure hid every later one:
    // a run that failed in `branches` said nothing about `tasks`.
    /** @type {string[]} */
    const failed = [];
    try {
      for (const harness of BROWSER_HARNESSES) {
        console.log(`--- ${harness} ---`);
        try {
          await runHarness(harness, engine, nativeBinary, ownedViteCache);
        } catch (error) {
          const message = error instanceof Error ? error.message : String(error);
          console.error(message);
          failed.push(harness);
          if (process.env.GITHUB_ACTIONS) {
            const checks = /** @type {any} */ (error)?.failedChecks;
            const detail = Array.isArray(checks) && checks.length ? checks.join("\n") : message.slice(0, 2000);
            console.log(annotation(`${label} ${harness}`, detail));
          }
        }
      }
    } finally {
      if (ownedViteCache) {
        await removeTempDirSafe(ownedViteCache);
        live.delete(cleanupCache);
      }
    }
    if (failed.length) throw new Error(`Browser regressions failed in: ${failed.join(", ")}`);
    return;
  }
  const harness = harnessIndex === -1 ? "diagnostics" : process.argv[harnessIndex + 1];
  if (!BROWSER_HARNESSES.includes(harness)) throw new Error(`Unknown browser harness; use ${BROWSER_HARNESSES.join(", ")}`);
  await runHarness(harness, engine, nativeBinary);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  // `exit` runs on process.exit and on an uncaught exception; a signal's
  // default action skips it, so each one exits through it instead.
  process.on("exit", undoLive);
  for (const signal of /** @type {const} */ (["SIGINT", "SIGTERM", "SIGHUP"])) {
    process.once(signal, () => process.exit(128 + constants.signals[signal]));
  }
  main().catch(error => { console.error(error instanceof Error ? error.message : String(error)); process.exitCode = 1; });
}
