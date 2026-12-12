#!/usr/bin/env node
/**
 * Real-binary multi-window Tauri WebDriver (`tauri-driver`) E2E suite for
 * detached popout windows (`waylode-popout-*`) on Linux (X11/Wayland) and
 * Windows (WebView2).
 *
 * Shares driver lifecycle, isolated profile setup, WebDriver client, and
 * orphan-process verification with `scripts/e2e-driver-smoke.mjs`.
 *
 * Verifies:
 *   1. Cold start of the compiled `waylode` binary in an isolated profile
 *   2. Opening a detached diff popout via `openPopoutWindow("diff", repoPath)`,
 *      switching WebDriver focus to it, running live Git IPC (`cmd_host_platform`,
 *      `cmd_get_file_diff`) with zero ACL errors, and capturing a PNG screenshot
 *   3. Opening a detached terminal popout via `openPopoutWindow("terminal", repoPath)`,
 *      switching WebDriver focus to it, running a live PTY round-trip
 *      (`cmd_terminal_spawn`, `cmd_terminal_write`, `cmd_terminal_ack`,
 *      `cmd_terminal_kill`) with zero ACL errors, and capturing a PNG screenshot
 *   4. Clean shutdown of all windows and zero orphaned processes
 *
 * Exit codes: 0 all checks passed · 1 an assertion failed · 2 prerequisites
 * missing or unsupported platform (macOS uses Vitest PopoutShell tests).
 */

import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  buildIsolatedEnv,
  buildPtyProbeCommand,
  commandAvailable,
  defaultAppBinary,
  defaultSeedBinary,
  detectDisplayBackend,
  findOrphanProcesses,
  freePort,
  initFixtureRepo,
  killProcessTree,
  mustExec,
  ptyProbeForShell,
  remainingBudgetMs,
  sleep,
  waitForPortReady,
  WebDriverClient,
  webviewOptionsFor,
  windowsLoggingDriver,
} from "./e2e-driver-smoke.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * @typedef {{
 *   binary: string,
 *   seedBin: string,
 *   artifactsDir: string,
 *   driver: string,
 *   nativeDriver: string | null,
 *   port: number | null,
 *   timeoutSeconds: number,
 *   keepTemp: boolean,
 *   help: boolean,
 * }} PopoutSuiteOptions
 */

/**
 * @param {string[]} argv
 * @param {NodeJS.Platform} [platform]
 * @param {Record<string, string | undefined>} [env]
 * @returns {PopoutSuiteOptions}
 */
export function parseArgs(argv, platform = process.platform, env = process.env) {
  /** @type {PopoutSuiteOptions} */
  const opts = {
    binary: env.GITPULSE_E2E_BINARY ? path.resolve(env.GITPULSE_E2E_BINARY) : defaultAppBinary(platform, env),
    seedBin: env.GITPULSE_E2E_SEED_BIN ? path.resolve(env.GITPULSE_E2E_SEED_BIN) : defaultSeedBinary(platform, env),
    artifactsDir: path.resolve(
      env.GITPULSE_E2E_POPOUT_ARTIFACTS_DIR || path.join(REPO_ROOT, ".gitpulse", "scratch", "e2e-popout-artifacts"),
    ),
    driver: env.TAURI_DRIVER_BIN || "tauri-driver",
    nativeDriver: env.TAURI_NATIVE_DRIVER_BIN || null,
    port: null,
    timeoutSeconds: 180,
    keepTemp: false,
    help: wantsHelp(argv),
  };
  if (opts.help) return opts;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--keep-temp") {
      opts.keepTemp = true;
      continue;
    }
    const next = () => {
      const value = argv[++i];
      if (value === undefined || value.startsWith("--")) throw new Error(`${arg} requires a value`);
      return value;
    };
    if (arg === "--binary") opts.binary = path.resolve(next());
    else if (arg === "--seed-bin") opts.seedBin = path.resolve(next());
    else if (arg === "--artifacts") opts.artifactsDir = path.resolve(next());
    else if (arg === "--driver") opts.driver = next();
    else if (arg === "--native-driver") opts.nativeDriver = next();
    else if (arg === "--port") {
      const port = Number(next());
      if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error("--port must be an integer 1..65535");
      opts.port = port;
    } else if (arg === "--timeout") {
      const timeout = Number(next());
      if (!Number.isFinite(timeout) || timeout < 30 || timeout > 900) {
        throw new Error("--timeout must be between 30 and 900 seconds");
      }
      opts.timeoutSeconds = timeout;
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
  }
  return opts;
}

