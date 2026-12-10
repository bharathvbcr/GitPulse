import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import PermissionsSettings from "./PermissionsSettings.svelte";
import { DEFAULT_NEVER_REQUESTED_PERMISSIONS } from "../desktop/permissions";
import { resetHostPlatformForTests } from "../stores/platformStore";

afterEach(() => {
  vi.unstubAllGlobals();
  resetHostPlatformForTests();
});

const source = readFileSync(
  join(dirname(fileURLToPath(import.meta.url)), "PermissionsSettings.svelte"),
  "utf8",
);

const asRendered = (text: string): string =>
  text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

describe("PermissionsSettings", () => {
  it("renders all four privacy & permissions cards with matching data-setting ids", () => {
    resetHostPlatformForTests({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: false,
      high_refresh: false,
    });
    const { body } = render(PermissionsSettings, { props: { active: true } });

    for (const id of [
      "permissions-environment",
      "permissions-macos",
      "permissions-repo-trust",
      "permissions-privacy-label",
    ]) {
      expect(body, `missing ${id}`).toContain(`data-setting="${id}"`);
    }

    expect(body).toContain("App install &amp; signing identity");
    expect(body).toContain("Operating system permissions");
    expect(body).toContain("Trusted repositories");
    expect(body).toContain("What Waylode never requests");
    expect(body).toContain("Local-first guarantee");
  });

  // Repositories admitted by a trusted folder, or because nothing in their Git
  // setup runs code, have no stored approval, so the list never shows them. The
  // empty state may not say that every repository without a record is asked about.
  it("does not claim every unlisted repository needs approval", () => {
    const { body } = render(PermissionsSettings, { props: { active: true } });
    expect(body).toContain("No individual repository approvals are recorded.");
    expect(body).toContain("trusted without one");
    expect(body).not.toContain("in an untrusted repository");
    expect(source).toContain("Waylode will stop reading and running anything in");
    expect(source).toContain("even if a trusted folder holds it or its Git setup runs no code");
  });

  it("renders the 2-column privacy nutrition label with every never-requested item", () => {
    const { body } = render(PermissionsSettings, { props: { active: true } });
    expect(body).toContain("grid-cols-1 sm:grid-cols-2");
    for (const item of DEFAULT_NEVER_REQUESTED_PERMISSIONS) {
      expect(body).toContain(asRendered(item.label));
      expect(body).toContain(asRendered(item.reason));
    }
  });

  it("wires in-app confirmation, notification authorization, and focus refresh safely", () => {
    expect(source).toContain("askConfirm(");
    expect(source).not.toContain("window.confirm");
    expect(source).not.toContain("tabindex=");
    expect(source).toContain("nativeNotificationStatus(true)");
    expect(source).toContain("openSystemSettingsPane(");
    expect(source).toContain('window.addEventListener("focus", onFocus)');
    expect(source).toContain("translocationWarningCopy()");
    expect(source).toContain("Repository + worktrees");
    expect(source).toContain("Checkout only");
  });

  it.each(["windows", "linux"] as const)(
    "hides /Applications badges and macOS signing notes in Card 1 and states notification availability on %s",
    (os) => {
      vi.stubGlobal("window", { __TAURI_INTERNALS__: {} });
      resetHostPlatformForTests({
        os,
        dock_hiding: false,
        browser_sessions: false,
        native_material: false,
        liquid_glass: false,
        high_refresh: false,
      });
      const { body } = render(PermissionsSettings, { props: { active: true } });

      expect(body).toContain('data-setting="permissions-environment"');
      expect(body).toContain('data-testid="permissions-environment-nonmac"');
      expect(body).not.toContain('data-testid="permissions-applications-badge"');
      expect(body).not.toContain('data-testid="permissions-signing-badge"');
      expect(body).not.toContain("App install &amp; signing identity");
      expect(body).not.toContain("/Applications");
      expect(body).toContain('data-setting="permissions-macos"');
      expect(body).toContain("Desktop notifications are not yet available");
      expect(body).toContain('data-setting="permissions-repo-trust"');
      expect(body).toContain('data-setting="permissions-privacy-label"');
    },
  );
});
