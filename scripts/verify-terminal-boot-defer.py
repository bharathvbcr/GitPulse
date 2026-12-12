#!/usr/bin/env python3
"""Playwright boot regression & benchmark test for deferred TerminalPanel mount.

Verifies against the production Vite bundle (dist/) that:
  1. TerminalPanel-*.js and vendor-xterm*.js are NOT requested on initial boot
     while the terminal dock is collapsed.
  2. Zero Chromium 'GPU stall due to ReadPixels' warnings occur at boot.
  3. Clicking the Dock pill dynamically loads TerminalPanel-*.js on demand,
     mounts [data-terminal-dock] with non-zero dimensions, and renders cleanly.

Also records boot transfer bytes, boot TBT (ms), and first-open latency (ms).
"""

from __future__ import annotations

import argparse
import http.server
import json
import os
import re
import socketserver
import sys
import tempfile
import threading
import time
from pathlib import Path
from playwright.sync_api import sync_playwright

REPO_ROOT = Path(__file__).resolve().parent.parent
DIST_DIR = REPO_ROOT / "dist"

INIT_SCRIPT = r"""
(() => {
  // Track Long Tasks for Total Blocking Time (TBT = sum(max(0, dur - 50))).
  window.__bootLongTasks = [];
  try {
    const obs = new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        window.__bootLongTasks.push({ start: entry.startTime, duration: entry.duration });
      }
    });
    obs.observe({ type: "longtask", buffered: true });
  } catch {}

  // Pre-seed workspace with one open repo tab (terminalOpen: false) and tour dismissed.
  try {
    localStorage.setItem("gitpulse.tour.v1", JSON.stringify({ completed: true, dismissed: true, step: 9 }));
    localStorage.setItem("gitpulse_product_tour_v1", JSON.stringify({ dismissed: true, completed: true }));
    localStorage.setItem("gitpulse_onboarding_seen", "1");
    localStorage.setItem(
      "gitpulse_workspace_v1",
      JSON.stringify({
        version: 1,
        epoch: 1,
        activePath: "/mock/waylode",
        tabs: [
          {
            path: "/mock/waylode",
            pinned: false,
            viewTab: "work",
            terminalOpen: false,
          },
        ],
        recents: ["/mock/waylode"],
        lastClosed: [],
        collapsedGroups: [],
        groupColors: [],
      }),
    );
  } catch {}

  // Minimal Tauri IPC mock so the full workspace shell boots cleanly in headless Chrome.
  const callbacks = new Map();
  let nextCbId = 1;
  window.__TAURI_INTERNALS__ = {
    metadata: {
      currentWindow: { label: "main" },
      currentWebview: { label: "main", windowLabel: "main" },
    },
    transformCallback(callback, once = false) {
      const id = nextCbId++;
      callbacks.set(id, (data) => {
        if (once) callbacks.delete(id);
        return callback && callback(data);
      });
      return id;
    },
    unregisterCallback(id) {
      callbacks.delete(id);
    },
    async invoke(cmd, args) {
      switch (cmd) {
        case "plugin:event|listen":
          return 1;
        case "plugin:event|unlisten":
        case "plugin:event|emit":
        case "plugin:window|set_title":
        case "plugin:window|set_badge_count":
        case "cmd_set_menu_state":
        case "cmd_set_recent_menu":
        case "cmd_watch_repo":
        case "cmd_unwatch_repo":
        case "cmd_note_tab_activated":
        case "cmd_repo_operation":
        case "cmd_last_fetch_at":
        case "cmd_crash_report_pending":
          return null;
        case "cmd_main_ready":
          return { wake_from_hibernation: false, snapshot: null, pending_events: [] };
        case "cmd_host_platform":
          return { os: "linux", arch: "x86_64", browser_sessions: false, pty_supported: true };
        case "cmd_features":
          return { disabled: [], unreadable: false, error: null, knownBackground: [] };
        case "cmd_mods_list":
          return { safeMode: false, safeModeReason: null, modsDir: "/tmp/mods", stateError: null, mods: [] };
        case "cmd_crash_safe_mode_status":
          return { active: false, reason: null };
        case "cmd_terminal_session_ledger":
          return { offers: [], reopenable_count: 0, unreadable_count: 0 };
        case "cmd_resolve_repo": {
          const p = args?.repoPath ?? "/mock/waylode";
          return { path: p, name: p.split("/").pop() || "waylode", is_bare: false, common_dir: `${p}/.git` };
        }
        case "cmd_repository_trust":
        case "cmd_get_repository_trust":
          return { trusted: true, state: "trusted", path: args?.repoPath ?? "/mock/waylode", source: "explicit" };
        case "cmd_get_status":
          return [];
        case "cmd_list_branches":
          return [{ name: "main", is_current: true, is_remote: false, is_default: true, tip_commit_id: "abcdef0123456789", ahead_count: 0, behind_count: 0 }];
        case "cmd_list_tags":
          return { tags: [], truncated: false };
        case "cmd_stash_list":
          return { entries: [], truncated: false };
        case "cmd_branch_stats":
          return { updates: [], capped: false, compute_failures: 0, compared_to: "main" };
        case "cmd_get_commit_graph":
          return { rows: [], head_id: null, refs: [], has_more: false };
        case "cmd_list_worktrees":
          return [{ path: "/mock/waylode", name: "waylode", head: "abcdef0123456789", branch: "main", is_bare: false, is_detached: false, is_main: true, is_locked: false, is_prunable: false, dirty_files: 0, diff_stat: null, main_divergence: null, active_routes: [] }];
        case "cmd_codeintel_status":
          return { available: false, is_fresh: false, freshness_reason: null, source_freshness: false, analyzer_freshness: false, pending_count: 0, db_path: null, generation_id: null, total_files: 0, total_symbols: 0, total_edges: 0, reason: "mock" };
        case "cmd_get_accessibility_display":
          return { reduceTransparency: "standard", reason: null, seq: 1 };
        case "cmd_mavi_list":
        case "cmd_terminal_list":
        case "cmd_list_terminal_sessions":
        case "cmd_list_detached_sessions":
        case "cmd_devmap_integration_survey":
          return [];
        case "cmd_terminal_spawn":
        case "cmd_spawn_terminal":
          return { session_id: "mock-pty-1", cols: 80, rows: 24 };
        case "cmd_terminal_resize":
        case "cmd_terminal_write":
        case "cmd_terminal_kill":
          return null;
        default:
          return null;
      }
    },
  };
})();
"""


