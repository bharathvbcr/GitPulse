// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { APP_VERSION } from "../diagnostics/diagnostics";
import * as invokeModule from "../ipc/invoke";
import { interfaceStore } from "../stores/interfaceStore";
import {
  AUTO_CHECK_INTERVAL_MS,
  RELEASES_URL,
  checkForAppUpdate,
  UPDATE_RECHECK_MS,
  createRecheckGate,
  describeInstallGuidance,
  describeUpdateCheck,
  formatChecksumsCommand,
  isBetaVersion,
  isDismissed,
  lastUpdateCheck,
  maybeNotifyUpdate,
  resetUpdateCheckStateForTests,
  shouldAutoCheck,
  updateChannelMatches,
  updateCheckInFlight,
  type UpdateCheck,
} from "./updateCheck";

afterEach(() => {
  interfaceStore.setIncludeBetaUpdates(false);
  resetUpdateCheckStateForTests();
  vi.restoreAllMocks();
});

function result(overrides: Partial<UpdateCheck> = {}): UpdateCheck {
  return {
    currentVersion: "0.0.3",
    latestVersion: "1.2.3",
    updateAvailable: true,
    releaseUrl: "https://github.com/bharathvbcr/GitPulse/releases/tag/v1.2.3",
    checked: true,
    error: null,
    channel: "stable",
    arch: "aarch64",
    installMethod: "macos_app",
    recommendedAsset: "Waylode_1.2.3_universal.dmg",
    checksumsUrl:
      "https://github.com/bharathvbcr/GitPulse/releases/download/v1.2.3/Waylode_1.2.3_SHA256SUMS.txt",
    ...overrides,
  };
}

describe("shouldAutoCheck", () => {
  it("never runs while the preference is off", () => {
    expect(
      shouldAutoCheck({ checkForUpdates: false, lastUpdateCheckAt: 0 }, 1_000_000),
    ).toBe(false);
    // Even with an ancient last-check, opting out wins.
    expect(
      shouldAutoCheck({ checkForUpdates: false, lastUpdateCheckAt: 1 }, 1e12),
    ).toBe(false);
  });

  it("runs on the first enabled launch", () => {
    expect(
      shouldAutoCheck({ checkForUpdates: true, lastUpdateCheckAt: 0 }, 1_000_000),
    ).toBe(true);
  });

  it("throttles to one check per interval", () => {
    const now = 1_000_000_000;
    const justChecked = { checkForUpdates: true, lastUpdateCheckAt: now - 1000 };
    expect(shouldAutoCheck(justChecked, now)).toBe(false);

    const stale = {
      checkForUpdates: true,
      lastUpdateCheckAt: now - AUTO_CHECK_INTERVAL_MS,
    };
    expect(shouldAutoCheck(stale, now)).toBe(true);
  });

  it("re-checks when a future timestamp indicates the clock moved backwards", () => {
    // Matches Rust `updates::evaluate_with_backoff_mode`: a future timestamp
    // is not evidence of recency and must not lock out updates indefinitely.
    const now = 1_000_000_000;
    expect(
      shouldAutoCheck({ checkForUpdates: true, lastUpdateCheckAt: now + 5e9 }, now),
    ).toBe(true);
  });

  it("treats a corrupt timestamp as never checked", () => {
    const now = 1_000_000_000;
    for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, -1]) {
      expect(
        shouldAutoCheck({ checkForUpdates: true, lastUpdateCheckAt: bad }, now),
      ).toBe(true);
    }
  });
});

describe("describeUpdateCheck", () => {
  it("distinguishes a failed check from an up-to-date one", () => {
    const failed = describeUpdateCheck(
      result({ checked: false, updateAvailable: false, error: "host unreachable" }),
    );
    expect(failed.kind).toBe("failed");
    expect(failed.message).toContain("host unreachable");

    const current = describeUpdateCheck(
      result({ updateAvailable: false, latestVersion: "0.0.3" }),
    );
    expect(current.kind).toBe("current");
    expect(current.message).not.toContain("Couldn't");
  });

  it("names both versions when an update exists", () => {
    const status = describeUpdateCheck(result());
    expect(status.kind).toBe("available");
    expect(status.message).toContain("1.2.3");
    expect(status.message).toContain("0.0.3");
  });

  it("still reads as failed with no error text", () => {
    const status = describeUpdateCheck(result({ checked: false, error: null }));
    expect(status.kind).toBe("failed");
  });

  it("explains when a beta build is checked on the stable channel with no newer stable release", () => {
    const status = describeUpdateCheck(
      result({
        currentVersion: "1.3.0-beta.1",
        latestVersion: "1.3.0-beta.1",
        updateAvailable: false,
        channel: "stable",
      }),
    );
    expect(status.kind).toBe("current");
    expect(status.message).toContain("beta build");
    expect(status.message).toContain("Include beta releases");
  });

  it("reports when the running build is ahead of the latest published release on the channel", () => {
    const status = describeUpdateCheck(
      result({
        currentVersion: "1.4.0",
        latestVersion: "1.3.0",
        updateAvailable: false,
        channel: "stable",
      }),
    );
    expect(status.kind).toBe("current");
    expect(status.message).toContain("ahead of the latest published stable release (1.3.0)");
  });
});

