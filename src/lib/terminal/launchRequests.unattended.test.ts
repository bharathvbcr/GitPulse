// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The unattended kickoff listener: what it opens, in what order, and when it gives up. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { listen } from "@tauri-apps/api/event";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import { PERMISSION_MODES } from "./agentDefaults";
import { createTerminalLaunchRequests, installAgentKickoffRequests, installAgentStartNotices, terminalLaunchRequests } from "./launchRequests";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("../stores/repoStore", () => ({ repoStore: { openRepo: vi.fn(), setTerminalOpen: vi.fn() } }));
vi.mock("../stores/toastStore", () => ({ toastStore: { error: vi.fn(), warning: vi.fn() } }));

let emit: (payload: unknown) => void;
const unlisten = vi.fn();
const payload = (over: Record<string, unknown> = {}) => ({ repo: "/repo", provider: "claude", prompt: "fix it", ...over });

beforeEach(() => {
  vi.clearAllMocks();
  vi.mocked(listen).mockImplementation(async (_event, handler) => {
    emit = (value) => (handler as (e: { payload: unknown }) => void)({ payload: value });
    return unlisten;
  });
  vi.mocked(repoStore.openRepo).mockImplementation(async (path, options) => {
    (options as { onReady?: (p: string) => void } | undefined)?.onReady?.(`${path}-canonical`);
    return true;
  });
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("installAgentKickoffRequests", () => {
  it("opens the worktree, shows the terminal and launches in the canonical path, one at a time", async () => {
    const request = vi.spyOn(terminalLaunchRequests, "request").mockResolvedValue(undefined as never);
    await expect(installAgentKickoffRequests()).resolves.toBe(unlisten);
    expect(listen).toHaveBeenCalledWith("gitpulse-agent-kickoff", expect.any(Function));
    emit(payload({ worktree_path: "/wt", branch: "feat", auto_wake: true }));
    emit(payload());
    emit({ repo: "/repo" });
    await settle();
    expect(vi.mocked(repoStore.openRepo).mock.calls.map(([path]) => path)).toEqual(["/wt", "/repo"]);
    expect(repoStore.setTerminalOpen).toHaveBeenCalledWith(true);
    expect(request.mock.calls).toEqual([
      ["/wt-canonical", "claude", "fix it", undefined, { autoWake: true, name: "feat" }],
      ["/repo-canonical", "claude", "fix it", undefined, { autoWake: false }],
    ]);
    expect(toastStore.error).not.toHaveBeenCalled();
  });

  it.each(PERMISSION_MODES)("launches with the permission mode that was asked for: %s", async (mode) => {
    const request = vi.spyOn(terminalLaunchRequests, "request").mockResolvedValue(undefined as never);
    await installAgentKickoffRequests();
    emit(payload({ permission_mode: mode }));
    await settle();
    expect(request.mock.calls).toEqual([
      ["/repo-canonical", "claude", "fix it", undefined, { autoWake: false, permissionMode: mode }],
    ]);
  });

  it("holds the tab to the mode the app decided on, and opens none in a mode it does not know", async () => {
    const request = vi.spyOn(terminalLaunchRequests, "request").mockResolvedValue(undefined as never);
    await installAgentKickoffRequests();
    emit(payload({ permission_mode: "inspect", hold_mode: true }));
    emit(payload({ permission_mode: "sudo", hold_mode: true }));
    await settle();
    expect(request.mock.calls).toEqual([
      ["/repo-canonical", "claude", "fix it", undefined, { autoWake: false, permissionMode: "inspect", holdMode: true }],
    ]);
  });

  it("says so when the checkout cannot be opened and carries on with the next request", async () => {
    const request = vi.spyOn(terminalLaunchRequests, "request").mockResolvedValue(undefined as never);
    vi.mocked(repoStore.openRepo).mockResolvedValueOnce(false);
    await installAgentKickoffRequests();
    emit(payload({ repo: "/gone" }));
    emit(payload());
    await settle();
    expect(toastStore.error).toHaveBeenCalledWith(expect.stringContaining("/gone couldn't be opened"));
    expect(request).toHaveBeenCalledTimes(1);
  });

  it("gives up after waiting ten seconds for a busy terminal", async () => {
    vi.useFakeTimers();
    vi.spyOn(terminalLaunchRequests, "busy", "get").mockReturnValue(true);
    const request = vi.spyOn(terminalLaunchRequests, "request");
    await installAgentKickoffRequests();
    emit(payload());
    await vi.advanceTimersByTimeAsync(9_900);
    expect(toastStore.error).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(200);
    expect(toastStore.error).toHaveBeenCalledWith(expect.stringContaining("did not open"));
    expect(request).not.toHaveBeenCalled();
  });

  it("refuses a request once eight are already waiting", async () => {
    vi.mocked(repoStore.openRepo).mockReturnValue(new Promise<boolean>(() => {}));
    await installAgentKickoffRequests();
    for (let i = 0; i < 9; i++) emit(payload());
    expect(toastStore.error).not.toHaveBeenCalled();
    emit(payload());
    expect(toastStore.error).toHaveBeenCalledWith(expect.stringContaining("8 requests are already waiting"));
  });
});

describe("a kickoff's permission mode", () => {
  it("replaces the person's own default only when the app holds the tab to it", async () => {
    for (const [holdMode, expected] of [[undefined, undefined], [true, "inspect"]] as const) {
      const requests = createTerminalLaunchRequests();
      let mode: unknown = "never asked";
      const stop = requests.subscribe((request) => {
        if (!request) return;
        mode = request.permissionMode;
        request.complete();
      });
      await requests.request("/repo", "claude", "fix it", undefined, { permissionMode: "inspect", holdMode });
      expect(mode).toBe(expected);
      stop();
    }
  });
});

describe("installAgentStartNotices", () => {
  it("names both modes, and says nothing about what it cannot name", async () => {
    await expect(installAgentStartNotices()).resolves.toBe(unlisten);
    expect(listen).toHaveBeenCalledWith("agent-start-beyond-caller", expect.any(Function));
    emit({ caller_mode: "inspect", agent: "claude", mode: "preapproved" });
    expect(toastStore.warning).toHaveBeenCalledWith(
      "An agent in Plan only started Claude in Pre-approved, which can do more.",
    );
    for (const bad of [null, {}, { caller_mode: "x", agent: "claude", mode: "edit" }, { caller_mode: "ask", agent: "rm", mode: "edit" }]) {
      emit(bad);
    }
    expect(toastStore.warning).toHaveBeenCalledTimes(1);
  });
});
