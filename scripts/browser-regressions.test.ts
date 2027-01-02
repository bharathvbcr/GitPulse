// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { spawn } from "node:child_process";
import { EventEmitter } from "node:events";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { BROWSER_HARNESSES, DEFAULT_DEADLINE_SECONDS, HARNESS_DEADLINE_SECONDS, chromeBinary, engineDisplayName, harnessDeadlineSeconds, harnessQuery, nativeRunnerBinary, nativeRunnerEnv, pageOf, readBrowserVerdict, requestLog, resolveEngine, SWIFT_COLD_START_MS, verdictRowFloor, waitForProcessClose, warmSwiftToolchain } from "./browser-regressions.mjs";
import { wallClockBudget } from "../src/lib/testing/wallClock";

describe("browser regression gate", () => {
  it("tells a page it renders in software only when the Linux webview has no GPU", () => {
    const software = { LIBGL_ALWAYS_SOFTWARE: "1" };
    expect(harnessQuery("webview", software, "linux")).toBe("&render=software");
    expect(harnessQuery("webview", { LIBGL_ALWAYS_SOFTWARE: "0" }, "linux")).toBe("");
    expect(harnessQuery("webview", {}, "linux")).toBe("");
    expect(harnessQuery("webview", software, "win32")).toBe("");
    expect(harnessQuery("chrome", software, "linux")).toBe("");
    expect(harnessQuery("webview", { ...software, GITPULSE_HARNESS_QUERY: "only=stress" }, "linux")).toBe("&only=stress&render=software");
    expect(harnessQuery("chrome", { GITPULSE_HARNESS_QUERY: "theme=light" }, "darwin")).toBe("&theme=light");
    // A caller's own render value never reaches the page: only the gate's detection does.
    expect(harnessQuery("chrome", { GITPULSE_HARNESS_QUERY: "render=software&theme=light" }, "linux")).toBe("&theme=light");
    expect(harnessQuery("webview", { ...software, GITPULSE_HARNESS_QUERY: "render=gpu" }, "linux")).toBe("&render=software");
    expect(harnessQuery("webview", { GITPULSE_HARNESS_QUERY: "only=stress&render" }, "linux")).toBe("&only=stress");
    // Percent-encoded keys decode to `render` on the page, so they are dropped too.
    expect(harnessQuery("chrome", { GITPULSE_HARNESS_QUERY: "%72ender=software&theme=light" }, "linux")).toBe("&theme=light");
    expect(harnessQuery("webview", { ...software, GITPULSE_HARNESS_QUERY: "%72ender=gpu" }, "linux")).toBe("&render=software");
    // The URL parser strips tabs and newlines, so a key split by one is still `render` on the page.
    expect(harnessQuery("chrome", { GITPULSE_HARNESS_QUERY: "ren\tder=software&theme=li\nght" }, "linux")).toBe("&theme=light");
  });

  it("keeps the native WebKit entrypoint aligned with every supported harness", () => {
    const native = readFileSync(new URL("./webkit-regressions.swift", import.meta.url), "utf8");
    const paths = [...native.matchAll(/"\/harness\/([^"/]+)\.html"/g)].map(match => match[1]);
    expect(paths.sort()).toEqual([...new Set(BROWSER_HARNESSES.map(pageOf))].sort());
  });
  it("keeps the cross-platform Rust tao/wry runner aligned with every supported harness", () => {
    const runner = readFileSync(new URL("../src-tauri/examples/webview_regressions.rs", import.meta.url), "utf8");
    const paths = [...runner.matchAll(/"\/harness\/([^"/]+)\.html"/g)].map(match => match[1]);
    expect(paths.sort()).toEqual([...new Set(BROWSER_HARNESSES.map(pageOf))].sort());
    expect(runner).toContain("http://127.0.0.1:");
    expect(runner).toContain("1.0..=600.0");
    expect(runner).toContain("msSmartScreenProtection");
    expect(runner).toContain("create_dir_all");
  });
  it("runs the terminal page on both engines, and every other page under its own name", () => {
    expect(BROWSER_HARNESSES).toContain("terminal");
    expect(BROWSER_HARNESSES).toContain("terminal-rust");
    expect(BROWSER_HARNESSES.filter((name) => pageOf(name) !== name)).toEqual(["terminal-rust"]);
    expect(pageOf("terminal-rust")).toBe("terminal");
  });
  it("selects the native shipping webview engine per OS and rejects conflicting selectors", () => {
    expect(resolveEngine([], "linux")).toBe("chrome");
    expect(resolveEngine(["--native"], "darwin")).toBe("webkit");
    expect(resolveEngine(["--native"], "linux")).toBe("webview");
    expect(resolveEngine(["--native"], "win32")).toBe("webview");
    expect(resolveEngine(["--webview"], "darwin")).toBe("webview");
    expect(resolveEngine(["--engine", "native"], "linux")).toBe("webview");
    expect(resolveEngine(["--engine", "chrome"], "win32")).toBe("chrome");
    expect(() => resolveEngine(["--webkit"], "linux")).toThrow(/requires macOS/);
    expect(() => resolveEngine(["--webkit", "--native"], "darwin")).toThrow(/at most one/);
    expect(() => resolveEngine(["--engine", "gecko"], "linux")).toThrow(/Unknown browser engine/);

    expect(engineDisplayName("webview", "linux")).toBe("WebKitGTK");
    expect(engineDisplayName("webview", "win32")).toBe("WebView2");
    expect(engineDisplayName("webkit", "darwin")).toBe("WebKit");
    expect(engineDisplayName("chrome", "linux")).toBe("Chrome");

    expect(nativeRunnerBinary("linux", {}, "/repo")).toBe(path.join("/repo", "src-tauri", "target", "debug", "examples", "webview_regressions"));
    expect(nativeRunnerBinary("win32", {}, "/repo")).toBe(path.join("/repo", "src-tauri", "target", "debug", "examples", "webview_regressions.exe"));
    expect(nativeRunnerBinary("linux", { CARGO_TARGET_DIR: "/custom-target" }, "/repo")).toBe(path.resolve("/custom-target", "debug", "examples", "webview_regressions"));
    expect(nativeRunnerBinary("linux", { GITPULSE_WEBVIEW_RUNNER_BIN: "/opt/bin/runner" }, "/repo")).toBe(path.resolve("/opt/bin/runner"));
  });
  it("gives a long page its own deadline and keeps the minute for every other page", () => {
    expect(harnessDeadlineSeconds("tasks")).toBe(480);
    expect(harnessDeadlineSeconds("terminal")).toBe(580);
    expect(harnessDeadlineSeconds("terminal-rust")).toBe(harnessDeadlineSeconds("terminal"));
    expect(harnessDeadlineSeconds("health")).toBe(120);
    for (const harness of BROWSER_HARNESSES.filter(name => !(name in HARNESS_DEADLINE_SECONDS))) expect(harnessDeadlineSeconds(harness)).toBe(DEFAULT_DEADLINE_SECONDS);
    expect(DEFAULT_DEADLINE_SECONDS).toBe(60);
    // Every override names a real page, and the WebKit runner is told the number.
    expect(Object.keys(HARNESS_DEADLINE_SECONDS).every(name => BROWSER_HARNESSES.includes(name))).toBe(true);
    const runner = readFileSync(new URL("./browser-regressions.mjs", import.meta.url), "utf8");
    expect(runner).toContain("url, String(seconds + 5)");
    const native = readFileSync(new URL("./webkit-regressions.swift", import.meta.url), "utf8");
    expect(native).toContain("withTimeInterval: deadline");
  });
  it("does not hang on teardown when a grandchild keeps stderr open after the child exits", async () => {
    let grandchildPid = 0;
    const child = spawn(
      process.execPath,
      [
        "-e",
        `const { spawn } = require("node:child_process");
         const g = spawn(process.execPath, ["-e", "setTimeout(() => {}, 5000)"], { stdio: ["ignore", "ignore", 2], detached: true });
         g.unref();
         process.stdout.write(String(g.pid));
         process.exit(0);`,
      ],
      { stdio: ["ignore", "pipe", "pipe"] },
    );
    child.stdout?.on("data", (d: Buffer) => {
      const n = Number(String(d).trim());
      if (Number.isInteger(n) && n > 1) grandchildPid = n;
    });
    try {
      // The hard cap sits above the budget, so returning on the cap (the hang
      // this guards) cannot pass for returning on the child's exit.
      const budget = wallClockBudget(1_500);
      const t0 = Date.now();
      await waitForProcessClose(child, 50, budget * 2);
      expect(Date.now() - t0).toBeLessThan(budget);
    } finally {
      if (grandchildPid > 1) {
        try { process.kill(grandchildPid, "SIGKILL"); } catch { /* already gone */ }
      }
    }
  });

  const html = (rows: unknown[]) => `<html data-gp-result="${encodeURIComponent(JSON.stringify({ results: rows }))}">`;
  it("requires an executed complete verdict", () => {
    expect(() => readBrowserVerdict("<html><pre>Running…</pre></html>")).toThrow();
    expect(() => readBrowserVerdict(html([]))).toThrow();
    expect(() => readBrowserVerdict(html([{ pass: true }]))).toThrow();
  });
  it("refuses a failed or malformed assertion among passing rows", () => {
    for (const row of [{ pass: false }, { pass: "true" }, null]) {
      expect(() => readBrowserVerdict(html([...Array.from({ length: 24 }, () => ({ pass: true })), row]))).toThrow();
    }
  });
  it("holds a filtered run (?only=) to the rows it asked for, and says it was filtered", () => {
    const rows = Array.from({ length: 13 }, () => ({ pass: true }));
    expect(() => readBrowserVerdict(html(rows))).toThrow();
    expect(verdictRowFloor("only=warm")).toBe(1);
    expect(verdictRowFloor("a=b&only=warm")).toBe(1);
    expect(verdictRowFloor("")).toBe(24);
    expect(verdictRowFloor(undefined)).toBe(24);
    expect(verdictRowFloor("onlyx=1")).toBe(24);
    expect(readBrowserVerdict(html(rows), verdictRowFloor("only=warm"))).toBe("13/13 browser regressions passed (filtered run, not the gate)");
    // A filter never excuses an empty or failing verdict.
    expect(() => readBrowserVerdict(html([]), verdictRowFloor("only=warm"))).toThrow();
    expect(() => readBrowserVerdict(html([...rows, { pass: false }]), verdictRowFloor("only=warm"))).toThrow();
  });
  it("accepts the completed real-browser assertion set", () => {
    expect(readBrowserVerdict(html(Array.from({ length: 24 }, () => ({ pass: true }))))).toBe("24/24 browser regressions passed");
  });
});

