import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { WAYLODE_OTA_RUNTIME_VERSION, buildMobileAppConfig } from "../app.config";

// app.config.ts sets `runtimeVersion` to an explicit SDK-keyed string instead of
// `{ policy: "appVersion" }`. An OTA update is offered only to binaries with the exact
// same runtime, and an Expo SDK upgrade changes native code, so an SDK 58 bundle must
// never match an SDK 55 binary even as `package.json` and `app.config.ts` `version`
// follow desktop lockstep releases (including `-beta.N` suffixes).
// Moving package.json to a new SDK major fails here until a new, distinct runtime is
// recorded in this table and WAYLODE_OTA_RUNTIME_VERSION is updated.
// https://docs.expo.dev/eas-update/runtime-versions/
const RUNTIME_BY_EXPO_SDK_MAJOR: Readonly<Record<number, string>> = {
  55: "0.1.0",
  58: "expo-sdk-58",
};

const mobileRoot = path.resolve(__dirname, "..");
const readJson = <T>(rel: string): T =>
  JSON.parse(readFileSync(path.join(mobileRoot, rel), "utf8")) as T;

function expoSdkMajor(): number {
  const pkg = readJson<{ dependencies: Record<string, string> }>("package.json");
  const match = /(\d+)\./.exec(pkg.dependencies.expo ?? "");
  if (!match) throw new Error(`cannot read an Expo SDK major from "${pkg.dependencies.expo}"`);
  return Number(match[1]);
}

function numericShortVersion(version: string): string {
  const match = /^(\d+\.\d+\.\d+)(?:-beta\.[1-9]\d*)?$/.exec(version);
  if (!match) throw new Error(`unexpected mobile release version "${version}"`);
  return match[1];
}

describe("OTA runtime identity tracks the Expo SDK", () => {
  const config = buildMobileAppConfig();
  const sdkMajor = expoSdkMajor();

  it("records a runtime for the installed Expo SDK major", () => {
    expect(
      RUNTIME_BY_EXPO_SDK_MAJOR[sdkMajor],
      `add Expo SDK ${sdkMajor} to RUNTIME_BY_EXPO_SDK_MAJOR with a runtime no earlier SDK used`,
    ).toBeTypeOf("string");
  });

  it("never reuses one runtime for two SDK majors", () => {
    const runtimes = Object.values(RUNTIME_BY_EXPO_SDK_MAJOR);
    expect(new Set(runtimes).size).toBe(runtimes.length);
  });

  it("uses an explicit SDK-keyed runtimeVersion decoupled from app version", () => {
    expect(typeof config.runtimeVersion).toBe("string");
    expect(config.runtimeVersion).toBe(WAYLODE_OTA_RUNTIME_VERSION);
    expect(config.runtimeVersion).toBe(RUNTIME_BY_EXPO_SDK_MAJOR[sdkMajor]);
    expect(config.runtimeVersion).not.toBe(RUNTIME_BY_EXPO_SDK_MAJOR[55]);
  });

  it("keeps package.json in lockstep with app.config.ts and iOS Info.plist strictly numeric", () => {
    const pkgVersion = readJson<{ version: string }>("package.json").version;
    expect(pkgVersion).toBe(config.version);
    const plist = readFileSync(path.join(mobileRoot, "plugins/templates/ios/Info.plist"), "utf8");
    const shortVersion = /<key>CFBundleShortVersionString<\/key>\s*<string>([^<]*)<\/string>/.exec(plist)?.[1];
    expect(shortVersion).toMatch(/^\d+\.\d+\.\d+$/);
    expect(shortVersion).toBe(numericShortVersion(config.version ?? ""));
  });
});
