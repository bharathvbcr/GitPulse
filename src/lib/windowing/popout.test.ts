// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const backend = vi.hoisted(() => ({
  calls: [] as Array<{ cmd: string; args: Record<string, unknown> }>,
  failure: null as unknown,
}));

vi.mock("../ipc/invoke", () => ({
  invoke: async (cmd: string, args: Record<string, unknown>) => {
    backend.calls.push({ cmd, args });
    if (backend.failure !== null) throw backend.failure;
  },
}));

import { buildPopoutUrl, openPopoutWindow, parsePopoutQuery, popoutWindowTitle } from "./popout";

describe("popout window through the backend command", () => {
  beforeEach(() => {
    backend.calls.length = 0;
    backend.failure = null;
  });

  it("asks the backend for a sized, titled window on the repository", async () => {
    const result = await openPopoutWindow("diff", "/work/app", { tauri: true, baseHref: "http://localhost:1420/" });
    expect(result.opened).toBe(true);
    expect(result.mode).toBe("tauri");
    expect(result.url).toBe("http://localhost:1420/?popout=diff&repo=%2Fwork%2Fapp");
    expect(backend.calls).toEqual([
      {
        cmd: "cmd_open_popout_window",
        args: {
          label: result.label,
          kind: "diff",
          repoPath: "/work/app",
          title: "Waylode Diff — app",
          width: 1180,
          height: 820,
        },
      },
    ]);
    expect(parsePopoutQuery(new URL(result.url).search)).toEqual({ kind: "diff", repoPath: "/work/app" });

    const terminal = await openPopoutWindow("terminal", null, { tauri: true, baseHref: "http://localhost:1420/" });
    expect(terminal.opened).toBe(true);
    expect(terminal.label).not.toBe(result.label);
    expect(backend.calls[1].args).toMatchObject({ kind: "terminal", repoPath: null, title: "Waylode Terminal", width: 960, height: 620 });
  });

  it("carries the selected diff to the backend, and never to a terminal window", async () => {
    const selection = {
      kind: "compare" as const,
      filePath: "src/a b.ts",
      commitId: "feat",
      parentIndex: null,
      compareBase: "main",
      staged: false,
    };
    const deps = { tauri: true, baseHref: "http://localhost/", selection };
    const diff = await openPopoutWindow("diff", "/work/app", deps);
    expect(backend.calls[0].args.selection).toEqual(selection);
    expect(parsePopoutQuery(new URL(diff.url).search)).toEqual({ kind: "diff", repoPath: "/work/app", selection });

    const terminal = await openPopoutWindow("terminal", "/work/app", deps);
    expect(backend.calls[1].args.selection).toBeUndefined();
    expect(terminal.url).toBe("http://localhost/?popout=terminal&repo=%2Fwork%2Fapp");
  });

  it("reports the window as not opened, with the backend's reason, when creation fails", async () => {
    backend.failure = new Error("a window with that label already exists");
    const failed = await openPopoutWindow("terminal", "/work/app", { tauri: true, baseHref: "http://localhost/" });
    expect(failed).toMatchObject({
      opened: false,
      mode: "tauri",
      reason: "a window with that label already exists",
    });
    backend.failure = "denied by capability";
    const refused = await openPopoutWindow("diff", null, { tauri: true, baseHref: "http://localhost/" });
    expect(refused).toMatchObject({ opened: false, mode: "tauri", reason: "denied by capability" });
  });

  it("names and addresses popouts consistently", () => {
    expect(popoutWindowTitle("diff", "C:\\work\\app\\")).toBe("Waylode Diff — app");
    expect(buildPopoutUrl("terminal", "  ", "http://localhost/?repo=old")).toBe("http://localhost/?popout=terminal");
  });
});

describe("popout window grants", () => {
  const granted = new Set<string>(
    JSON.parse(
      readFileSync(new URL("../../../src-tauri/capabilities/popout.json", import.meta.url), "utf8"),
    ).permissions,
  );

  it("grants the commands the terminal and the feature list call on their own", () => {
    for (const command of [
      "agent-peers",
      "features",
      "terminal-console-context",
      "terminal-local-hostnames",
      "terminal-policy-preview",
      "terminal-publish-split-groups",
      "terminal-set-split-child-grid",
    ]) {
      expect(granted.has(`allow-cmd-${command}`), command).toBe(true);
    }
  });

  it("does not let a popout open windows, change features or grant trust", () => {
    for (const permission of [
      "core:window:allow-create",
      "core:webview:allow-create-webview-window",
      "allow-cmd-open-popout-window",
      "allow-cmd-features-save",
      "allow-cmd-grant-trusted-folder",
      "allow-cmd-runner-approval-grant",
      "allow-cmd-terminal-grant-to-parent",
      "allow-cmd-updater-apply",
    ]) {
      expect(granted.has(permission), permission).toBe(false);
    }
  });
});
