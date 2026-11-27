import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { render } from "svelte/server";
import PermissionsSettings from "./PermissionsSettings.svelte";
import { DEFAULT_NEVER_REQUESTED_PERMISSIONS } from "../desktop/permissions";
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
});
