import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import HostOpsDrawer from "./HostOpsDrawer.svelte";
import { stripMarkupComments } from "../dom/markupText";

const here = dirname(fileURLToPath(import.meta.url));
const drawerSource = readFileSync(join(here, "HostOpsDrawer.svelte"), "utf8");
const appSource = readFileSync(join(here, "..", "..", "App.svelte"), "utf8");

describe("HostOpsDrawer", () => {
  it("renders nothing when closed so host polling and listeners stay inactive", () => {
    const visible = stripMarkupComments(render(HostOpsDrawer, { props: { isOpen: false } }).body).trim();
    expect(visible).toBe("");
  });

  it("renders Host load, Memory protection, and Terminal incidents when open without requiring an open repository", () => {
    const { body } = render(HostOpsDrawer, { props: { isOpen: true } });
    expect(body).toContain('data-testid="host-ops-drawer"');
    expect(body).toContain('role="dialog"');
    expect(body).toContain('aria-modal="true"');
    expect(body).toContain("Host Operations");
    expect(body).toContain('data-host-ops-section="host-load"');
    expect(body).toContain('data-testid="host-load"');
    expect(body).toContain('data-testid="host-relief"');
    expect(body).toContain("Memory protection");
    expect(body).toContain('data-host-ops-section="terminal-incidents"');
    expect(body).toContain("Terminal incidents");
    expect(body).toContain('data-testid="host-ops-close"');
  });

  it("composes the shared Dialog sheet shell and hands off cleanly to steward Settings", () => {
    expect(drawerSource).toContain('import Dialog from "./Dialog.svelte"');
    expect(drawerSource).toContain('size="sheet"');
    expect(drawerSource).toContain('sheetWidth="wide"');
    expect(drawerSource).toContain("{returnFocusTo}");
    expect(drawerSource).toContain("restoreFocus={() => !suppressFocusRestore}");
    expect(drawerSource).toContain("onBeforeOpenSettings={handoffToSettings}");
    expect(drawerSource).not.toContain("svelte-ignore");
  });

  it("mounts outside the repository surface in App.svelte, before Settings, with load-error recovery", () => {
    const repoBlockEnd = appSource.indexOf("<!-- The gate reads the saved tour at launch");
    const hostOpsMount = appSource.indexOf("load={loadHostOpsDrawer}");
    const settingsMount = appSource.indexOf("load={loadSettingsModal}");
    expect(repoBlockEnd).toBeGreaterThan(-1);
    expect(hostOpsMount).toBeGreaterThan(repoBlockEnd);
    expect(hostOpsMount).toBeLessThan(settingsMount);
    expect(appSource).toContain('window.addEventListener("gitpulse:host-ops", openHostOps)');
    expect(appSource).toContain("onLoadError={() => {");
    expect(appSource).toContain('{#if !hostLoadInStatusBar && $interfaceStore.statusBarWidgets.host_load && !elementHidden("host-load", $featureStore.disabled)}');
  });
});
