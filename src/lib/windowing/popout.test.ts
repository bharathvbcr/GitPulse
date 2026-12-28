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

import {
  buildPopoutUrl,
  openPopoutOrReport,
  openPopoutWindow,
  parsePopoutQuery,
  popoutWindowTitle,
} from "./popout";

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

  const fileSelection = (filePath: string) => ({
    kind: "file" as const,
    filePath,
    commitId: null,
    parentIndex: null,
    compareBase: null,
    staged: false,
  });

  it("labels a diff by what it shows, so asking again after a reload finds its window", async () => {
    const label = async (module: typeof import("./popout"), repo: string, file: string) =>
      (await module.openPopoutWindow("diff", repo, { tauri: true, selection: fileSelection(file) })).label;
    const first = await label(await import("./popout"), "/work/App", "a.ts");
    vi.resetModules();
    const reloaded = await import("./popout");
    expect(await label(reloaded, "/work/App", "a.ts")).toBe(first);
    expect(first).toMatch(/^waylode-popout-diff-[0-9a-f]{16}$/);
    // Another file, and a repository that differs only by case, have their own windows.
    expect(await label(reloaded, "/work/App", "b.ts")).not.toBe(first);
    expect(await label(reloaded, "/work/app", "a.ts")).not.toBe(first);
  });

  it("never gives a terminal a label an earlier page used", async () => {
    vi.useFakeTimers();
    try {
      const labels = new Set<string>();
      for (let load = 0; load < 2; load += 1) {
        vi.resetModules();
        const page = await import("./popout");
        for (let i = 0; i < 2; i += 1) {
          const { label } = await page.openPopoutWindow("terminal", "/work/app", { tauri: true });
          expect(label).toMatch(/^waylode-popout-terminal-[0-9a-z-]+$/);
          labels.add(label);
        }
        vi.advanceTimersByTime(1);
      }
      expect(labels.size).toBe(4);
    } finally {
      vi.useRealTimers();
    }
  });

  it.each(["diff", "terminal"] as const)("asks once for a %s double-clicked, and again after it settled", async (kind) => {
    const deps = { tauri: true, selection: fileSelection("a.ts") };
    const results = await Promise.all([openPopoutWindow(kind, "/r", deps), openPopoutWindow(kind, "/r", deps)]);
    expect(results.map((result) => result.opened)).toEqual([true, true]);
    expect(backend.calls).toHaveLength(1);
    await openPopoutWindow(kind, "/r", deps);
    expect(backend.calls).toHaveLength(2);
  });

  it("opens two different windows asked for at once", async () => {
    await Promise.all([
      openPopoutWindow("diff", "/r", { tauri: true, selection: fileSelection("a.ts") }),
      openPopoutWindow("diff", "/r", { tauri: true, selection: fileSelection("b.ts") }),
      openPopoutWindow("terminal", "/r", { tauri: true }),
      openPopoutWindow("terminal", "/other", { tauri: true }),
    ]);
    expect(new Set(backend.calls.map((call) => call.args.label)).size).toBe(4);
  });

  it("reports a double click that failed once", async () => {
    const report = vi.fn();
    backend.failure = "denied by capability";
    const click = () => openPopoutOrReport("terminal", "/r", report, { tauri: true });
    await Promise.all([click(), click()]);
    expect(report).toHaveBeenCalledTimes(1);
  });

  it("says why a window did not open, and nothing when it did", async () => {
    const report = vi.fn();
    await openPopoutOrReport("diff", "/r", report, { tauri: true });
    expect(report).not.toHaveBeenCalled();
    backend.failure = "denied by capability";
    await openPopoutOrReport("diff", "/r", report, { tauri: true });
    expect(report).toHaveBeenLastCalledWith("Couldn't open the detached diff window: denied by capability");
    backend.failure = "";
    await openPopoutOrReport("terminal", "/r", report, { tauri: true });
    expect(report).toHaveBeenLastCalledWith("Couldn't open the detached terminal window.");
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
      "allow-cmd-auto-verify-save",
      "allow-cmd-grant-trusted-folder",
      "allow-cmd-runner-approval-grant",
      "allow-cmd-terminal-grant-to-parent",
      "allow-cmd-updater-apply",
      "allow-cmd-workspace-import-apply",
    ]) {
      expect(granted.has(permission), permission).toBe(false);
    }
  });
});
