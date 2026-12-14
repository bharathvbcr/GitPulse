import { writable } from "svelte/store";
import { describe, expect, it, vi } from "vitest";
import type { AppearanceTarget } from "./apply";

const applyMock = vi.hoisted(() => {
  const fullStop = vi.fn();
  const installAppearance = vi.fn(() => fullStop);
  return { fullStop, installAppearance };
});

const motionMock = vi.hoisted(() => {
  const motionStop = vi.fn();
  const installWallpaperMotion = vi.fn((opts: { startPulse: () => () => void }) => {
    const stopPulse = opts.startPulse();
    stopPulse();
    return motionStop;
  });
  return { motionStop, installWallpaperMotion };
});

const wallpaperMock = vi.hoisted(() => ({
  customWallpaper: {
    subscribe(fn: (value: null) => void) {
      fn(null);
      return () => {};
    },
  },
}));

vi.mock("./apply", () => ({
  installAppearance: applyMock.installAppearance,
}));

vi.mock("./wallpaperMotion", () => ({
  installWallpaperMotion: motionMock.installWallpaperMotion,
}));

vi.mock("./wallpaperStore", () => ({
  customWallpaper: wallpaperMock.customWallpaper,
}));

import {
  APPEARANCE_DEFAULTS,
  installStartupAppearance,
  isFieldLevel,
  sanitizeStartupAppearance,
} from "./startupApply";

function createFakeTarget(): AppearanceTarget & {
  props: Map<string, string>;
  attrs: Map<string, string>;
} {
  const props = new Map<string, string>();
  const attrs = new Map<string, string>();
  return {
    props,
    attrs,
    style: {
      setProperty: (name: string, value: string) => {
        props.set(name, value);
      },
      removeProperty: (name: string) => {
        props.delete(name);
        return "";
      },
    },
    setAttribute: (name: string, value: string) => {
      attrs.set(name, value);
    },
    removeAttribute: (name: string) => {
      attrs.delete(name);
    },
  };
}

describe("ui/appearance/startupApply", () => {
  it("validates field levels and sanitizes persisted startup appearance", () => {
    expect(isFieldLevel("off")).toBe(true);
    expect(isFieldLevel("subtle")).toBe(true);
    expect(isFieldLevel("vivid")).toBe(true);
    expect(isFieldLevel("bright")).toBe(false);

    const darkTheme = { name: "Night", appearance: "dark", colors: { bg: "#000000" } };
    const lightTheme = { name: "Day", appearance: "light", colors: { bg: "#ffffff" } };

    const sanitized = sanitizeStartupAppearance({
      accent: "invalid-accent",
      customAccent: "  #AAbbCC ",
      customTheme: darkTheme,
      customThemeByAppearance: { light: lightTheme },
      fontUi: "Inter",
      fontMono: "JetBrains Mono",
      density: "compact",
      radiusScale: 2,
      materialIntensity: { light: -1, dark: 0.6 },
      floatBlur: 99,
      fieldLevel: "subtle",
      fieldHue: -30,
      reduceTransparency: true,
      backdrop: "none",
      wallpaperIntensity: 0.01,
      wallpaperMotion: true,
      savedThemes: [darkTheme, "not-a-theme", lightTheme],
      logoStyle: "invalid",
      logoPalette: "invalid",
    });

    expect(sanitized.accent).toBe(APPEARANCE_DEFAULTS.accent);
    expect(sanitized.customAccent).toBe("#aabbcc");
    expect(sanitized.customThemeByAppearance?.dark).toEqual(darkTheme);
    expect(sanitized.customThemeByAppearance?.light).toEqual(lightTheme);
    expect(sanitized.radiusScale).toBe(1.25);
    expect(sanitized.materialIntensity).toEqual({ light: 0, dark: 0.6 });
    expect(sanitized.floatBlur).toBe(40);
    expect(sanitized.fieldLevel).toBe("subtle");
    expect(sanitized.fieldHue).toBe(330);
    expect(sanitized.reduceTransparency).toBe(true);
    expect(sanitized.wallpaperIntensity).toBe(0.1);
    expect(sanitized.wallpaperMotion).toBe(true);
    expect(sanitized.savedThemes).toHaveLength(2);

    const scalarMaterial = sanitizeStartupAppearance({
      materialIntensity: 0.4,
      customAccent: 123,
    });
    expect(scalarMaterial.materialIntensity).toEqual({ light: 0.4, dark: 0.4 });
    expect(scalarMaterial.customAccent).toBe("");
  });

  it("applies fast startup CSS and upgrades to full appearance + wallpaper motion on demand", async () => {
    const target = createFakeTarget();
    const prefs = writable({
      ...APPEARANCE_DEFAULTS,
      fontUi: "Inter",
      fontMono: "JetBrains Mono",
      radiusScale: 0.75,
      density: "compact" as const,
      floatBlur: 0,
      fieldLevel: "subtle" as const,
      reduceTransparency: true,
    });
    const theme = writable<"dark" | "light">("dark");
    const platform = writable({ native_material: true, os: "macos" });
    const pulse = writable(null);
    const startPulse = vi.fn(() => vi.fn());

    const stop = installStartupAppearance({
      prefs,
      theme,
      platform,
      pulse,
      startPulse,
      target,
    });

    expect(target.props.get("--gp-font-ui")).toContain("Inter");
    expect(target.props.get("--gp-font-mono")).toContain("JetBrains Mono");
    expect(target.props.get("--gp-radius-scale")).toBe("0.75");
    expect(target.props.get("--gp-float-blur")).toBe("0px");
    expect(target.attrs.get("data-float-blur")).toBe("off");
    expect(target.props.get("--mac-field-gain")).toBe("0.5");
    expect(target.attrs.get("data-density")).toBe("compact");
    expect(applyMock.installAppearance).not.toHaveBeenCalled();
    expect(motionMock.installWallpaperMotion).not.toHaveBeenCalled();

    // Non-native material clears blur/gain attributes.
    platform.set({ native_material: false, os: "linux" });
    expect(target.props.has("--gp-float-blur")).toBe(false);
    expect(target.attrs.has("data-float-blur")).toBe(false);
    expect(target.props.has("--mac-field-gain")).toBe(false);

    // Enabling a backdrop upgrades to both full appearance and wallpaper motion.
    prefs.update((p) => ({ ...p, backdrop: "custom" }));
    await vi.waitFor(() => {
      expect(applyMock.installAppearance).toHaveBeenCalledTimes(1);
      expect(motionMock.installWallpaperMotion).toHaveBeenCalledTimes(1);
    });

    stop();
    expect(applyMock.fullStop).toHaveBeenCalledTimes(1);
    expect(motionMock.motionStop).toHaveBeenCalledTimes(1);
  });

  it("returns a no-op disposer when no target document exists", () => {
    const stop = installStartupAppearance({
      prefs: writable(APPEARANCE_DEFAULTS),
      theme: writable("dark"),
      platform: writable({ native_material: false }),
      pulse: writable(null),
      startPulse: () => {},
      target: null,
    });
    expect(() => stop()).not.toThrow();
  });
});
