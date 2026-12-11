import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SRC_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = join(SRC_DIR, "..");

const popoutHtml = readFileSync(join(REPO_ROOT, "popout.html"), "utf8");
const popoutEntry = readFileSync(join(SRC_DIR, "popout.ts"), "utf8");
const appSvelte = readFileSync(join(SRC_DIR, "App.svelte"), "utf8");
const viteConfig = readFileSync(join(REPO_ROOT, "vite.config.ts"), "utf8");
const popoutCap = JSON.parse(
  readFileSync(join(REPO_ROOT, "src-tauri", "capabilities", "popout.json"), "utf8"),
) as { permissions: string[] };

describe("dedicated popout entry point", () => {
  it("paints immediately with /theme-boot.js and excludes #gp-boot", () => {
    expect(popoutHtml).toContain('<script src="/theme-boot.js"></script>');
    expect(popoutHtml).toContain('<script type="module" src="/src/popout.ts"></script>');
    expect(popoutHtml).not.toContain("gp-boot");
    expect(viteConfig).toContain('popout: "popout.html"');
  });

  it("boots only detached-window primitives and excludes main-only startup", () => {
    expect(popoutEntry).toContain("applyPlatformClass()");
    expect(popoutEntry).toContain("configureSharedReads(SHARED_READ_COMMANDS)");
    expect(popoutEntry).toContain("configureReadCancellation(CANCELLABLE_READ_COMMANDS, cancelRead)");
    expect(popoutEntry).toContain("installGlobalDiagnostics(diagnostics)");
    expect(popoutEntry).toContain("installLogForwarding(diagnostics)");
    expect(popoutEntry).toContain("installDisplayPreferences()");
    expect(popoutEntry).toContain("mount(PopoutShell");

    for (const forbidden of [
      "App.svelte",
      "startIdleShedder",
      "installBackgroundScope",
      "createMenuSync",
      "runBootSequence",
      "syncWindowChrome",
      "installBrowseRequests",
      "installAgentKickoffRequests",
      "installChildSpawnListener",
      "registerBootListenersPromise",
    ]) {
      expect(popoutEntry, `popout.ts must not reference ${forbidden}`).not.toContain(forbidden);
    }
  });

  it("removes the legacy isPopoutMode branch from App.svelte", () => {
    expect(appSvelte).not.toContain("isPopoutMode");
    expect(appSvelte).not.toContain("loadPopoutShell");
    expect(appSvelte).not.toContain("PopoutShell");
  });

  it("denies main-only exit, hibernation, and menu commands in popout.json", () => {
    const permissions = new Set(popoutCap.permissions);
    for (const denied of [
      "allow-cmd-exit-app",
      "allow-cmd-exit-request-answer",
      "allow-cmd-set-exit-guard-ready",
      "allow-cmd-main-hibernate",
      "allow-cmd-main-ready",
      "allow-cmd-webview-idle-hint",
      "allow-cmd-set-menu-state",
      "allow-cmd-set-recent-menu",
      "allow-cmd-take-pending-open",
    ]) {
      expect(permissions.has(denied), `popout.json must not grant ${denied}`).toBe(false);
    }
  });
});