export function usage() {
  return formatUsage({
    name: "e2e-popout-suite",
    summary: "Run the multi-window tauri-driver E2E suite for detached diff and terminal popout windows.",
    flags: [
      { flag: "--binary <path>", description: "Path to the compiled waylode executable (default: debug target)" },
      { flag: "--seed-bin <path>", description: "Path to the compiled e2e_seed_trust example binary" },
      { flag: "--artifacts <dir>", description: "Directory for popout PNG screenshots and summary.json" },
      { flag: "--driver <path>", description: "Path to tauri-driver binary (default: tauri-driver on PATH)" },
      { flag: "--native-driver <path>", description: "Explicit WebKitWebDriver or msedgedriver path" },
      { flag: "--port <n>", description: "Loopback port for tauri-driver (default: ephemeral free port)" },
      { flag: "--timeout <sec>", description: "Overall timeout in seconds, 30..900 (default: 180)" },
      { flag: "--keep-temp", description: "Preserve the isolated profile and fixture repo after exit" },
      { flag: "--help, -h", description: "Show this message" },
    ],
    exits: "0 all multi-window popout checks passed · 1 an assertion failed · 2 missing prerequisite or unsupported OS",
  });
}

/**
 * Checks whether a runtime error string indicates a Tauri ACL refusal.
 * @param {string} message
 */
export function isAclError(message) {
  return /not allowed by ACL|permission.*not found|command .* not allowed/i.test(message);
}

/**
 * Opens a popout window via `window.__waylodeOpenPopout` from the main window,
 * waits for its new WebDriver handle, and switches focus to it.
 *
 * @param {WebDriverClient} client
 * @param {"diff" | "terminal"} kind
 * @param {string} repoPath
 * @returns {Promise<{ handle: string, label: string, url: string }>}
 */
export async function openAndSwitchToPopout(client, kind, repoPath) {
  const beforeHandles = await client.getWindowHandles();
  const opened = await client.executeAsyncScript(
    `
    const kind = arguments[0];
    const repoPath = arguments[1];
    const done = arguments[arguments.length - 1];
    (async () => {
      try {
        if (typeof window.__waylodeOpenPopout !== "function") {
          done({ ok: false, error: "window.__waylodeOpenPopout is not registered" });
          return;
        }
        const res = await window.__waylodeOpenPopout(kind, repoPath);
        done({ ok: Boolean(res?.opened), result: res, error: res?.reason ?? null });
      } catch (err) {
        done({ ok: false, error: String(err) });
      }
    })();
    `,
    [kind, repoPath],
  );
  if (!opened?.ok) {
    throw new Error(`openPopoutWindow(${JSON.stringify(kind)}) failed: ${opened?.error ?? JSON.stringify(opened)}`);
  }
  const handle = await client.waitForNewWindowHandle(beforeHandles, 20_000);
  await client.switchToWindow(handle);
  await client.waitForAppDocument();
  return {
    handle,
    label: String(opened.result?.label ?? ""),
    url: String(opened.result?.url ?? ""),
  };
}