describe("the first start of the Swift tools", () => {
  it("gets its own, longer limit than a page allows, and only for WebKit", async () => {
    const calls: { file: string; args: string[]; timeout: number }[] = [];
    const start = async (file: string, args: string[], options: { timeout: number }) => {
      calls.push({ file, args, timeout: options.timeout });
    };
    await warmSwiftToolchain("chrome", start);
    await warmSwiftToolchain("webview", start);
    expect(calls).toEqual([]);
    await warmSwiftToolchain("webkit", start);
    expect(calls).toEqual([{ file: "xcrun", args: ["swift", "--version"], timeout: SWIFT_COLD_START_MS }]);
    expect(SWIFT_COLD_START_MS).toBeGreaterThanOrEqual(60_000);
  });

  it("still fails the run when the tools are missing or never answer", async () => {
    await expect(warmSwiftToolchain("webkit", async () => { throw new Error("spawn xcrun ENOENT"); }))
      .rejects.toThrow("The Swift tools did not start: spawn xcrun ENOENT");
    await expect(warmSwiftToolchain("webkit", async () => { throw Object.assign(new Error("Command failed"), { killed: true }); }))
      .rejects.toThrow(`no answer within ${SWIFT_COLD_START_MS / 1000} seconds`);
  });

  it("happens before the first page of a run", () => {
    const source = readFileSync(new URL("./browser-regressions.mjs", import.meta.url), "utf8");
    const main = source.slice(source.indexOf("async function main()"));
    const warm = main.indexOf("await warmSwiftToolchain(engine)");
    expect(warm).toBeGreaterThan(0);
    expect(warm).toBeLessThan(main.indexOf("runHarness("));
  });
});

