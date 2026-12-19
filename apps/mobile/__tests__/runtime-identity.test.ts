// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { buildMobileAppConfig } from "../app.config";

// app.config.ts uses runtimeVersion.policy "appVersion", so the OTA runtime of a build is
// its `version`. An update is offered only to binaries with the same runtime, and an
// Expo SDK upgrade changes the native code, so an SDK 58 bundle must never match an
// SDK 55 binary. This table pins one distinct runtime per Expo SDK major that has
// shipped; moving package.json to a new SDK major fails here until a new, different
// runtime is recorded, instead of silently reusing the previous SDK's.
// https://docs.expo.dev/eas-update/runtime-versions/
const RUNTIME_BY_EXPO_SDK_MAJOR: Readonly<Record<number, string>> = {
  55: "0.1.0",
  58: "0.2.0",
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

  it("derives the runtime from the app version, and that version is the SDK's runtime", () => {
    expect(config.runtimeVersion).toEqual({ policy: "appVersion" });
    expect(config.version).toBe(RUNTIME_BY_EXPO_SDK_MAJOR[sdkMajor]);
  });

  it("keeps package.json and the notification extension on the same version", () => {
    expect(readJson<{ version: string }>("package.json").version).toBe(config.version);
    const plist = readFileSync(path.join(mobileRoot, "plugins/templates/ios/Info.plist"), "utf8");
    expect(/<key>CFBundleShortVersionString<\/key>\s*<string>([^<]*)<\/string>/.exec(plist)?.[1]).toBe(
      config.version,
    );
  });
});
