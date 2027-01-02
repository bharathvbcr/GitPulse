// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * One answer to "is this tab's foreground a local agent" (spec 004 [T-04],
 * [T-41]). The backend names the foreground agent with its process
 * classifier (`AgentKind::name` in `sysload/procscan.rs`, sent as
 * `TerminalContext.agent`); the frontend decides with `isLocalLauncher`
 * over `LOCAL_OSC52_LAUNCHERS`. A kind the backend adds that the set lacks
 * would make that agent's clipboard writes ask, while the Rust notice for the
 * same tab names it.
 */
const read = (rel: string) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), "utf8");

function agentKindNames(): string[] {
  const source = read("../src-tauri/src/sysload/procscan.rs");
  const start = source.indexOf("pub fn name(self) -> &'static str {");
  expect(start, "AgentKind::name not found in procscan.rs").toBeGreaterThan(0);
  const body = source.slice(start, source.indexOf("\n    }\n", start));
  return [...body.matchAll(/Self::\w+ => "([a-z]+)"/g)].map((m) => m[1]);
}

function localLauncherSet(): string[] {
  const source = read("../src/lib/terminal/copyActions.ts");
  const match = source.match(/const LOCAL_OSC52_LAUNCHERS: ReadonlySet<string> = new Set\(\[([\s\S]*?)\]\);/);
  expect(match, "LOCAL_OSC52_LAUNCHERS not found in copyActions.ts").not.toBeNull();
  return [...match![1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

describe("local launcher contract", () => {
  it("reads both lists", () => {
    expect(agentKindNames().length).toBeGreaterThanOrEqual(5);
    expect(localLauncherSet().length).toBeGreaterThanOrEqual(5);
  });

  it("counts every agent kind the backend reports as a local launcher", () => {
    const set = new Set(localLauncherSet());
    expect(agentKindNames().filter((name) => !set.has(name))).toEqual([]);
  });

  it("counts nothing the backend's classifier does not know (agy is the antigravity CLI's own name)", () => {
    const kinds = new Set([...agentKindNames(), "agy"]);
    expect(localLauncherSet().filter((name) => !kinds.has(name))).toEqual([]);
  });

  it("says 'not a local agent' on neither side", () => {
    for (const file of [
      "../src-tauri/src/terminal/mod.rs",
      "../src/lib/terminal/dockAgents.ts",
      "../src/lib/components/TerminalSession.svelte",
    ]) {
      expect(read(file), file).not.toMatch(/\(not a local agent\)|is not a local agent wants/);
    }
    expect(read("../src-tauri/src/terminal/mod.rs")).toContain(
      'pub(crate) const UNVERIFIED_SENDER_LABEL: &str = "Terminal";',
    );
  });
});
