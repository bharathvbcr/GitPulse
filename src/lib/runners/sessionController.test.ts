import { describe, expect, it, vi } from "vitest";
import {
  createRunnerReconnectController,
  openRunnerTerminalTab,
  startRunnerInteractiveSignIn,
  type OpenRunnerTerminalTabDeps,
} from "./sessionController";
import type { TerminalSpawned } from "../terminal/runResult";

const SAMPLE_TERMINAL = {
  id: "pty-runner-1",
  shell: "/usr/bin/env",
  cwd: "/repo",
} as TerminalSpawned;

describe("RunnerReconnectController 4-state machine", () => {
  it("handles standard disconnect -> pty_exited -> connected -> reattaching -> attached flow", () => {
    const ctrl = createRunnerReconnectController();
    expect(ctrl.state).toBe("attached");

    let res = ctrl.dispatch({ type: "machine_state", state: "connected" });
    expect(res.snapshot.state).toBe("attached");
    expect(res.shouldRestart).toBe(false);

    res = ctrl.dispatch({ type: "machine_state", state: "unreachable" });
    expect(res.snapshot.state).toBe("disconnected_waiting_exit");
    expect(res.shouldRestart).toBe(false);

    res = ctrl.dispatch({ type: "pty_exited" });
    expect(res.snapshot.state).toBe("awaiting_machine");
    expect(res.shouldRestart).toBe(false);

    res = ctrl.dispatch({ type: "machine_state", state: "connecting" });
    expect(res.snapshot.state).toBe("awaiting_machine");
    expect(res.shouldRestart).toBe(false);

    res = ctrl.dispatch({ type: "machine_state", state: "connected" });
    expect(res.snapshot.state).toBe("reattaching");
    expect(res.shouldRestart).toBe(true);

    res = ctrl.dispatch({ type: "reattach_succeeded" });
    expect(res.snapshot.state).toBe("attached");
    expect(res.shouldRestart).toBe(false);
  });

  it("never drops restart() when connected arrives BEFORE pty_exited (out-of-order race)", () => {
    const ctrl = createRunnerReconnectController();

    // Machine drops briefly.
    let res = ctrl.dispatch({ type: "machine_state", state: "unreachable" });
    expect(res.snapshot.state).toBe("disconnected_waiting_exit");
    expect(res.shouldRestart).toBe(false);

    // Supervisor reconnects BEFORE the dying SSH PTY emits exited.
    res = ctrl.dispatch({ type: "machine_state", state: "connected" });
    expect(res.snapshot.state).toBe("disconnected_waiting_exit");
    expect(res.snapshot.machineReconnected).toBe(true);
    expect(res.shouldRestart).toBe(false);

    // Now the stale SSH PTY emits exited -> must immediately trigger restart().
    res = ctrl.dispatch({ type: "pty_exited" });
    expect(res.snapshot.state).toBe("reattaching");
    expect(res.shouldRestart).toBe(true);

    res = ctrl.dispatch({ type: "reattach_succeeded" });
    expect(res.snapshot.state).toBe("attached");
  });

  it("does not auto-restart on a clean user exit while machine remains connected", () => {
    const ctrl = createRunnerReconnectController();
    ctrl.dispatch({ type: "machine_state", state: "connected" });

    const res = ctrl.dispatch({ type: "pty_exited" });
    expect(res.snapshot.state).toBe("attached");
    expect(res.shouldRestart).toBe(false);
  });

  it("recovers cleanly from needs_login after interactive sign-in completes", () => {
    const ctrl = createRunnerReconnectController();
    ctrl.dispatch({ type: "machine_state", state: "needs_login" });
    expect(ctrl.state).toBe("disconnected_waiting_exit");

    ctrl.dispatch({ type: "pty_exited" });
    expect(ctrl.state).toBe("awaiting_machine");

    ctrl.dispatch({ type: "machine_state", state: "connecting" });
    expect(ctrl.state).toBe("awaiting_machine");

    const res = ctrl.dispatch({ type: "machine_state", state: "connected" });
    expect(res.snapshot.state).toBe("reattaching");
    expect(res.shouldRestart).toBe(true);
  });

  it("returns to awaiting_machine if reattach fails while machine dropped again", () => {
    const ctrl = createRunnerReconnectController();
    ctrl.dispatch({ type: "machine_state", state: "unreachable" });
    ctrl.dispatch({ type: "pty_exited" });
    expect(ctrl.dispatch({ type: "machine_state", state: "connected" }).shouldRestart).toBe(true);

    ctrl.dispatch({ type: "machine_state", state: "unreachable" });
    const failed = ctrl.dispatch({ type: "reattach_failed" });
    expect(failed.snapshot.state).toBe("awaiting_machine");

    const recovered = ctrl.dispatch({ type: "machine_state", state: "connected" });
    expect(recovered.snapshot.state).toBe("reattaching");
    expect(recovered.shouldRestart).toBe(true);
  });
});

