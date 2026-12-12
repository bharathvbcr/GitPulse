import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PermissionsSettings from "./PermissionsSettings.svelte";
import {
  DEFAULT_NEVER_REQUESTED_PERMISSIONS,
  signingGuidance,
} from "../desktop/permissions";
import { resetHostPlatformForTests } from "../stores/platformStore";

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

  it("hides /Applications and macOS TCC details on Windows and aligns desktop notification status", () => {
    const winGuidance = signingGuidance(
      {
        executable_path: "C:\\Program Files\\Waylode\\waylode.exe",
        is_bundled: false,
        in_applications: false,
        translocated: false,
        bundle_id: null,
        signing_kind: "unknown",
        signing_detail: "codesign unavailable",
      },
      "windows",
    );
    expect(winGuidance.label).toBe("Windows executable");
    expect(winGuidance.summary).toContain("Windows");
    expect(winGuidance.summary).not.toContain("/Applications");
    expect(winGuidance.locationNote).toBe("");
    expect(winGuidance.persistenceNote).toBe("");

    expect(source).toContain('nonMacHost ? "App executable & host environment" : "App install & signing identity"');
    expect(source).toContain("{#if !nonMacHost}");
    expect(source).toContain("In-app inbox only");
    expect(source).toContain("nonMacPermissionsSummary($hostPlatform.os, $hostPlatform.desktop_notifications)");
  });
});
