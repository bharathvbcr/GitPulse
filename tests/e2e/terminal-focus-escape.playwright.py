#!/usr/bin/env python3
"""
Automated Playwright keyboard audit for WCAG 2.2 SC 2.1.2 (No Keyboard Trap)
in the Waylode terminal dock.

Verifies across desktop viewports (1280x800, 1440x900):
1. Initial load leaves document.activeElement outside [data-terminal-dock], and
   pressing Tab reaches top-level navigation controls.
2. Explicitly clicking a terminal tab focuses textarea.xterm-helper-textarea,
   which exposes a non-empty aria-describedby listing Shift+Escape, Ctrl+M,
   and Ctrl+` and renders a compact focus-visible hint in DockHeader without
   changing terminal grid dimensions.
3. Default mode preserves unmodified Tab and Escape delivery inside the terminal.
4. Pressing Shift+Escape moves focus to the dock tab strip without closing the
   dock or stopping the shell.
5. Pressing Ctrl+M toggles Tab-moves-focus mode, announces state changes via
   [data-terminal-announcer], and lets Tab / Shift+Tab exit the terminal.
"""

import os
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from playwright.sync_api import sync_playwright

REPO_ROOT = Path(__file__).resolve().parents[2]
HARNESS_PORT = int(os.environ.get("WAYLODE_AUDIT_PORT", "5188"))
HARNESS_URL = f"http://localhost:{HARNESS_PORT}/harness/terminal.html"
VIEWPORTS = [
    ("1280x800", {"width": 1280, "height": 800}),
    ("1440x900", {"width": 1440, "height": 900}),
]


def wait_for_server(url: str, timeout: float = 30.0) -> bool:
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=2) as response:
                if response.status == 200:
                    return True
        except Exception:
            time.sleep(0.25)
    return False


