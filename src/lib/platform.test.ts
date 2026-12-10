import { describe, it, expect } from "vitest";
import {
  fallbackHostPlatform,
  hostOSFromUserAgent,
  isHostOS,
  isMacOS,
  isTauri,
  parseHostPlatform,
} from "./platform";

/** Runs `body` with `navigator` stubbed, restoring the real one after. */
function withNavigator(value: unknown, body: () => void): void {
  const original = globalThis.navigator;
  Object.defineProperty(globalThis, "navigator", { value, configurable: true });
  try {
    body();
  } finally {
    Object.defineProperty(globalThis, "navigator", { value: original, configurable: true });
  }
}

describe("platform", () => {
  it("does not report Tauri inside the Node test runner", () => {
    expect(isTauri()).toBe(false);
  });

  it("detects macOS based on userAgent or userAgentData.platform", () => {
    withNavigator(
      { userAgentData: { platform: "macOS" }, userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" },
      () => expect(isMacOS()).toBe(true),
    );
    withNavigator(
      { userAgentData: { platform: "Windows" }, userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
      () => expect(isMacOS()).toBe(false),
    );
  });

  it("detects macOS from WebKit userAgent when userAgentData is absent", () => {
    withNavigator(
      { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15", maxTouchPoints: 0 },
      () => expect(isMacOS()).toBe(true),
    );
    withNavigator(
      { userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15", maxTouchPoints: 0 },
      () => expect(isMacOS()).toBe(false),
    );
  });

  it("detects macOS from Chromium userAgentData.platform case-insensitively", () => {
    withNavigator({ userAgentData: { platform: "macOS" }, userAgent: "", maxTouchPoints: 0 }, () =>
      expect(isMacOS()).toBe(true),
    );
    withNavigator({ userAgentData: { platform: "macos" }, userAgent: "", maxTouchPoints: 0 }, () =>
      expect(isMacOS()).toBe(true),
    );
  });

  it("excludes desktop-mode iPadOS via maxTouchPoints", () => {
    withNavigator(
      { userAgentData: { platform: "macOS" }, userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", maxTouchPoints: 5 },
      () => {
        expect(isMacOS()).toBe(false);
        expect(hostOSFromUserAgent()).toBe("unknown");
      },
    );
    withNavigator(
      { userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", maxTouchPoints: 5 },
      () => {
        expect(isMacOS()).toBe(false);
        expect(hostOSFromUserAgent()).toBe("unknown");
      },
    );
  });

  it("applies platform class to document element", async () => {
    const { applyPlatformClass } = await import("./platform");
    // No document environment
    expect(() => applyPlatformClass()).not.toThrow();

    // With document
    const classes = new Set<string>();
    (globalThis as Record<string, unknown>).document = {
      documentElement: {
        classList: {
          toggle: (cls: string, force: boolean) => {
            if (force) classes.add(cls);
            else classes.delete(cls);
          },
        },
      },
    };
    try {
      applyPlatformClass();
      expect(classes.has("macos")).toBe(isMacOS());
    } finally {
      delete (globalThis as Record<string, unknown>).document;
    }
  });
});

describe("host OS identity", () => {
  it("names each desktop host GitPulse ships to", () => {
    withNavigator(
      { userAgentData: { platform: "macOS" }, userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)" },
      () => expect(hostOSFromUserAgent()).toBe("macos"),
    );
    withNavigator(
      { userAgentData: { platform: "Windows" }, userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" },
      () => expect(hostOSFromUserAgent()).toBe("windows"),
    );
    withNavigator(
      { userAgentData: { platform: "Linux" }, userAgent: "Mozilla/5.0 (X11; Linux x86_64)" },
      () => expect(hostOSFromUserAgent()).toBe("linux"),
    );
  });

  it("classifies WebKit userAgent-only hosts without userAgentData", () => {
    withNavigator({ userAgent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/605.1.15" }, () =>
      expect(hostOSFromUserAgent()).toBe("macos"),
    );
    withNavigator({ userAgent: "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/605.1.15" }, () =>
      expect(hostOSFromUserAgent()).toBe("linux"),
    );
    withNavigator({ userAgent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64)" }, () =>
      expect(hostOSFromUserAgent()).toBe("windows"),
    );
  });

  it("classifies Chromium userAgentData.platform values directly", () => {
    withNavigator({ userAgentData: { platform: "macOS" }, userAgent: "" }, () =>
      expect(hostOSFromUserAgent()).toBe("macos"),
    );
    withNavigator({ userAgentData: { platform: "Windows" }, userAgent: "" }, () =>
      expect(hostOSFromUserAgent()).toBe("windows"),
    );
    withNavigator({ userAgentData: { platform: "Linux" }, userAgent: "" }, () =>
      expect(hostOSFromUserAgent()).toBe("linux"),
    );
    withNavigator({ userAgentData: { platform: "Android" }, userAgent: "Mozilla/5.0 (Linux; Android 14)" }, () =>
      expect(hostOSFromUserAgent()).toBe("unknown"),
    );
    withNavigator({ userAgentData: { platform: "Android" }, userAgent: "" }, () =>
      expect(hostOSFromUserAgent()).toBe("unknown"),
    );
  });

  /**
   * The gap `isMacOS()` alone cannot express, and the reason this exists:
   * Windows and Linux are different answers, not one "not Mac" bucket.
   */
  it("separates Windows from Linux", () => {
    expect(hostOSFromUserAgent("Win32", "Mozilla/5.0 (Windows NT 10.0)")).toBe("windows");
    expect(hostOSFromUserAgent("Linux x86_64", "Mozilla/5.0 (X11; Linux x86_64)")).toBe("linux");
  });

  it("does not mistake an Android UA or platform for desktop Linux", () => {
    // Android's UA contains "Linux" but is not a host GitPulse ships to, so it
    // must stay unknown rather than inherit desktop Linux behaviour.
    expect(hostOSFromUserAgent("Linux armv8l", "Mozilla/5.0 (Linux; Android 14) Mobile")).toBe(
      "unknown",
    );
    expect(hostOSFromUserAgent("Android", "Mozilla/5.0 (X11; Linux x86_64)")).toBe("unknown");
  });

  it("answers unknown rather than guessing when the webview says nothing", () => {
    expect(hostOSFromUserAgent("", "")).toBe("unknown");
  });

  it("claims no native capability before the backend answers", () => {
    withNavigator({ userAgentData: { platform: "macOS" }, userAgent: "Macintosh; Intel Mac OS X" }, () => {
      const fallback = fallbackHostPlatform();
      expect(fallback.os).toBe("macos");
      // Even on macOS: the webview cannot know whether the code compiled in.
      expect(fallback.dock_hiding).toBe(false);
      expect(fallback.browser_sessions).toBe(false);
      expect(fallback.native_material).toBe(false);
      expect(fallback.liquid_glass).toBe(false);
      expect(fallback.high_refresh).toBe(false);
      expect(fallback.keep_awake).toBe(false);
      expect(fallback.macos_bundle_trust).toBe(false);
      expect(fallback.pty_host_daemon).toBe(false);
      expect(fallback.agent_op_hooks).toBe(false);
    });
  });

  it.each([
    ["no field (an older backend)", { os: "macos" }],
    ["a truthy non-boolean", { os: "macos", native_material: "yes" }],
    ["a numeric flag", { os: "macos", native_material: 1 }],
  ])("reads native_material as false for %s", (_label, value) => {
    expect(parseHostPlatform(value).native_material).toBe(false);
  });

  it("recognises exactly the four host names", () => {
    for (const value of ["macos", "windows", "linux", "unknown"]) expect(isHostOS(value)).toBe(true);
    for (const value of ["darwin", "win32", "MacOS", "", null, undefined, 7])
      expect(isHostOS(value)).toBe(false);
  });
});

describe("host platform envelope", () => {
  it("reads the backend's snake_case capability fields", () => {
    expect(
      parseHostPlatform({
        os: "windows",
        dock_hiding: false,
        browser_sessions: false,
        native_material: false,
        liquid_glass: false,
        high_refresh: false,
        keep_awake: false,
        macos_bundle_trust: false,
        pty_host_daemon: false,
        agent_op_hooks: false,
      }),
    ).toEqual({
      os: "windows",
      dock_hiding: false,
      browser_sessions: false,
      native_material: false,
      liquid_glass: false,
      high_refresh: false,
      keep_awake: false,
      macos_bundle_trust: false,
      pty_host_daemon: false,
      agent_op_hooks: false,
    });
    expect(
      parseHostPlatform({
        os: "linux",
        dock_hiding: false,
        browser_sessions: false,
        native_material: false,
        liquid_glass: false,
        high_refresh: false,
        keep_awake: false,
        macos_bundle_trust: false,
        pty_host_daemon: true,
        agent_op_hooks: false,
      }),
    ).toEqual({
      os: "linux",
      dock_hiding: false,
      browser_sessions: false,
      native_material: false,
      liquid_glass: false,
      high_refresh: false,
      keep_awake: false,
      macos_bundle_trust: false,
      pty_host_daemon: true,
      agent_op_hooks: false,
    });
    expect(
      parseHostPlatform({
        os: "macos",
        dock_hiding: true,
        browser_sessions: true,
        native_material: true,
        liquid_glass: true,
        high_refresh: true,
        keep_awake: true,
        macos_bundle_trust: true,
        pty_host_daemon: true,
        agent_op_hooks: true,
      }),
    ).toEqual({
      os: "macos",
      dock_hiding: true,
      browser_sessions: true,
      native_material: true,
      liquid_glass: true,
      high_refresh: true,
      keep_awake: true,
      macos_bundle_trust: true,
      pty_host_daemon: true,
      agent_op_hooks: true,
    });
  });

  it.each([
    "liquid_glass",
    "high_refresh",
    "keep_awake",
    "macos_bundle_trust",
    "pty_host_daemon",
    "agent_op_hooks",
  ] as const)(
    "reads %s as false unless the backend sent exactly true",
    (field) => {
      expect(parseHostPlatform({ os: "macos" })[field]).toBe(false);
      expect(parseHostPlatform({ os: "macos", [field]: "yes" })[field]).toBe(false);
      expect(parseHostPlatform({ os: "macos", [field]: 1 })[field]).toBe(false);
      expect(parseHostPlatform({ os: "macos", [field]: true })[field]).toBe(true);
    },
  );

  /**
   * A check that could not run must never read like one that ran and passed.
   * Every malformed shape must deny the capability, never grant it.
   */
  it.each([
    ["null", null],
    ["a string", "macos"],
    ["an array", []],
    ["an empty object", {}],
    // The camelCase spelling the app uses internally is NOT the wire name;
    // reading it would make a rename on either side look like a live capability.
    ["a camelCased field name", { os: "macos", dockHiding: true }],
    ["a truthy non-boolean", { os: "macos", dock_hiding: "yes" }],
    ["a numeric flag", { os: "macos", dock_hiding: 1 }],
  ])("denies the capability given %s", (_label, value) => {
    expect(parseHostPlatform(value).dock_hiding).toBe(false);
  });

  it.each([
    ["no field (an older backend)", { os: "macos", dock_hiding: true }],
    ["a camelCased field name", { os: "macos", browserSessions: true }],
    ["a truthy non-boolean", { os: "macos", browser_sessions: "yes" }],
    ["a numeric flag", { os: "macos", browser_sessions: 1 }],
  ])("offers no browser sessions given %s", (_label, value) => {
    expect(parseHostPlatform(value).browser_sessions).toBe(false);
  });

  it("reports an OS name it does not recognise as unknown", () => {
    // Rust may name a host this union does not list. Inheriting the webview's
    // guess would claim a platform the backend just contradicted.
    expect(parseHostPlatform({ os: "freebsd", dock_hiding: false }).os).toBe("unknown");
    expect(parseHostPlatform({ dock_hiding: false }).os).toBe("unknown");
  });
});