describe("isBetaVersion, checksums, and install guidance", () => {
  it("identifies canonical beta versions only", () => {
    expect(isBetaVersion("1.3.0-beta.1")).toBe(true);
    expect(isBetaVersion("1.3.0")).toBe(false);
    expect(isBetaVersion("1.3.0-beta.0")).toBe(false);
    expect(isBetaVersion("1.3.0-rc.1")).toBe(false);
  });

  it("formats OS-specific SHA-256 verification commands for available assets", () => {
    const mac = formatChecksumsCommand(result(), "macos");
    expect(mac).toContain("shasum -a 256 -c -");
    expect(mac).toContain("Waylode_1.2.3_universal.dmg");
    expect(mac).toContain("Waylode_1.2.3_SHA256SUMS.txt");

    const linux = formatChecksumsCommand(
      result({ recommendedAsset: "Waylode_1.2.3_amd64.deb" }),
      "linux",
    );
    expect(linux).toContain("sha256sum -c -");
    expect(linux).toContain("Waylode_1.2.3_amd64.deb");

    const win = formatChecksumsCommand(
      result({ recommendedAsset: "Waylode_1.2.3_x64-setup.exe" }),
      "windows",
    );
    expect(win).toContain("Get-FileHash");
    expect(win).toContain("Waylode_1.2.3_x64-setup.exe");

    expect(formatChecksumsCommand(result({ recommendedAsset: null }), "macos")).toBeNull();
    expect(formatChecksumsCommand(result({ updateAvailable: false }), "macos")).toBeNull();
    expect(formatChecksumsCommand(result(), "unknown")).toBeNull();
  });

  it("returns install-method-specific upgrade instructions across all platforms", () => {
    expect(describeInstallGuidance(result({ updateAvailable: false }))).toBeNull();
    expect(describeInstallGuidance(result({ installMethod: "macos_app" }))?.warning).toContain(
      "launchctl",
    );
    expect(
      describeInstallGuidance(result({ installMethod: "macos_translocated" }))?.warning,
    ).toContain("App Translocation");
    expect(
      describeInstallGuidance(
        result({ installMethod: "linux_appimage", recommendedAsset: "Waylode_1.2.3_amd64.AppImage" }),
      )?.steps,
    ).toContain("chmod +x");
    expect(
      describeInstallGuidance(
        result({ installMethod: "linux_deb", recommendedAsset: "Waylode_1.2.3_amd64.deb" }),
      )?.steps,
    ).toContain("apt install");
    expect(
      describeInstallGuidance(
        result({ installMethod: "linux_rpm", recommendedAsset: "Waylode-1.2.3-1.x86_64.rpm" }),
      )?.steps,
    ).toContain("dnf upgrade");
    expect(
      describeInstallGuidance(
        result({ installMethod: "linux_rpm", recommendedAsset: null }),
      )?.title,
    ).toContain("stable-only");
    expect(
      describeInstallGuidance(
        result({ installMethod: "windows_installer", recommendedAsset: "Waylode_1.2.3_x64-setup.exe" }),
      )?.steps,
    ).toContain("upgrade in place");
    expect(
      describeInstallGuidance(result({ installMethod: "dev_build", recommendedAsset: null }))
        ?.steps,
    ).toContain("check:schema-parity");
    expect(describeInstallGuidance(result({ installMethod: "unknown" }))?.title).toBe(
      "Manual upgrade",
    );
  });
});

describe("isDismissed", () => {
  it("matches only the exact dismissed version", () => {
    expect(isDismissed(result({ latestVersion: "1.2.3" }), "1.2.3")).toBe(true);
    expect(isDismissed(result({ latestVersion: "2.3.4" }), "1.2.3")).toBe(false);
    expect(isDismissed(result(), "")).toBe(false);
  });

  it("never treats an unchecked result as dismissed", () => {
    expect(isDismissed(result({ checked: false }), "1.2.3")).toBe(false);
    expect(isDismissed(result({ updateAvailable: false }), "1.2.3")).toBe(false);
  });
});

