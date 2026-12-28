// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { COMMAND_BAR_HISTORY, commandBarHold, isPlainShell, rememberCommand } from "./commandBar";
import { SESSION_TYPES } from "./tabs";

const shell = { launcher: "shell", customLauncher: false, attached: false, program: "/bin/zsh" } as const;

describe("isPlainShell", () => {
  it("is true for a shell and false for every agent launcher", () => {
    expect(isPlainShell(shell)).toBe(true);
    const agents = SESSION_TYPES.flatMap(({ kind }) => (kind === "shell" || kind === "browser" ? [] : [kind]));
    expect(agents.length).toBeGreaterThan(0);
    for (const launcher of agents) expect(isPlainShell({ ...shell, launcher }), launcher).toBe(false);
  });

  it("is false for a saved launcher, also one taken over from Sessions", () => {
    expect(isPlainShell({ ...shell, customLauncher: true })).toBe(false);
    expect(isPlainShell({ ...shell, attached: true, program: "/usr/local/bin/some-agent" })).toBe(false);
  });

  it("does not take a session for a shell before the host has named its program", () => {
    expect(isPlainShell({ ...shell, attached: true, program: "" })).toBe(false);
    expect(isPlainShell({ ...shell, attached: true })).toBe(true);
  });
});

describe("commandBarHold", () => {
  it("waits while an agent started inside the shell asks something", () => {
    expect(commandBarHold({ blocking: true, oscBlocked: false })).toContain("An agent in this shell is waiting for an answer");
    expect(commandBarHold({ blocking: false, oscBlocked: true })).not.toBeNull();
    expect(commandBarHold({ blocking: false, oscBlocked: false })).toBeNull();
  });
});

describe("rememberCommand", () => {
  it("keeps commands in order, without blanks or repeats", () => {
    let history: string[] = [];
    for (const line of ["ls", "ls", "", "   ", "git status"]) history = rememberCommand(history, line);
    expect(history).toEqual(["ls", "git status"]);
  });

  it("does not keep a line that starts with a space", () => {
    expect(rememberCommand(["ls"], " export TOKEN=example")).toEqual(["ls"]);
  });

  it("is bounded, dropping the oldest", () => {
    let history: string[] = [];
    for (let i = 0; i <= COMMAND_BAR_HISTORY; i += 1) history = rememberCommand(history, `echo ${i}`);
    expect(history).toHaveLength(COMMAND_BAR_HISTORY);
    expect(history[0]).toBe("echo 1");
  });
});
