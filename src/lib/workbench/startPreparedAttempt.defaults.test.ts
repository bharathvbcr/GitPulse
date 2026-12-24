// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The dependencies an app launch actually uses, not the ones a test hands in. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../stores/repoStore", () => ({
  repoStore: {
    subscribe: (fn: (value: unknown) => void) => { fn({ currentPath: "/work", openTabs: [] }); return () => {}; },
    openRepo: vi.fn(async () => true),
    openRefusal: () => null,
    familyOf: async () => null,
    setTerminalOpen: vi.fn(),
    activateTab: vi.fn(),
  },
}));
vi.mock("../stores/interfaceStore", () => ({ interfaceStore: { setTaskHandoff: vi.fn(), setGlobalSurface: vi.fn() } }));
vi.mock("../stores/toastStore", () => ({
  toastStore: { info: vi.fn(() => "t"), success: vi.fn(() => "t"), error: vi.fn(() => "t"), dismiss: vi.fn() },
}));
vi.mock("./client", async (importOriginal) => ({
  ...(await importOriginal<typeof import("./client")>()),
  launchManagedRun: vi.fn(),
  findConversation: vi.fn(),
}));
vi.mock("../desktop/nativeShell", () => ({ resolveGitRoot: vi.fn(async (path: string) => path) }));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => ({ path: "/work/a", git_dir: "/g", common_dir: "/g", identity: "i", scope: "repository", worktrees: 1 })),
}));

const { startPreparedAttempt, stopWatchingAttempt, watchedAttempts } = await import("./taskTerminal");
const { interfaceStore } = await import("../stores/interfaceStore");
const { toastStore } = await import("../stores/toastStore");
const { launchManagedRun } = await import("./client");
type Run = import("./client").TaskRun;

const run = (id: string, fields: Partial<Run> = {}): Run => ({
  id, revision: 1, updated_at: 1, kind: "external_terminal", task_id: "t", source_revision: 3, task_title: "Fix",
  repository_id: "r", provider: "claude", permission_mode: "ask", state: "prepared", cwd: "/work/a", created_at: 1,
  expires_at: Math.floor(Date.now() / 1000) + 300, session_id: null, exit_code: null, reason: "", outcome_uncertain: false, ...fields,
});

beforeEach(() => { vi.useFakeTimers(); vi.clearAllMocks(); });
afterEach(() => {
  for (const id of watchedAttempts()) stopWatchingAttempt(id);
  vi.useRealTimers();
});

describe("startPreparedAttempt with the app's own dependencies", () => {
  it("remembers the settings, launches the managed run and reports it", async () => {
    const running = run("m", { kind: "managed", state: "running" });
    vi.mocked(launchManagedRun).mockResolvedValueOnce(running);
    const settings = { permission: "ask", keepWarm: false } as never;
    await expect(startPreparedAttempt(run("m", { kind: "managed" }), { remember: settings })).resolves.toEqual({ ok: true, run: running });
    expect(interfaceStore.setTaskHandoff).toHaveBeenCalledWith(settings);
    expect(launchManagedRun).toHaveBeenCalledWith("m", undefined);
    expect(toastStore.success).toHaveBeenCalledWith(expect.stringContaining("started"));
  });

  it("gives up on a managed launch the host never answers", async () => {
    vi.mocked(launchManagedRun).mockReturnValueOnce(new Promise<never>(() => {}));
    const result = startPreparedAttempt(run("slow", { kind: "managed" }));
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    await expect(result).resolves.toMatchObject({ ok: false });
    expect(toastStore.error).toHaveBeenCalledWith(expect.stringContaining("retries this same run"));
  });

  it("opens the checkout for a terminal run and stops following it at the preparation's expiry", async () => {
    await expect(startPreparedAttempt(run("x"))).resolves.toMatchObject({ ok: true });
    expect(watchedAttempts()).toEqual(["x"]);
    const action = vi.mocked(toastStore.info).mock.calls[0]?.[1];
    expect(action?.label).toBe("Show terminal");
    await action?.onClick();
    expect(toastStore.error).not.toHaveBeenCalled();
    // Inside the preparation's life it is still followed.
    await vi.advanceTimersByTimeAsync(290_000);
    expect(watchedAttempts()).toEqual(["x"]);
    await vi.advanceTimersByTimeAsync(20_000);
    expect(watchedAttempts()).toEqual([]);
    expect(toastStore.error).toHaveBeenCalledWith(expect.stringContaining("expired before its terminal could start"), undefined);
    expect(toastStore.dismiss).toHaveBeenCalledWith("t");
  });
});