/** @param {PopoutSuiteOptions} opts */
async function runSuite(opts) {
  if (process.platform === "darwin") {
    console.error(
      "FAIL: tauri-driver multi-window popout E2E is supported on Linux and Windows only (macOS runs `bun run check:capabilities` and PopoutShell Vitest tests).",
    );
    return 2;
  }
  const display = detectDisplayBackend(process.platform, process.env);
  if (process.platform === "linux" && display === "none") {
    console.error("FAIL: Linux multi-window E2E requires an X11 (xvfb-run) or Wayland (weston --backend=headless-backend.so) display.");
    return 2;
  }
  if (!commandAvailable(opts.driver)) {
    console.error(`FAIL: tauri-driver not found (${opts.driver}). Install with: cargo install --locked tauri-driver`);
    return 2;
  }
  const defaultNative = process.platform === "win32" ? "msedgedriver" : "WebKitWebDriver";
  const nativeDriver = opts.nativeDriver ?? defaultNative;
  if (!commandAvailable(nativeDriver)) {
    const hint =
      process.platform === "win32"
        ? "Install msedgedriver matching the installed Edge/WebView2 version and add it to PATH (or pass --native-driver)."
        : "Install webkit2gtk-driver (`sudo apt-get install -y webkit2gtk-driver`) or pass --native-driver.";
    console.error(`FAIL: native WebDriver not found (${nativeDriver}). ${hint}`);
    return 2;
  }
  if (!existsSync(opts.binary)) {
    console.error(
      `FAIL: waylode binary not found at ${opts.binary}. Build it with: cargo build --manifest-path src-tauri/Cargo.toml --locked --bin waylode`,
    );
    return 2;
  }
  if (!existsSync(opts.seedBin)) {
    console.error(
      `FAIL: e2e_seed_trust helper not found at ${opts.seedBin}. Build it with: cargo build --manifest-path src-tauri/Cargo.toml --locked --example e2e_seed_trust`,
    );
    return 2;
  }

  mkdirSync(opts.artifactsDir, { recursive: true });
  rmSync(path.join(opts.artifactsDir, "failure.png"), { force: true });
  const workRoot = mkdtempSync(path.join(tmpdir(), "waylode-popout-e2e-"));
  const profileRoot = path.join(workRoot, "profile");
  const repoDir = path.join(workRoot, "repo-popout");
  for (const sub of ["home", "config", "data", "cache", "logs", "webview2"]) {
    mkdirSync(path.join(profileRoot, sub), { recursive: true });
  }
  writeFileSync(path.join(profileRoot, "gitconfig"), "[init]\n\tdefaultBranch = main\n");
  const env = buildIsolatedEnv(profileRoot, process.env);
  for (const dir of [env.APPDATA, env.LOCALAPPDATA]) {
    if (process.platform === "win32" && dir) mkdirSync(dir, { recursive: true });
  }

  initFixtureRepo(repoDir, "popout.txt", "line 1\nline 2\n", env);
  const diffNonce = `popout-diff-${randomUUID().slice(0, 8)}`;
  writeFileSync(path.join(repoDir, "popout.txt"), `line 1\nline 2\n${diffNonce}\n`);
  mustExec(opts.seedBin, [repoDir], { env });

  const port = opts.port ?? (await freePort());
  const nativePort = await freePort();
  const baseUrl = `http://127.0.0.1:${port}`;
  const driverArgs = ["--port", String(port), "--native-port", String(nativePort)];
  const edgeDriverLog = path.join(opts.artifactsDir, "msedgedriver.log");
  const driverForTauri =
    process.platform === "win32" && opts.nativeDriver
      ? windowsLoggingDriver(opts.nativeDriver, opts.artifactsDir, edgeDriverLog)
      : opts.nativeDriver;
  if (driverForTauri) driverArgs.push("--native-driver", driverForTauri);

  let driverStdout = "";
  let driverStderr = "";
  const driverProc = spawn(opts.driver, driverArgs, {
    env,
    stdio: ["ignore", "pipe", "pipe"],
    detached: process.platform !== "win32",
  });
  driverProc.stdout?.on("data", (chunk) => {
    driverStdout = (driverStdout + String(chunk)).slice(-4000);
  });
  driverProc.stderr?.on("data", (chunk) => {
    driverStderr = (driverStderr + String(chunk)).slice(-4000);
  });

  const overallDeadlineMs = Date.now() + opts.timeoutSeconds * 1000;
  const client = new WebDriverClient(baseUrl, fetch, overallDeadlineMs);
  const emergencyCleanup = () => {
    killProcessTree(driverProc, "SIGKILL");
    if (!opts.keepTemp) {
      try {
        rmSync(workRoot, { recursive: true, force: true, maxRetries: 3 });
      } catch {
        /* best-effort */
      }
    }
  };
  const onSignal = (/** @type {NodeJS.Signals} */ sig) => {
    emergencyCleanup();
    process.exit(sig === "SIGINT" ? 130 : 143);
  };
  process.once("SIGINT", onSignal);
  process.once("SIGTERM", onSignal);

  /** @type {{ platform: string, display: string, startedAt: string, ok: boolean, exitCode: number | null, scenarios: Array<{ name: string, ok: boolean, ms: number, detail?: string }>, screenshots: Array<{ name: string, path: string, bytes: number }> }} */
  const summary = {
    platform: process.platform,
    display,
    startedAt: new Date().toISOString(),
    ok: false,
    exitCode: null,
    scenarios: [],
    screenshots: [],
  };

  /** @param {string} name */
  const snap = async (name) => {
    const dest = path.join(opts.artifactsDir, `${name}.png`);
    const info = await client.captureScreenshot(dest);
    summary.screenshots.push({ name, path: dest, bytes: info.bytes });
    console.log(`  screenshot: ${name}.png (${info.bytes} bytes)`);
  };

  /** @param {string} name @param {() => Promise<string | void>} fn */
  const step = async (name, fn) => {
    const t0 = Date.now();
    try {
      const detail = await fn();
      summary.scenarios.push({ name, ok: true, ms: Date.now() - t0, ...(detail ? { detail } : {}) });
      console.log(`PASS [${name}] (${Date.now() - t0}ms)${detail ? ` — ${detail}` : ""}`);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      summary.scenarios.push({ name, ok: false, ms: Date.now() - t0, detail: message });
      console.error(`FAIL [${name}] (${Date.now() - t0}ms): ${message}`);
      try {
        await snap("failure");
      } catch {
        /* best-effort */
      }
      throw error;
    }
  };

  let exitCode = 0;
  /** @type {ReturnType<typeof setTimeout> | undefined} */
  let overallTimer;
  const overallTimeout = new Promise((_, reject) => {
    overallTimer = setTimeout(() => {
      reject(new Error(`Multi-window popout E2E exceeded overall --timeout of ${opts.timeoutSeconds}s`));
    }, opts.timeoutSeconds * 1000);
    overallTimer.unref?.();
  });
  void overallTimeout.catch(() => {});

  const runScenarios = async () => {
    await waitForPortReady(
      baseUrl,
      remainingBudgetMs(overallDeadlineMs, 20_000),
      driverProc,
      () => [driverStderr, driverStdout].filter(Boolean).join("\n"),
    );

    let mainHandle = "";
    await step("main-boot", async () => {
      await client.createSession(opts.binary, [repoDir], webviewOptionsFor(profileRoot));
      await client.waitForAppDocument();
      mainHandle = await client.getWindowHandle();
      const boot = await client.executeAsyncScript(`
        const done = arguments[arguments.length - 1];
        const deadline = Date.now() + 20000;
        const poll = async () => {
          const root = document.getElementById("app");
          if (window.__TAURI_INTERNALS__ && typeof window.__waylodeOpenPopout === "function" && root && root.innerHTML.trim().length > 0) {
            try {
              const platform = await window.__TAURI_INTERNALS__.invoke("cmd_host_platform");
              done({ ok: true, platform });
              return;
            } catch (err) {
              done({ ok: false, error: String(err) });
              return;
            }
          }
          if (Date.now() > deadline) {
            done({ ok: false, error: "Timed out waiting for main window boot and __waylodeOpenPopout" });
            return;
          }
          setTimeout(poll, 150);
        };
        poll();
      `);
      if (!boot?.ok) throw new Error(boot?.error ?? "Main window failed to boot");
      return `handle=${mainHandle} platform=${JSON.stringify(boot.platform)}`;
    });

    await step("popout-diff-live-ipc", async () => {
      const popout = await openAndSwitchToPopout(client, "diff", repoDir);
      const check = await client.executeAsyncScript(
        `
        const repoPath = arguments[0];
        const nonce = arguments[1];
        const done = arguments[arguments.length - 1];
        const deadline = Date.now() + 20000;
        const errors = [];
        window.addEventListener("error", (e) => errors.push(String(e.message || e.error)));
        window.addEventListener("unhandledrejection", (e) => errors.push(String(e.reason)));
        const poll = async () => {
          const header = document.querySelector('[data-testid="popout-header"]');
          if (header && header.textContent && header.textContent.includes("Detached Diff") && window.__TAURI_INTERNALS__) {
            try {
              const platform = await window.__TAURI_INTERNALS__.invoke("cmd_host_platform");
              const diff = await window.__TAURI_INTERNALS__.invoke("cmd_get_file_diff", {
                repoPath,
                filePath: "popout.txt",
                isStaged: false,
                ignoreWhitespace: false,
              });
              const text = String(diff?.text ?? "");
              if (!text.includes("+" + nonce)) {
                done({ ok: false, error: "Diff popout IPC missing expected nonce: " + text.slice(0, 200) });
                return;
              }
              done({ ok: true, header: header.textContent.trim(), platform, diffBytes: text.length, errors });
              return;
            } catch (err) {
              done({ ok: false, error: String(err) });
              return;
            }
          }
          if (Date.now() > deadline) {
            done({ ok: false, error: "Timed out waiting for Detached Diff popout header" });
            return;
          }
          setTimeout(poll, 150);
        };
        poll();
        `,
        [repoDir, diffNonce],
      );
      if (!check?.ok) throw new Error(check?.error ?? "Diff popout verification failed");
      if (Array.isArray(check.errors) && check.errors.some((/** @type {unknown} */ e) => isAclError(String(e)))) {
        throw new Error(`Diff popout hit ACL errors: ${check.errors.join("; ")}`);
      }
      await snap("01-popout-diff");
      await client.closeWindow();
      await client.switchToWindow(mainHandle);
      return `label=${popout.label} diffBytes=${check.diffBytes}`;
    });

    await step("popout-terminal-live-ipc", async () => {
      const popout = await openAndSwitchToPopout(client, "terminal", repoDir);
      const prefix = "WAYLODE_POPOUT_PTY_";
      const suffix = randomUUID().slice(0, 8);
      const marker = `${prefix}${suffix}`;
      const probeLines = buildPtyProbeCommand(prefix, suffix, process.platform, env);
      const probeByShell =
        process.platform === "win32"
          ? {
              powershell: ptyProbeForShell(prefix, suffix, "win32", "powershell.exe"),
              cmd: ptyProbeForShell(prefix, suffix, "win32", "cmd.exe"),
            }
          : null;

      const check = await client.executeAsyncScript(
        `
        const repoPath = arguments[0];
        const marker = arguments[1];
        const defaultProbeLines = arguments[2];
        const probeByShell = arguments[3];
        const done = arguments[arguments.length - 1];
        const headerDeadline = Date.now() + 20000;
        const errors = [];
        window.addEventListener("error", (e) => errors.push(String(e.message || e.error)));
        window.addEventListener("unhandledrejection", (e) => errors.push(String(e.reason)));
        (async () => {
          let sessionId = null;
          try {
            while (Date.now() < headerDeadline) {
              const header = document.querySelector('[data-testid="popout-header"]');
              if (header && header.textContent && header.textContent.includes("Detached Terminal") && window.__TAURI_INTERNALS__) {
                break;
              }
              await new Promise((r) => setTimeout(r, 150));
            }
            const header = document.querySelector('[data-testid="popout-header"]');
            if (!header || !header.textContent || !header.textContent.includes("Detached Terminal")) {
              done({ ok: false, error: "Timed out waiting for Detached Terminal popout header" });
              return;
            }
            const decoder = new TextDecoder();
            let collected = "";
            const cbId = window.__TAURI_INTERNALS__.transformCallback((raw) => {
              const msg = raw && typeof raw === "object" && "message" in raw ? raw.message : raw;
              let text = "";
              let bytes = 0;
              if (msg instanceof ArrayBuffer) {
                bytes = msg.byteLength;
                text = decoder.decode(new Uint8Array(msg));
              } else if (ArrayBuffer.isView(msg)) {
                bytes = msg.byteLength;
                text = decoder.decode(new Uint8Array(msg.buffer, msg.byteOffset, msg.byteLength));
              } else if (Array.isArray(msg)) {
                bytes = msg.length;
                text = decoder.decode(Uint8Array.from(msg));
              } else if (typeof msg === "string") {
                bytes = new TextEncoder().encode(msg).length;
                text = msg;
              } else if (msg && typeof msg === "object" && typeof msg.data_b64 === "string") {
                try { text = atob(msg.data_b64); } catch { text = msg.data_b64; }
                bytes = text.length;
              }
              if (text) collected += text;
              if (sessionId && bytes > 0) {
                window.__TAURI_INTERNALS__.invoke("cmd_terminal_ack", { sessionId, bytes }).catch(() => {});
              }
              if (sessionId && text.includes("\\x1b[6n")) {
                window.__TAURI_INTERNALS__
                  .invoke("cmd_terminal_write", { sessionId, data: "\\x1b[1;1R", binary: false })
                  .catch(() => {});
              }
            });
            const spawned = await window.__TAURI_INTERNALS__.invoke("cmd_terminal_spawn", {
              repoPath,
              rows: 24,
              cols: 80,
              onOutput: "__CHANNEL__:" + cbId,
            });
            sessionId = spawned.id;
            const shellName = String(spawned.shell || "");
            const probeLines = probeByShell
              ? (/powershell|pwsh/i.test(shellName) ? probeByShell.powershell : probeByShell.cmd)
              : defaultProbeLines;
            const readyDeadline = Date.now() + 3000;
            while (collected.length === 0 && Date.now() < readyDeadline) {
              await new Promise((r) => setTimeout(r, 100));
            }
            for (const line of probeLines) {
              await window.__TAURI_INTERNALS__.invoke("cmd_terminal_write", {
                sessionId,
                data: line,
                binary: false,
              });
              if (probeLines.length > 1) await new Promise((r) => setTimeout(r, 150));
            }
            const deadline = Date.now() + 15000;
            while (!collected.includes(marker) && Date.now() < deadline) {
              await new Promise((r) => setTimeout(r, 150));
            }
            const matched = collected.includes(marker);
            await window.__TAURI_INTERNALS__.invoke("cmd_terminal_kill", { sessionId });
            if (!matched) {
              done({ ok: false, error: "Terminal popout PTY output did not contain marker " + marker });
              return;
            }
            done({ ok: true, sessionId, bytes: collected.length, errors });
          } catch (err) {
            if (sessionId) {
              try { await window.__TAURI_INTERNALS__.invoke("cmd_terminal_kill", { sessionId }); } catch {}
            }
            done({ ok: false, error: String(err) });
          }
        })();
        `,
        [repoDir, marker, probeLines, probeByShell],
      );
      if (!check?.ok) throw new Error(check?.error ?? "Terminal popout verification failed");
      if (Array.isArray(check.errors) && check.errors.some((/** @type {unknown} */ e) => isAclError(String(e)))) {
        throw new Error(`Terminal popout hit ACL errors: ${check.errors.join("; ")}`);
      }
      await snap("02-popout-terminal");
      await client.closeWindow();
      await client.switchToWindow(mainHandle);
      return `label=${popout.label} sessionId=${check.sessionId} bytes=${check.bytes}`;
    });

    await step("clean-shutdown", async () => {
      await client.deleteSession();
      const isPtyHost = (/** @type {string} */ line) => /\b(?:waylode|gitpulse)-ptyd\b/.test(line);
      const exitDeadline = Date.now() + Math.min(5_000, Math.max(1_000, overallDeadlineMs - Date.now()));
      let remaining = findOrphanProcesses(workRoot);
      let leaked = remaining.filter((line) => !isPtyHost(line));
      while (leaked.length > 0 && Date.now() < exitDeadline) {
        await sleep(200);
        remaining = findOrphanProcesses(workRoot);
        leaked = remaining.filter((line) => !isPtyHost(line));
      }
      if (leaked.length > 0) {
        throw new Error(`Orphaned process(es) remained after shutdown: ${leaked.join(" | ")}`);
      }
      const ptyHosts = remaining.filter(isPtyHost);
      for (const line of ptyHosts) {
        const pid = Number(line.trim().split(/\s+/)[0]);
        if (Number.isInteger(pid) && pid > 1) {
          try {
            process.kill(pid, "SIGTERM");
          } catch {
            /* already exited */
          }
        }
      }
      if (ptyHosts.length > 0) {
        const deadline = Date.now() + 5000;
        while (findOrphanProcesses(workRoot).length > 0 && Date.now() < deadline) {
          await sleep(150);
        }
        const stuck = findOrphanProcesses(workRoot);
        if (stuck.length > 0) {
          throw new Error(`waylode-ptyd did not exit cleanly on SIGTERM: ${stuck.join(" | ")}`);
        }
      }
      return "all windows closed cleanly, zero orphaned processes";
    });
  };

  try {
    await Promise.race([runScenarios(), overallTimeout]);
  } catch (error) {
    exitCode = 1;
    if (driverStdout.trim()) console.error(`tauri-driver stdout:\n${driverStdout.trim()}`);
    if (driverStderr.trim()) console.error(`tauri-driver stderr:\n${driverStderr.trim()}`);
    if (error instanceof Error) console.error(`Multi-window popout E2E failed: ${error.message}`);
  } finally {
    clearTimeout(overallTimer);
    process.off("SIGINT", onSignal);
    process.off("SIGTERM", onSignal);
    try {
      await client.deleteSession();
    } catch {
      /* session already closed */
    }
    if (driverProc.exitCode === null && driverProc.signalCode === null) {
      killProcessTree(driverProc, "SIGTERM");
      await sleep(300);
      if (driverProc.exitCode === null && driverProc.signalCode === null) {
        killProcessTree(driverProc, "SIGKILL");
      }
    }
    driverProc.stdout?.destroy();
    driverProc.stderr?.destroy();
    summary.exitCode = exitCode;
    summary.ok = exitCode === 0 && summary.scenarios.length > 0 && summary.scenarios.every((s) => s.ok);
    writeFileSync(path.join(opts.artifactsDir, "summary.json"), JSON.stringify(summary, null, 2));
    if (!opts.keepTemp) {
      try {
        rmSync(workRoot, { recursive: true, force: true, maxRetries: 10, retryDelay: 150 });
      } catch (error) {
        const code = /** @type {NodeJS.ErrnoException} */ (error)?.code;
        if (process.platform === "win32" && (code === "EBUSY" || code === "EPERM" || code === "ENOTEMPTY")) {
          console.warn(`Warning: could not fully remove E2E work root ${workRoot} (${code}); continuing.`);
        } else {
          throw error;
        }
      }
    }
  }
  return exitCode;
}

/** @param {string[]} [argv] */
export async function main(argv = process.argv.slice(2)) {
  /** @type {PopoutSuiteOptions} */
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (error) {
    console.error(`e2e-popout-suite: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }
  if (opts.help) {
    console.log(usage());
    return 0;
  }
  return runSuite(opts);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().then(
    (code) => {
      process.exitCode = code;
    },
    (error) => {
      console.error(error instanceof Error ? error.message : String(error));
      process.exitCode = 1;
    },
  );
}