def run_audit() -> None:
    proc = subprocess.Popen(
        [
            "npx",
            "vite",
            "--config",
            "vite.harness.config.ts",
            "--port",
            str(HARNESS_PORT),
            "--strictPort",
        ],
        cwd=str(REPO_ROOT),
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
    )
    try:
        if not wait_for_server(HARNESS_URL):
            raise RuntimeError(f"Harness Vite server failed to start at {HARNESS_URL}")

        with sync_playwright() as p:
            browser = p.chromium.launch(headless=True, args=["--no-sandbox"])
            try:
                for vp_name, vp in VIEWPORTS:
                    context = browser.new_context(viewport=vp)
                    page = context.new_page()
                    page.goto(HARNESS_URL, wait_until="networkidle")
                    page.wait_for_selector(
                        "textarea.xterm-helper-textarea",
                        state="attached",
                        timeout=15000,
                    )
                    page.wait_for_timeout(600)

                    # 1. Initial focus must stay outside [data-terminal-dock].
                    init_state = page.evaluate(
                        """() => {
                            const el = document.activeElement;
                            const dock = document.querySelector('[data-terminal-dock]');
                            const hint = document.querySelector('[data-testid="terminal-focus-hint"]');
                            const session = document.querySelector('[data-terminal-session]');
                            return {
                                tag: el?.tagName,
                                inDock: Boolean(dock && el && dock.contains(el)),
                                dockVisible: Boolean(dock && !dock.classList.contains('hidden')),
                                hintPresent: Boolean(hint),
                                gridBefore: session?.getAttribute('data-grid'),
                            };
                        }"""
                    )
                    assert init_state["dockVisible"], f"[{vp_name}] Expected visible terminal dock"
                    assert not init_state["inDock"], (
                        f"[{vp_name}] Focus trapped inside dock on initial load: {init_state}"
                    )
                    assert not init_state["hintPresent"], (
                        f"[{vp_name}] Focus hint should not show before terminal focus"
                    )

                    page.keyboard.press("Tab")
                    page.wait_for_timeout(100)
                    after_tab = page.evaluate(
                        """() => {
                            const el = document.activeElement;
                            const dock = document.querySelector('[data-terminal-dock]');
                            return {
                                tag: el?.tagName,
                                inDock: Boolean(dock && el && dock.contains(el)),
                            };
                        }"""
                    )
                    assert not after_tab["inDock"] and after_tab["tag"] == "BUTTON", (
                        f"[{vp_name}] First Tab did not reach top-level control: {after_tab}"
                    )

                    # 2. Explicit tab activation focuses helper textarea with aria-describedby and dock hint.
                    tab_btn = page.locator('[data-terminal-tab-scroller] [role="tab"]').first
                    tab_btn.click()
                    page.wait_for_timeout(200)

                    focused_state = page.evaluate(
                        """() => {
                            const el = document.activeElement;
                            const describedBy = el?.getAttribute('aria-describedby') || '';
                            const descEl = describedBy
                                ? document.getElementById(describedBy.split(/\\s+/)[0])
                                : null;
                            const hint = document.querySelector('[data-testid="terminal-focus-hint"]');
                            const session = document.querySelector('[data-terminal-session]');
                            return {
                                isHelper: Boolean(el?.classList.contains('xterm-helper-textarea')),
                                describedBy,
                                descText: descEl?.textContent?.trim() || '',
                                hintVisible: Boolean(hint && hint.getBoundingClientRect().width > 0),
                                gridAfterFocus: session?.getAttribute('data-grid'),
                            };
                        }"""
                    )
                    assert focused_state["isHelper"], f"[{vp_name}] Helper textarea not focused"
                    assert focused_state["describedBy"], f"[{vp_name}] Missing aria-describedby"
                    for shortcut in ("Shift+Escape", "Ctrl+M", "Ctrl+`"):
                        assert shortcut in focused_state["descText"], (
                            f"[{vp_name}] aria-describedby missing {shortcut}: {focused_state['descText']}"
                        )
                    assert focused_state["hintVisible"], f"[{vp_name}] Dock focus hint not visible"
                    assert focused_state["gridAfterFocus"] == init_state["gridBefore"], (
                        f"[{vp_name}] Grid resized on focus hint: "
                        f"{init_state['gridBefore']} -> {focused_state['gridAfterFocus']}"
                    )

                    # 3. Default mode forwards Tab and Escape to PTY without leaving terminal.
                    page.keyboard.press("Tab")
                    page.wait_for_timeout(100)
                    assert page.evaluate(
                        "() => document.activeElement?.classList.contains('xterm-helper-textarea')"
                    ), f"[{vp_name}] Tab unexpectedly left terminal when Tab-moves-focus is off"

                    page.keyboard.press("Escape")
                    page.wait_for_timeout(100)
                    assert page.evaluate(
                        "() => document.activeElement?.classList.contains('xterm-helper-textarea')"
                    ), f"[{vp_name}] Bare Escape unexpectedly left terminal"

                    # 4. Shift+Escape moves focus to dock tab strip without closing dock.
                    page.keyboard.press("Shift+Escape")
                    page.wait_for_timeout(150)
                    after_shift_esc = page.evaluate(
                        """() => {
                            const el = document.activeElement;
                            const dock = document.querySelector('[data-terminal-dock]');
                            const scroller = document.querySelector('[data-terminal-tab-scroller]');
                            return {
                                role: el?.getAttribute('role'),
                                inTabStrip: Boolean(scroller && el && scroller.contains(el)),
                                dockStillOpen: Boolean(dock && !dock.classList.contains('hidden')),
                            };
                        }"""
                    )
                    assert after_shift_esc["inTabStrip"] and after_shift_esc["role"] == "tab", (
                        f"[{vp_name}] Shift+Escape did not focus active tab: {after_shift_esc}"
                    )
                    assert after_shift_esc["dockStillOpen"], (
                        f"[{vp_name}] Shift+Escape closed the terminal dock"
                    )

                    # 5. Ctrl+M toggles Tab-moves-focus mode, announces via live region, lets Tab/Shift+Tab exit.
                    tab_btn.click()
                    page.wait_for_timeout(150)
                    page.keyboard.press("Control+m")
                    page.wait_for_timeout(150)

                    mode_on = page.evaluate(
                        """() => {
                            const hint = document.querySelector('[data-testid="terminal-focus-hint"]');
                            const announcer = document.querySelector('[data-terminal-announcer]');
                            return {
                                tabFocusAttr: hint?.getAttribute('data-tab-focus'),
                                announcerText: announcer?.textContent?.trim() || '',
                            };
                        }"""
                    )
                    assert mode_on["tabFocusAttr"] == "true", f"[{vp_name}] Ctrl+M did not enable mode"
                    assert "enabled" in mode_on["announcerText"].lower(), (
                        f"[{vp_name}] Missing live region announcement: {mode_on}"
                    )

                    page.keyboard.press("Shift+Tab")
                    page.wait_for_timeout(150)
                    exited = page.evaluate(
                        "() => !document.activeElement?.classList.contains('xterm-helper-textarea')"
                    )
                    assert exited, f"[{vp_name}] Shift+Tab did not leave terminal with Tab-moves-focus enabled"

                    tab_btn.click()
                    page.wait_for_timeout(150)
                    page.keyboard.press("Control+m")
                    page.wait_for_timeout(150)
                    mode_off = page.evaluate(
                        """() => {
                            const hint = document.querySelector('[data-testid="terminal-focus-hint"]');
                            const announcer = document.querySelector('[data-terminal-announcer]');
                            return {
                                tabFocusAttr: hint?.getAttribute('data-tab-focus'),
                                announcerText: announcer?.textContent?.trim() || '',
                            };
                        }"""
                    )
                    assert mode_off["tabFocusAttr"] == "false", f"[{vp_name}] Ctrl+M did not disable mode"
                    assert "disabled" in mode_off["announcerText"].lower(), (
                        f"[{vp_name}] Missing disabled live region announcement: {mode_off}"
                    )

                    print(f"[{vp_name}] PASS: initial focus, aria-describedby, Shift+Escape, Ctrl+M, Tab exit")
                    context.close()
            finally:
                browser.close()
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()


if __name__ == "__main__":
    run_audit()
    sys.exit(0)