describe("checkForAppUpdate", () => {
  it("passes the registered command name through the IPC seam", async () => {
    const invokeFn = vi.fn().mockResolvedValue(result());
    const out = await checkForAppUpdate(invokeFn);
    expect(invokeFn).toHaveBeenCalledWith("cmd_check_app_update", {
      includeBetas: false,
      manual: false,
    });
    expect(get(lastUpdateCheck)).toEqual(out);
  });

  it("passes manual: true when requested via options", async () => {
    const invokeFn = vi.fn().mockResolvedValue(result());
    await checkForAppUpdate({ invokeFn, manual: true });
    expect(invokeFn).toHaveBeenCalledWith("cmd_check_app_update", {
      includeBetas: false,
      manual: true,
    });
  });

  it("asks for betas only while the user has opted into them", async () => {
    const invokeFn = vi.fn().mockResolvedValue(result());
    interfaceStore.setIncludeBetaUpdates(true);
    try {
      await checkForAppUpdate(invokeFn);
      expect(invokeFn).toHaveBeenLastCalledWith("cmd_check_app_update", {
        includeBetas: true,
        manual: false,
      });
    } finally {
      interfaceStore.setIncludeBetaUpdates(false);
    }
    await checkForAppUpdate(invokeFn);
    expect(invokeFn).toHaveBeenLastCalledWith("cmd_check_app_update", {
      includeBetas: false,
      manual: false,
    });
  });

  it("coalesces identical channel+mode checks but isolates different channels or manual mode", async () => {
    const resolvers: Array<(value: UpdateCheck) => void> = [];
    const invokeSpy = vi.spyOn(invokeModule, "invoke").mockImplementation(
      () =>
        new Promise<UpdateCheck>((resolve) => {
          resolvers.push(resolve);
        }) as never,
    );

    const p1 = checkForAppUpdate();
    const p2 = checkForAppUpdate();
    expect(p1).toBe(p2);
    expect(get(updateCheckInFlight)).toBe(true);
    expect(invokeSpy).toHaveBeenCalledTimes(1);

    // Manual check on the same channel gets its own request (does not reuse auto).
    const pManual = checkForAppUpdate({ manual: true });
    expect(pManual).not.toBe(p1);
    expect(invokeSpy).toHaveBeenCalledTimes(2);

    // Switching to beta starts a separate beta check rather than returning the stable one.
    interfaceStore.setIncludeBetaUpdates(true);
    const pBeta = checkForAppUpdate();
    expect(pBeta).not.toBe(p1);
    expect(invokeSpy).toHaveBeenCalledTimes(3);

    resolvers[0]!(result({ channel: "stable", latestVersion: "1.2.3" }));
    resolvers[1]!(result({ channel: "stable", latestVersion: "1.2.4" }));
    resolvers[2]!(result({ channel: "beta", latestVersion: "1.3.0-beta.1" }));

    const [r1, rManual, rBeta] = await Promise.all([p1, pManual, pBeta]);
    expect(r1.latestVersion).toBe("1.2.3");
    expect(rManual.latestVersion).toBe("1.2.4");
    expect(rBeta.latestVersion).toBe("1.3.0-beta.1");
    expect(get(updateCheckInFlight)).toBe(false);
  });

  it("does not let a slow stale check clobber lastUpdateCheck after a channel switch or newer check", async () => {
    let resolveSlowStable!: (value: UpdateCheck) => void;
    let resolveFastBeta!: (value: UpdateCheck) => void;
    const slowStable = checkForAppUpdate(
      () => new Promise<UpdateCheck>((resolve) => { resolveSlowStable = resolve; }),
    );

    interfaceStore.setIncludeBetaUpdates(true);
    const fastBeta = checkForAppUpdate(
      () => new Promise<UpdateCheck>((resolve) => { resolveFastBeta = resolve; }),
    );

    const betaRes = result({ channel: "beta", latestVersion: "1.3.0-beta.2" });
    resolveFastBeta(betaRes);
    await fastBeta;
    expect(get(lastUpdateCheck)).toEqual(betaRes);

    // Slow stable check finishes later: must NOT overwrite beta lastUpdateCheck.
    resolveSlowStable(result({ channel: "stable", latestVersion: "1.2.3" }));
    await slowStable;
    expect(get(lastUpdateCheck)).toEqual(betaRes);

    // Out-of-order resolves on the same channel also keep the newer sequence.
    let resolveOlder!: (value: UpdateCheck) => void;
    let resolveNewer!: (value: UpdateCheck) => void;
    const older = checkForAppUpdate(
      () => new Promise<UpdateCheck>((resolve) => { resolveOlder = resolve; }),
    );
    const newer = checkForAppUpdate(
      () => new Promise<UpdateCheck>((resolve) => { resolveNewer = resolve; }),
    );
    const newerRes = result({ channel: "beta", latestVersion: "1.3.0-beta.4" });
    resolveNewer(newerRes);
    await newer;
    resolveOlder(result({ channel: "beta", latestVersion: "1.3.0-beta.3" }));
    await older;
    expect(get(lastUpdateCheck)).toEqual(newerRes);
  });

  it("turns a rejected invoke into an unchecked result with APP_VERSION and RELEASES_URL", async () => {
    const invokeFn = vi.fn().mockRejectedValue(new Error("bridge torn down"));
    const out = await checkForAppUpdate(invokeFn);
    expect(out.checked).toBe(false);
    expect(out.updateAvailable).toBe(false);
    expect(out.currentVersion).toBe(APP_VERSION);
    expect(out.releaseUrl).toBe(RELEASES_URL);
    expect(out.channel).toBe("stable");
    expect(out.error).toBe("bridge torn down");
  });

  it("stringifies a non-Error rejection", async () => {
    const out = await checkForAppUpdate(vi.fn().mockRejectedValue("plain string"));
    expect(out.checked).toBe(false);
    expect(out.error).toBe("plain string");
    expect(out.releaseUrl).toBe(RELEASES_URL);
  });
});

