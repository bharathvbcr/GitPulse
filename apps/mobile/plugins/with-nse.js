// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// CommonJS entry shim for Expo CLI / @expo/config-plugins resolution.
// Delegates directly to the TypeScript source of truth (`./with-nse.ts`).
// The tests run on Bun, which loads TypeScript itself; Expo's loader goes through
// TypeScript 7's sync API, which only works on Node, where the Expo CLI runs.
const path = require("node:path");

const source = path.join(__dirname, "with-nse.ts");
module.exports = process.versions.bun ? require(source) : require("@expo/require-utils").loadModuleSync(source);