describe("failure reporting a CI reader can see", () => {
  it("says which requests a stopped page still waits for", () => {
    const log = requestLog(() => "1.5");
    const reply = (writableFinished: boolean) => Object.assign(new EventEmitter(), { writableFinished });
    const [answered, waiting, dropped] = [reply(true), reply(false), reply(false)];
    log.seen({ url: "/a.js" }, answered);
    log.seen({ url: "/b.js" }, waiting);
    log.seen({ url: "/c.js" }, dropped);
    answered.emit("close");
    dropped.emit("close");
    expect(log.summary()).toBe("3 HTTP requests; last: /c.js at 1.5s; not answered: /b.js; 1 cut off");
    waiting.writableFinished = true;
    waiting.emit("close");
    expect(log.summary()).toBe("3 HTTP requests; last: /c.js at 1.5s; all answered; 1 cut off");
  });

  it("names the failing checks, crashes and unexpected commands", async () => {
    const { failedCheckNames } = await import("./browser-regressions.mjs");
    const rows = Array.from({ length: 24 }, (_, i) => ({ name: `check ${i}`, pass: i !== 3 }));
    const result = { results: rows, crashes: [{ message: "boom" }], unexpected: ["cmd_x", "cmd_x"] };
    expect(failedCheckNames(result, rows)).toEqual([
      "check 3",
      'crash: {"message":"boom"}',
      "unexpected commands: cmd_x",
    ]);
  });

  it("says why a browser runner exited before its verdict, not just its exit code", async () => {
    const { browserExitMessage } = await import("./browser-regressions.mjs");
    expect(browserExitMessage("WebKit", 3, "This Mac has Reduce Motion on, so ...\n"))
      .toBe("WebKit exited before the verdict (3): This Mac has Reduce Motion on, so ...");
    expect(browserExitMessage("WebKitGTK", null, "", "SIGSEGV"))
      .toBe("WebKitGTK exited before the verdict (signal SIGSEGV)");
    expect(browserExitMessage("Chrome", 1, "  \n")).toBe("Chrome exited before the verdict (1)");
  });

  // The macos-26 runner image has Reduce Motion on: WKWebView then matches
  // prefers-reduced-motion and every animation check failed with "0 animate
  // calls" (Frontend macos-latest, f9610b895). The runner refuses such a host
  // with the reason, and CI turns the setting off before the WebKit step.
  it("never measures motion on a host that asked for reduced motion", () => {
    const here = path.dirname(fileURLToPath(import.meta.url));
    const runner = readFileSync(path.join(here, "webkit-regressions.swift"), "utf8");
    const refusal = runner.indexOf("accessibilityDisplayShouldReduceMotion");
    expect(refusal).toBeGreaterThan(-1);
    expect(refusal).toBeLessThan(runner.indexOf("webview.load("));
    const ci = readFileSync(path.join(here, "..", ".github", "workflows", "ci.yml"), "utf8");
    const off = ci.indexOf("defaults write com.apple.universalaccess reduceMotion -bool false");
    expect(off).toBeGreaterThan(-1);
    expect(off).toBeLessThan(ci.indexOf("run: bun run test:webkit:all"));
  });

  // The windows-latest image has client-area animation off and a 1024x768
  // screen. WebView2 matched prefers-reduced-motion, so every exit and outro
  // check saw "0 animate calls", and the 1400x1000 window was shrunk to fit,
  // so every check written for that viewport measured the wrong layout. The
  // native runner refuses either host with the reason, and e2e-desktop.yml
  // fixes both before the WebView2 step.
  it("never measures a WebView2 host that reduces motion or cannot hold the window", () => {
    const here = path.dirname(fileURLToPath(import.meta.url));
    const runner = readFileSync(path.join(here, "..", "src-tauri", "examples", "webview_regressions.rs"), "utf8");
    expect(runner).toContain('matchMedia("(prefers-reduced-motion: reduce)").matches');
    expect(runner).toMatch(/with_initialization_script_for_main_only\(HOST_PROBE, true\)\s*\.with_ipc_handler/);
    expect(runner).toContain("LogicalSize::new(VIEWPORT.0, VIEWPORT.1)");
    const ci = readFileSync(path.join(here, "..", ".github", "workflows", "e2e-desktop.yml"), "utf8");
    const native = ci.indexOf("- name: Native WebView2 UI Regressions");
    const animation = ci.indexOf("SystemParametersInfo(0x1043, 0, [IntPtr]1, 3)");
    const screen = ci.indexOf("Set-DisplayResolution -Width 1920 -Height 1080 -Force");
    expect(native).toBeGreaterThan(-1);
    expect(animation).toBeGreaterThan(-1);
    expect(screen).toBeGreaterThan(-1);
    expect(animation).toBeLessThan(native);
    expect(screen).toBeLessThan(native);
  });

  // The ubuntu-22.04 image has LANG=C.UTF-8. WebKitGTK then formats and sorts
  // in en-US-u-va-posix: 4740 reads "4740" where a check expects "4,740", and
  // README.md sorts ahead of docs. impact, secrets, file-tree and fleet failed
  // on that in all twelve Linux runs read on main (47830227450 the latest), and
  // passed with nothing changed but LANG=en_US.UTF-8 (run 47847670009). The
  // runner is started in that locale, refuses a host where it did not take,
  // and the tests of that refusal run in CI.
  it("runs the Linux webview in the locale the checks are written for and refuses a host without it", () => {
    const linux = nativeRunnerEnv("/profile", { LANG: "C.UTF-8", LC_ALL: "C", PATH: "/usr/bin" }, "linux");
    expect(linux).toEqual({ LANG: "en_US.UTF-8", LC_ALL: "en_US.UTF-8", PATH: "/usr/bin", GITPULSE_WEBVIEW_PROFILE: "/profile" });
    // WebView2 takes its locale from Windows, so the caller's variables pass through.
    expect(nativeRunnerEnv("/profile", { LANG: "de_DE.UTF-8" }, "win32")).toEqual({ LANG: "de_DE.UTF-8", GITPULSE_WEBVIEW_PROFILE: "/profile" });
    const here = path.dirname(fileURLToPath(import.meta.url));
    const gate = readFileSync(path.join(here, "browser-regressions.mjs"), "utf8");
    expect(gate).toContain('env: nativeRunnerEnv(path.join(profile, "webview-profile"))');
    const runner = readFileSync(path.join(here, "..", "src-tauri", "examples", "webview_regressions.rs"), "utf8");
    expect(runner).toContain("locale: new Intl.NumberFormat().resolvedOptions().locale");
    expect(runner).toContain("Some(locale) if writes_english(locale) => grouping_refusal(&value, locale, engine, probe)");
    expect(runner).toContain("reported its host without a locale");
    // An English tag is not enough (en-IN groups in lakhs): the page writes a number and the runner reads it.
    expect(runner).toContain("grouped: new Intl.NumberFormat().format(1234567.5)");
    expect(runner).toContain('const ENGLISH_GROUPING: &str = "1,234,567.5";');
    expect(runner).toContain("reported its host without a number sample");
    // `cargo test` runs an example's tests only when asked, so the refusal's
    // own tests ran nowhere until this step.
    const ci = readFileSync(path.join(here, "..", ".github", "workflows", "e2e-desktop.yml"), "utf8");
    const unit = ci.indexOf("- name: Native Webview Runner Unit Tests");
    expect(unit).toBeGreaterThan(-1);
    expect(ci.slice(unit, ci.indexOf("- name:", unit + 1))).toMatch(/cargo test [\s\S]*--example webview_regressions/);
    expect(unit).toBeLessThan(ci.indexOf("- name: Native WebKitGTK UI Regressions (X11)"));
  });

  // waitFor returns quietly at its deadline, so a G5b that gave up said only
  // "did not narrow". Run 47274061351 failed there once on WebView2 with no way to
  // tell a stale menu from a slow filter from an extra matching card.
  it("says what the terminal pill showed when the G5b sidebar search did not narrow", () => {
    const here = path.dirname(fileURLToPath(import.meta.url));
    const page = readFileSync(path.join(here, "..", "harness", "terminal.html"), "utf8");
    const at = page.indexOf("G5b: sidebar search did not narrow to matching agent session");
    expect(at).toBeGreaterThan(-1);
    const message = page.slice(at, at + 200);
    expect(message).toContain("JSON.stringify(where)");
    const state = page.slice(page.lastIndexOf("const describeCards", at), at);
    // popover.ts dismisses the menu on an outside scroll or any resize, and TerminalPill on focus loss,
    // so the recorder has to be listening for those from before the search box is focused.
    const recorder = page.slice(page.indexOf("const pillEvents = []"), at);
    for (const type of ['"scroll"', '"resize"', '"blur"', '"focusout"']) expect(recorder).toContain(type);
    expect(recorder.indexOf("addEventListener")).toBeLessThan(recorder.indexOf("pillSearch.focus()"));
    // The dismissal came at a different step on different runs (the search, then Shift+Enter), so the
    // recorder spans all of G5b and the Shift+Enter failure reads it too.
    const launch = page.slice(page.indexOf("G5b: expected claude launch on Shift+Enter") - 400, page.indexOf("G5b: expected claude launch on Shift+Enter"));
    expect(launch).toContain("events: pillEvents");
    expect(page.indexOf('markPill("before Shift+Enter")')).toBeGreaterThan(at);
    for (const field of ["menuShown", "menusInDom", "menuConnected", "liveMenuIsCapturedMenu", "searchConnected", "searchValue", "liveSearchValue", "cards", "liveCards", "hasFocus", "events"]) {
      expect(state).toContain(field);
    }
  });

  // WebKit matches :focus only in a key window; on the runner a window that is
  // never activated never becomes key, so the focus-edge check in tab-switch
  // saw the resting edge. CI lets the runner take focus; a local run does not.
  it("lets the WebKit runner take focus only when CI asks for it", () => {
    const here = path.dirname(fileURLToPath(import.meta.url));
    const runner = readFileSync(path.join(here, "webkit-regressions.swift"), "utf8");
    const gate = runner.indexOf('environment["GITPULSE_WEBKIT_TAKE_FOCUS"] == "1"');
    expect(gate).toBeGreaterThan(-1);
    expect(runner.indexOf("makeKeyAndOrderFront")).toBeGreaterThan(gate);
    expect(runner.slice(0, gate)).not.toMatch(/activate\(|makeKey/);
    const ci = readFileSync(path.join(here, "..", ".github", "workflows", "ci.yml"), "utf8");
    const step = ci.slice(ci.indexOf("name: Native Renderer Regressions (WKWebView)"), ci.indexOf("run: bun run test:webkit:all"));
    expect(step).toContain('GITPULSE_WEBKIT_TAKE_FOCUS: "1"');
  });

  it("escapes an annotation so its text cannot end the command early", async () => {
    const { annotation } = await import("./browser-regressions.mjs");
    expect(annotation("Chrome a:b,c", "one\ntwo 50%")).toBe("::error title=Chrome a%3Ab%2Cc::one%0Atwo 50%25");
  });
});

describe("the watchdog only ever signals the Chrome it launched", () => {
  const profile = "/tmp/gitpulse-browser-abc123";
  const own = (pid: number) => ({ pgid: pid, command: `Chrome --user-data-dir=${profile} about:blank` });
  it("names Chrome's group when the pid is still its group leader", async () => {
    const { chromeVictim } = await import("./browser-regressions.mjs");
    expect(chromeVictim(4242, profile, "darwin", 7, own)).toBe(-4242);
    expect(chromeVictim(4242, profile, "win32", 7, own)).toBe(4242);
  });
  it("refuses every id that would reach more than Chrome", async () => {
    const { chromeVictim } = await import("./browser-regressions.mjs");
    // process.kill(-0) is kill(0): the watchdog's own group. -1 is everything.
    for (const id of [0, -0, 1, -1, -2, NaN, Infinity, 1.5, 7]) {
      expect(chromeVictim(id, profile, "darwin", 7, own), `pid ${id}`).toBeNull();
    }
  });
  it("refuses a recycled pid: gone, not a group leader, or not this run's Chrome", async () => {
    const { chromeVictim } = await import("./browser-regressions.mjs");
    expect(chromeVictim(4242, profile, "darwin", 7, () => null)).toBeNull();
    expect(chromeVictim(4242, profile, "darwin", 7, () => ({ pgid: 900, command: `Chrome --user-data-dir=${profile}` }))).toBeNull();
    expect(chromeVictim(4242, profile, "darwin", 7, () => ({ pgid: 4242, command: "/usr/bin/vim notes.txt" }))).toBeNull();
    expect(chromeVictim(4242, "", "darwin", 7, own)).toBeNull();
  });
});

describe("a browser cannot outlive its runner", () => {
  const chrome = chromeBinary();
  // Reported as skipped where there is no Chrome, never as passed.
  it.skipIf(!existsSync(chrome))("Chrome exits when the runner is killed before its cleanup can run", async () => {
    const profile = mkdtempSync(path.join(tmpdir(), "gitpulse-browser-orphan-"));
    const runner = fileURLToPath(new URL("./browser-regressions.mjs", import.meta.url));
    // A stand-in runner: launches Chrome exactly as a harness run does, then
    // is SIGKILLed, so no `finally`, handler or `exit` hook can run.
    const parent = spawn(process.execPath, ["--input-type=module", "-e", `
      const { startChrome } = await import(${JSON.stringify(pathToFileURL(runner).href)});
      const child = startChrome(${JSON.stringify(chrome)}, ${JSON.stringify(profile)}, "about:blank");
      console.log(String(child.pid));
      setInterval(() => {}, 1000);
    `], { stdio: ["ignore", "pipe", "inherit"] });
    let pid = 0;
    const alive = () => { try { process.kill(pid, 0); return true; } catch { return false; } };
    try {
      pid = await new Promise<number>((resolve, reject) => {
        parent.stdout.once("data", (d: Buffer) => resolve(Number(String(d).trim())));
        parent.once("exit", code => reject(new Error(`stand-in runner exited (${code})`)));
      });
      expect(pid).toBeGreaterThan(0);
      // Chrome is up before the runner dies.
      await new Promise(r => setTimeout(r, 1500));
      expect(alive()).toBe(true);
      parent.kill("SIGKILL");
      const deadline = Date.now() + 10_000;
      while (alive() && Date.now() < deadline) await new Promise(r => setTimeout(r, 100));
      expect(alive(), `Chrome ${pid} outlived its killed runner`).toBe(false);
    } finally {
      if (pid && alive()) process.kill(pid, "SIGKILL");
      parent.kill("SIGKILL");
      rmSync(profile, { recursive: true, force: true, maxRetries: 3 });
    }
  }, 30_000);
});