describe("maybeNotifyUpdate", () => {
  function deps(overrides: Record<string, unknown> = {}) {
    return {
      prefs: {
        checkForUpdates: true,
        lastUpdateCheckAt: 0,
        dismissedUpdateVersion: "",
      },
      now: 1_000_000_000,
      check: vi.fn().mockResolvedValue(result()),
      markChecked: vi.fn(),
      notify: vi.fn(),
      onError: vi.fn(),
      ...overrides,
    };
  }

  it("makes no request at all while opted out", async () => {
    const d = deps({
      prefs: { checkForUpdates: false, lastUpdateCheckAt: 0, dismissedUpdateVersion: "" },
    });
    await expect(maybeNotifyUpdate(d)).resolves.toBe("skipped");
    expect(d.check).not.toHaveBeenCalled();
    expect(d.notify).not.toHaveBeenCalled();
  });

  it("notifies once for an available release", async () => {
    const d = deps();
    await expect(maybeNotifyUpdate(d)).resolves.toBe("notified");
    expect(d.notify).toHaveBeenCalledTimes(1);
    expect(d.markChecked).toHaveBeenCalledWith(d.now);
  });

  it("stays silent for a version already dismissed", async () => {
    const d = deps({
      prefs: {
        checkForUpdates: true,
        lastUpdateCheckAt: 0,
        dismissedUpdateVersion: "1.2.3",
      },
    });
    await expect(maybeNotifyUpdate(d)).resolves.toBe("current");
    expect(d.notify).not.toHaveBeenCalled();
    // The check still ran and still counts against the throttle.
    expect(d.markChecked).toHaveBeenCalledWith(d.now);
  });

  it("speaks up again for a newer version than the dismissed one", async () => {
    const d = deps({
      check: vi.fn().mockResolvedValue(result({ latestVersion: "2.3.4" })),
      prefs: {
        checkForUpdates: true,
        lastUpdateCheckAt: 0,
        dismissedUpdateVersion: "1.2.3",
      },
    });
    await expect(maybeNotifyUpdate(d)).resolves.toBe("notified");
    expect(d.notify).toHaveBeenCalledTimes(1);
  });

  it("routes a failed check to diagnostics and does not burn the throttle", async () => {
    const d = deps({
      check: vi.fn().mockResolvedValue(
        result({ checked: false, updateAvailable: false, error: "offline" }),
      ),
    });
    await expect(maybeNotifyUpdate(d)).resolves.toBe("failed");
    expect(d.onError).toHaveBeenCalledTimes(1);
    expect(d.notify).not.toHaveBeenCalled();
    // The next launch must retry rather than wait out a full day.
    expect(d.markChecked).not.toHaveBeenCalled();
  });

  it("never notifies when the running build is current", async () => {
    const d = deps({
      check: vi
        .fn()
        .mockResolvedValue(result({ updateAvailable: false, latestVersion: "0.0.3" })),
    });
    await expect(maybeNotifyUpdate(d)).resolves.toBe("current");
    expect(d.notify).not.toHaveBeenCalled();
  });
});

