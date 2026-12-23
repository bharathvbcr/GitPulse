// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  keepAwakeBrightnessRestoreRefused,
  keepAwakeRelaunchBrowserMessage,
  nonMacPermissionsSummary,
  translocationWarningCopy,
} from "./platformCopy";

describe("copy that has to carry the right facts", () => {
  it("names the browser, bundle and process the relaunch will quit", () => {
    const message = keepAwakeRelaunchBrowserMessage("Chromium", "org.example.chromium", 4321);
    expect(message).toContain("Chromium (org.example.chromium, PID 4321)");
    expect(message).toContain("--disable-renderer-backgrounding");
  });

  it("names only the brightness that was not restored", () => {
    expect(keepAwakeBrightnessRestoreRefused(true, true)).toContain("both built-in display and keyboard");
    const display = keepAwakeBrightnessRestoreRefused(true, false);
    expect(display).toContain("display brightness");
    expect(display).not.toContain("keyboard");
    const keyboard = keepAwakeBrightnessRestoreRefused(false, true);
    expect(keyboard).toContain("keyboard backlight");
    expect(keyboard).not.toContain("display");
  });

  it("names the host the permissions page is on", () => {
    expect(nonMacPermissionsSummary("windows")).toContain("On Windows,");
    expect(nonMacPermissionsSummary("linux")).toContain("On Linux,");
  });

  it("tells a translocated app where to move", () => {
    expect(translocationWarningCopy()).toContain("Move Waylode.app to /Applications");
  });
});
