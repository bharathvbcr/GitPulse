// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

// The installed Expo SDK names the native module versions it was built against.
// A dependency update that moves one of them alone still installs and
// type-checks, and only fails in a native build, which CI does not run.

const root = path.resolve(__dirname, "..");
const readJson = (relative: string): unknown =>
  JSON.parse(readFileSync(path.join(root, relative), "utf8"));

function parts(version: string): [number, number, number] {
  const match = /^(\d+)\.(\d+)\.(\d+)$/.exec(version);
  if (!match) throw new Error(`not a release version: ${version}`);
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

/** The two forms the SDK list uses for these packages: exact, and `~`. */
function satisfies(version: string, range: string): boolean {
  if (!range.startsWith("~")) return version === range;
  const [major, minor, patch] = parts(version);
  const [wantMajor, wantMinor, floor] = parts(range.slice(1));
  return major === wantMajor && minor === wantMinor && patch >= floor;
}

describe("Expo SDK native module matrix", () => {
  const bundled = readJson("node_modules/expo/bundledNativeModules.json") as Record<string, string>;
  const { dependencies } = readJson("package.json") as { dependencies: Record<string, string> };
  const listed = Object.keys(dependencies).filter((name) => Object.hasOwn(bundled, name));

  it("covers the native runtime the app is built from", () => {
    expect(listed).toEqual(
      expect.arrayContaining([
        "expo-router",
        "react",
        "react-native",
        "react-native-screens",
        "react-native-webview",
      ]),
    );
  });

  it.each(listed)("installs %s at a version the SDK supports", (name) => {
    const { version } = readJson(`node_modules/${name}/package.json`) as { version: string };
    const range = bundled[name];
    expect(satisfies(version, range), `${name} ${version} is outside ${range}`).toBe(true);
  });
});