describe("createRecheckGate (the hourly gate on the App update timer)", () => {
  it("passes only once the period has elapsed, then restarts the period", () => {
    let t = 1_000;
    const due = createRecheckGate(() => t);
    // The adaptive timer ticks every minute; none of the first 59 may check.
    for (let i = 0; i < 59; i += 1) {
      t += 60_000;
      expect(due(), `tick ${i + 1}`).toBe(false);
    }
    t += 60_000;
    expect(due()).toBe(true);
    // Passing restarts the period rather than letting every later tick through.
    t += 60_000;
    expect(due()).toBe(false);
    t += UPDATE_RECHECK_MS - 60_000;
    expect(due()).toBe(true);
  });

  it("a clock set back restarts the period instead of stalling rechecks", () => {
    let t = 10 * UPDATE_RECHECK_MS;
    const due = createRecheckGate(() => t);
    t = UPDATE_RECHECK_MS; // moved back nine hours
    expect(due()).toBe(false);
    t += UPDATE_RECHECK_MS;
    expect(due()).toBe(true);
  });

  it("is wired into the deferred post-mount boot update timer", async () => {
    const { readFileSync } = await import("node:fs");
    const app = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    const postMountBoot = readFileSync(new URL("../boot/postMountBoot.ts", import.meta.url), "utf8");
    expect(app).toContain('import("./lib/boot/postMountBoot")');
    expect(postMountBoot).toMatch(/createRecheckGate\(Date\.now\)/);
    expect(postMountBoot).toMatch(/!updateRecheckDue\(\)\) return;\s+runBackgroundUpdateCheck\(\)/);
    expect(postMountBoot).toContain("getUpdaterChannelStatus");
    expect(postMountBoot).toContain("waylode:open-settings");
    expect(postMountBoot).toContain("onUpdaterStatusChanged");
  });
});

describe("signed OSS updater routing", () => {
  it("routes default checkForAppUpdate through cmd_updater_check without calling cmd_check_app_update", async () => {
    const invokeSpy = vi
      .spyOn(invokeModule, "invoke")
      .mockResolvedValue(result({ channel: "oss-stable" }) as never);

    interfaceStore.setIncludeBetaUpdates(false);
    await checkForAppUpdate({ manual: true });
    expect(invokeSpy).toHaveBeenCalledWith("cmd_updater_check", {
      channel: "oss-stable",
      manual: true,
      confirmLabsToOssDowngrade: undefined,
    });
    expect(invokeSpy).not.toHaveBeenCalledWith("cmd_check_app_update", expect.anything());

    interfaceStore.setIncludeBetaUpdates(true);
    try {
      await checkForAppUpdate({ manual: false });
      expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_check", {
        channel: "oss-beta",
        manual: false,
        confirmLabsToOssDowngrade: undefined,
      });
    } finally {
      interfaceStore.setIncludeBetaUpdates(false);
    }
  });

  it("matches OSS backend channel names to UI stable/beta channels", () => {
    expect(updateChannelMatches("oss-stable", "stable")).toBe(true);
    expect(updateChannelMatches("oss-beta", "beta")).toBe(true);
    expect(updateChannelMatches("oss-beta", "stable")).toBe(false);
    expect(updateChannelMatches("oss-stable", "beta")).toBe(false);
    expect(updateChannelMatches("labs-stable", "stable")).toBe(false);
    expect(updateChannelMatches(null, "stable")).toBe(true);
  });

  it("uses canonical updaterChannelStatus over stale interfaceStore.includeBetaUpdates", async () => {
    const { updaterChannelStatus } = await import("./updaterClient");
    const invokeSpy = vi
      .spyOn(invokeModule, "invoke")
      .mockResolvedValue(result({ channel: "oss-beta" }) as never);

    interfaceStore.setIncludeBetaUpdates(false);
    updaterChannelStatus.set({
      current_version: "0.2.0-beta.2",
      channel: "oss-beta",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_headless_suite",
      self_swap_supported: true,
      rollback_available: false,
    });
    await checkForAppUpdate({ manual: true });
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_check", {
      channel: "oss-beta",
      manual: true,
      confirmLabsToOssDowngrade: undefined,
    });

    interfaceStore.setIncludeBetaUpdates(true);
    updaterChannelStatus.set({
      current_version: "0.2.0-beta.2",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_headless_suite",
      self_swap_supported: true,
      rollback_available: false,
    });
    await checkForAppUpdate({ manual: false });
    expect(invokeSpy).toHaveBeenLastCalledWith("cmd_updater_check", {
      channel: "oss-stable",
      manual: false,
      confirmLabsToOssDowngrade: undefined,
    });
  });
});
