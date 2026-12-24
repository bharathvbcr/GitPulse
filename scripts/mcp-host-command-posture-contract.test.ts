// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";

/**
 * An MCP handler runs in the server process, outside any sandbox. A command the
 * caller wrote is run there only under the Native isolation posture. The Rust
 * test drives the tool itself; this holds the same order where no build is
 * needed, and that no second argument of this kind appears without it.
 */
const source = readFileSync(new URL("../src-tauri/src/mcp/mod.rs", import.meta.url), "utf8");
const production = source.slice(0, source.indexOf("#[cfg(test)]\nmod tests"));

describe("a caller-written command run by an MCP handler", () => {
  const arm = production.slice(
    production.indexOf('"waylode_worktree_create" => {'),
    production.indexOf('"waylode_worktree_switch" => {'),
  );

  it("is judged against the isolation posture before anything is created or run", () => {
    const gate = arm.indexOf('authorize_mcp_host_command("waylode_worktree_create.execute_command")?;');
    expect(gate).toBeGreaterThan(-1);
    for (const later of ["ensure_gitpulse_lane_excluded", "capture_command("]) {
      expect(arm.indexOf(later), later).toBeGreaterThan(gate);
    }
  });

  it("is the only command argument any tool declares", () => {
    const declared = [...production.matchAll(/^\s+(\w*command\w*): Option<String> = /gm)].map((m) => m[1]);
    // terminal_spawn, terminal_exec and terminal_send hand theirs to the
    // orchestrator, which holds it to the session's own posture.
    expect(declared.filter((name) => name !== "command")).toEqual(["execute_command"]);
  });
});