describe("openRunnerTerminalTab", () => {
  it("marks the PTY, switches repo/surface/dock, and calls requestAttach", async () => {
    const calls: string[] = [];
    const deps: OpenRunnerTerminalTabDeps = {
      getCurrentRepoPath: () => "/other-repo",
      openRepo: vi.fn(async (path) => {
        calls.push(`openRepo:${path}`);
      }),
      setRepositorySurface: vi.fn(() => {
        calls.push("surface");
      }),
      openTerminalDock: vi.fn(() => {
        calls.push("dock");
      }),
      requestAttach: vi.fn(async (repoPath, opts) => {
        calls.push(`attach:${repoPath}:${opts.terminal.id}:${opts.launcher}:${opts.title ?? ""}`);
      }),
      markPty: vi.fn((ptyId, label, sid) => {
        calls.push(`mark:${ptyId}:${label}:${sid ?? ""}`);
      }),
    };

    await openRunnerTerminalTab(
      {
        repoPath: "/repo",
        terminal: SAMPLE_TERMINAL,
        launcher: "claude",
        runnerLabel: "gpu-box",
        runnerSessionId: "sess-123",
        title: "claude · gpu-box",
      },
      deps,
    );

    expect(calls).toEqual([
      "mark:pty-runner-1:gpu-box:sess-123",
      "openRepo:/repo",
      "surface",
      "dock",
      "attach:/repo:pty-runner-1:claude:claude · gpu-box",
    ]);
  });
});

describe("startRunnerInteractiveSignIn", () => {
  it("binds OutputChannel, invokes cmd_runner_interactive_signin, and opens a visible tab", async () => {
    const channel = { id: "chan-signin" };
    const bind = vi.fn();
    const release = vi.fn();
    const invokeCommand = vi.fn(async () => SAMPLE_TERMINAL);
    const openTab = vi.fn(async () => {});

    const spawned = await startRunnerInteractiveSignIn({
      runnerId: "runner-7",
      runnerLabel: "gpu-box",
      repoPath: "/repo",
      bus: { openOutput: () => ({ channel: channel as never, bind, release }) },
      invokeCommand: invokeCommand as never,
      openTab,
    });

    expect(spawned).toEqual(SAMPLE_TERMINAL);
    expect(invokeCommand).toHaveBeenCalledWith("cmd_runner_interactive_signin", {
      runnerId: "runner-7",
      repoPath: "/repo",
      rows: 32,
      cols: 120,
      onOutput: channel,
    });
    expect(bind).toHaveBeenCalledWith("pty-runner-1");
    expect(release).not.toHaveBeenCalled();
    expect(openTab).toHaveBeenCalledWith({
      repoPath: "/repo",
      terminal: SAMPLE_TERMINAL,
      launcher: "shell",
      runnerLabel: "gpu-box",
      title: "Sign in · gpu-box",
    });
  });

  it("releases the OutputChannel if cmd_runner_interactive_signin fails", async () => {
    const bind = vi.fn();
    const release = vi.fn();
    const invokeCommand = vi.fn(async () => {
      throw new Error("ssh config refused");
    });

    await expect(
      startRunnerInteractiveSignIn({
        runnerId: "runner-7",
        runnerLabel: "gpu-box",
        bus: { openOutput: () => ({ channel: {} as never, bind, release }) },
        invokeCommand: invokeCommand as never,
        openTab: vi.fn(),
      }),
    ).rejects.toThrow("ssh config refused");

    expect(bind).not.toHaveBeenCalled();
    expect(release).toHaveBeenCalledTimes(1);
  });
});
