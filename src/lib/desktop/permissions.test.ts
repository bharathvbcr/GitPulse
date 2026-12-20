// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_NEVER_REQUESTED_PERMISSIONS,
  listTrustedRepositories,
  openSystemSettingsPane,
  permissionBadge,
  readSystemPermissions,
  revokeTrustedRepository,
  signingGuidance,
  type AppBundleTrustInfo,
  type PermissionStatus,
  type SystemPermissionsSnapshot,
  type TrustedRepositoryEntry,
} from "./permissions";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe("permissions IPC helpers", () => {
  it("returns an honest browser-preview snapshot when outside Tauri", async () => {
    const snapshot = await readSystemPermissions();
    expect(snapshot.bundle.is_bundled).toBe(false);
    expect(snapshot.permissions.length).toBeGreaterThanOrEqual(4);
    expect(snapshot.never_requested).toEqual(DEFAULT_NEVER_REQUESTED_PERMISSIONS);
    expect(await listTrustedRepositories()).toEqual([]);
  });

  it("refuses System Settings and trust revocation outside Tauri when no invoke is injected", async () => {
    await expect(openSystemSettingsPane("notifications")).rejects.toThrow(/desktop app/i);
    await expect(revokeTrustedRepository("/tmp/repo")).rejects.toThrow(/desktop app/i);
  });

  it("forwards IPC commands with exact backend names and arguments", async () => {
    const fakeSnapshot: SystemPermissionsSnapshot = {
      os: "macos",
      bundle: {
        is_bundled: true,
        bundle_id: "dev.waylode.app",
        executable_path: "/Applications/Waylode.app/Contents/MacOS/Waylode",
        in_applications: true,
        translocated: false,
        signing_kind: "developer_id",
        signing_detail: "Developer ID Application",
      },
      permissions: [],
      never_requested: [...DEFAULT_NEVER_REQUESTED_PERMISSIONS],
    };
    const fakeTrusted: TrustedRepositoryEntry[] = [
      {
        path: "/Users/me/Documents/code/app",
        identity: "git:abc",
        scope: "repository",
        exists: true,
        protected_folder: "Documents",
      },
    ];
    const invokeMock = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_system_permissions_status") return fakeSnapshot;
      if (cmd === "cmd_list_trusted_repositories") return fakeTrusted;
      return undefined;
    }) as unknown as <T>(cmd: string, args?: Record<string, unknown>) => Promise<T>;

    await expect(readSystemPermissions(invokeMock)).resolves.toEqual(fakeSnapshot);
    expect(invokeMock).toHaveBeenCalledWith("cmd_system_permissions_status");

    await openSystemSettingsPane("files_and_folders", invokeMock);
    expect(invokeMock).toHaveBeenCalledWith("cmd_open_system_settings_pane", {
      pane: "files_and_folders",
    });

    await expect(listTrustedRepositories(invokeMock)).resolves.toEqual(fakeTrusted);
    expect(invokeMock).toHaveBeenCalledWith("cmd_list_trusted_repositories");

    await revokeTrustedRepository("/Users/me/Documents/code/app", invokeMock);
    expect(invokeMock).toHaveBeenCalledWith("cmd_revoke_repository_trust", {
      repoPath: "/Users/me/Documents/code/app",
    });
  });
});

describe("permissionBadge", () => {
  const cases: readonly [PermissionStatus, string, string][] = [
    ["granted", "Allowed", "ok"],
    ["active", "Active", "ok"],
    ["provisional", "Provisional", "info"],
    ["on_demand", "On demand", "info"],
    ["not_determined", "Not asked yet", "muted"],
    ["not_granted", "Not granted", "warn"],
    ["stale", "Needs re-approval", "warn"],
    ["denied", "Denied", "danger"],
    ["off", "Off", "muted"],
    ["unavailable", "Unavailable", "muted"],
    ["unknown", "Unknown", "muted"],
  ];

  it.each(cases)("maps %s to %s (%s)", (status, label, tone) => {
    expect(permissionBadge(status)).toEqual({ label, tone });
  });

  it("keeps optional not_granted permissions calm (muted) instead of warning", () => {
    expect(permissionBadge("not_granted", false)).toEqual({ label: "Not granted", tone: "muted" });
    expect(permissionBadge("not_granted", true)).toEqual({ label: "Not granted", tone: "warn" });
  });
});

describe("signingGuidance", () => {
  const baseBundle = (over: Partial<AppBundleTrustInfo> = {}): AppBundleTrustInfo => ({
    is_bundled: true,
    bundle_id: "dev.waylode.app",
    executable_path: "/Applications/Waylode.app/Contents/MacOS/Waylode",
    in_applications: true,
    translocated: false,
    signing_kind: "developer_id",
    signing_detail: "Signed",
    ...over,
  });

  it("treats Developer ID in /Applications as durable", () => {
    const guidance = signingGuidance(baseBundle());
    expect(guidance.label).toBe("Developer ID");
    expect(guidance.tone).toBe("ok");
    expect(guidance.locationNote).toContain("/Applications");
    expect(guidance.persistenceNote).toContain("remembers privacy approvals");
  });

  it("warns on ad-hoc and unsigned builds", () => {
    expect(signingGuidance(baseBundle({ signing_kind: "adhoc" })).tone).toBe("warn");
    expect(signingGuidance(baseBundle({ signing_kind: "unsigned" })).tone).toBe("warn");
  });

  it("notes when an app bundle sits outside /Applications or is unbundled", () => {
    expect(signingGuidance(baseBundle({ in_applications: false })).locationNote).toContain("outside /Applications");
    expect(signingGuidance(baseBundle({ is_bundled: false })).locationNote).toContain("unbundled");
  });
});