def start_server(directory: Path):
    class QuietHandler(http.server.SimpleHTTPRequestHandler):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, directory=str(directory), **kwargs)

        def log_message(self, format, *args):
            pass

    socketserver.TCPServer.allow_reuse_address = True
    httpd = socketserver.TCPServer(("127.0.0.1", 0), QuietHandler)
    port = httpd.server_address[1]
    thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    thread.start()
    return httpd, port


def _read_new_log_lines(log_path: Path, offset: int) -> tuple[list[str], int]:
    if not log_path.exists():
        return [], offset
    with log_path.open("r", encoding="utf-8", errors="replace") as fh:
        fh.seek(offset)
        chunk = fh.read()
        new_offset = fh.tell()
    return chunk.splitlines(), new_offset


def run_check(screenshots_dir: Path | None, no_sandbox: bool = False) -> dict:
    if not (DIST_DIR / "index.html").exists():
        raise RuntimeError(f"Missing {DIST_DIR / 'index.html'} — run `bun run build` first.")

    httpd, port = start_server(DIST_DIR)
    url = f"http://127.0.0.1:{port}/index.html"
    chrome = os.environ.get("CHROME_BIN", "/usr/bin/google-chrome")

    boot_requests: list[str] = []
    open_requests: list[str] = []
    boot_bytes = 0
    boot_readpixels_warnings: list[str] = []
    open_readpixels_warnings: list[str] = []
    phase = "boot"
    log_offset = 0

    with tempfile.TemporaryDirectory(prefix="waylode-boot-defer-") as tmpdir:
        chrome_log = Path(tmpdir) / "chrome.log"
        launch_args = [
            "--disable-dev-shm-usage",
            "--enable-logging",
            "--v=0",
            f"--log-file={chrome_log}",
        ]
        if no_sandbox:
            launch_args.append("--no-sandbox")

        try:
            with sync_playwright() as p:
                browser = p.chromium.launch(
                    executable_path=chrome,
                    headless=True,
                    args=launch_args,
                )
                context = browser.new_context(viewport={"width": 1280, "height": 800})
                context.add_init_script(INIT_SCRIPT)
                page = context.new_page()

                cdp = context.new_cdp_session(page)
                cdp.send("Network.enable")
                cdp.send("Log.enable")

                def record_readpixels(text: str) -> None:
                    if "ReadPixels" not in text:
                        return
                    if phase == "boot":
                        boot_readpixels_warnings.append(text)
                    else:
                        open_readpixels_warnings.append(text)

                def on_loading_finished(params):
                    nonlocal boot_bytes
                    if phase == "boot":
                        boot_bytes += int(params.get("encodedDataLength", 0))

                cdp.on("Network.loadingFinished", on_loading_finished)
                cdp.on("Log.entryAdded", lambda params: record_readpixels(str(params.get("entry", {}).get("text", ""))))

                def on_request(req):
                    if phase == "boot":
                        boot_requests.append(req.url)
                    else:
                        open_requests.append(req.url)

                def on_console(msg):
                    record_readpixels(msg.text)

                page.on("request", on_request)
                page.on("console", on_console)

                page.goto(url, wait_until="networkidle")
                page.wait_for_timeout(1200)

                # Dismiss first-run walkthrough modal if present (it should not trigger TerminalPanel either).
                later_btn = page.locator("button", has_text="Later")
                if later_btn.count() > 0 and later_btn.first.is_visible():
                    later_btn.first.click()
                    page.wait_for_timeout(300)

                # Flush any browser/GPU-process ReadPixels diagnostics written during boot.
                boot_log_lines, log_offset = _read_new_log_lines(chrome_log, log_offset)
                for line in boot_log_lines:
                    record_readpixels(line)

                boot_terminal_chunks = [
                    u for u in boot_requests
                    if re.search(r"(TerminalPanel-|vendor-xterm)", u)
                ]
                dock_count_at_boot = page.locator("[data-terminal-dock]").count()
                pill = page.locator('[data-testid="terminal-pill"]')
                pill_visible = pill.count() > 0 and pill.first.is_visible()

                long_tasks = page.evaluate("() => window.__bootLongTasks || []")
                boot_tbt_ms = round(sum(max(0.0, t["duration"] - 50.0) for t in long_tasks), 1)

                if screenshots_dir is not None:
                    page.screenshot(path=str(screenshots_dir / "terminal-boot-collapsed.png"))

                # Assert boot invariants before opening the dock.
                assert len(boot_terminal_chunks) == 0, (
                    f"Expected zero TerminalPanel/xterm requests on boot, got: {boot_terminal_chunks}"
                )
                assert len(boot_readpixels_warnings) == 0, (
                    f"Expected zero ReadPixels GPU stall warnings on boot, got: {boot_readpixels_warnings}"
                )
                assert dock_count_at_boot == 0, (
                    f"Expected [data-terminal-dock] not mounted on boot, found {dock_count_at_boot}"
                )
                assert pill_visible, "Expected [data-testid='terminal-pill'] to be visible on collapsed boot"

                # Phase 2: Explicitly open the terminal dock via the Dock pill.
                phase = "open"
                t0 = time.perf_counter()
                pill.first.click()
                dock = page.locator("[data-terminal-dock]")
                dock.wait_for(state="visible", timeout=10000)
                # Wait for TerminalPanel and its mounted TerminalSession inside LazyView.
                session = page.locator("[data-terminal-session]").first
                session.wait_for(state="visible", timeout=10000)
                first_open_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                page.wait_for_timeout(600)

                open_log_lines, log_offset = _read_new_log_lines(chrome_log, log_offset)
                for line in open_log_lines:
                    record_readpixels(line)

                open_terminal_chunks = [
                    u for u in open_requests
                    if re.search(r"TerminalPanel-", u)
                ]
                dock_box = dock.bounding_box()
                session_box = session.bounding_box()

                if screenshots_dir is not None:
                    page.screenshot(path=str(screenshots_dir / "terminal-boot-opened.png"))

                assert len(open_terminal_chunks) >= 1, (
                    f"Expected TerminalPanel chunk to load on dock open, requests: {open_requests}"
                )
                assert dock_box is not None and dock_box["width"] > 0 and dock_box["height"] > 0, (
                    f"Expected visible non-zero dock bounding box, got: {dock_box}"
                )
                assert session_box is not None and session_box["width"] > 0 and session_box["height"] > 0, (
                    f"Expected visible non-zero terminal session bounding box, got: {session_box}"
                )

                browser.close()

                return {
                    "pass": True,
                    "boot_transfer_bytes": boot_bytes,
                    "boot_tbt_ms": boot_tbt_ms,
                    "boot_terminal_chunks": boot_terminal_chunks,
                    "boot_readpixels_warnings": len(boot_readpixels_warnings),
                    "first_open_ms": first_open_ms,
                    "open_terminal_chunks": [Path(u).name for u in open_terminal_chunks],
                    "open_readpixels_warnings": len(open_readpixels_warnings),
                    "dock_box": dock_box,
                    "session_box": session_box,
                }
        finally:
            httpd.shutdown()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots-dir", type=Path, default=None)
    parser.add_argument(
        "--no-sandbox",
        action="store_true",
        default=os.environ.get("CHROME_NO_SANDBOX") == "1",
        help="Disable Chromium's sandbox (opt-in for containerised CI environments; also enabled via CHROME_NO_SANDBOX=1).",
    )
    args = parser.parse_args()
    result = run_check(args.screenshots_dir, no_sandbox=args.no_sandbox)
    print(json.dumps(result, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
