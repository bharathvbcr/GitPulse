import { describe, expect, it, vi } from "vitest";
import { startCoveragePtyAction } from "./coveragePty";
import { createPtyBus, type OutputMessage, type TerminalExitEvent } from "./ptyBus";
import { formatRunDetail, formatRunSummary, type TerminalRunResult } from "./runResult";
import { planCoverageRecovery } from "../coverage/recovery";
import { claimedAttach, createTerminalLaunchRequests } from "./launchRequests";

function makeTestBus() {
  const listeners = new Map<string, (event: { payload: unknown }) => void>();
  let latestOnMessage: ((msg: OutputMessage) => void) | null = null;
  const bus = createPtyBus(
    async (event, handler) => {
      listeners.set(event, handler as (event: { payload: unknown }) => void);
      return () => {
        listeners.delete(event);
      };
    },
    (onmessage) => {
      latestOnMessage = onmessage;
      return { onmessage };
    },
  );
  return {
    bus,
    emitOutput(bytes: Uint8Array) {
      latestOnMessage?.(bytes);
    },
    emitEnd() {
      latestOnMessage?.("end");
    },
    emitExit(payload: TerminalExitEvent) {
      listeners.get("terminal-exit")?.({ payload });
    },
  };
}

describe("startCoveragePtyAction", () => {
  it("streams live ANSI chunks, repays ack credits, and bridges exit to harnessStore", async () => {
    const { bus, emitOutput, emitEnd, emitExit } = makeTestBus();
    const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
    const recorded: Array<Record<string, unknown>> = [];
    const receivedChunks: Uint8Array[] = [];

    const finalResult: TerminalRunResult = {
      command: "cargo llvm-cov --lcov --output-path lcov.info",
      gated: true,
      policy: { decision: "allow", risk: "low", reason: "allowlisted", mode: "enforce", fallback: false },
      timed_out: false,
      exit_code: 0,
      stdout_tail: "\u001b[32mtest result: ok.\u001b[0m\r\n",
      stderr_tail: "",
      truncated: false,
      truncation_reason: null,
      duration_ms: 1200,
    };

    const invokeFn = vi.fn(async (cmd: string, args: Record<string, unknown> = {}) => {
      calls.push({ cmd, args });
      if (cmd === "cmd_coverage_pty_start") {
        return {
          id: "term-1-1",
          run_id: "cov-1-1",
          shell: "cargo",
          cwd: "/repo",
          command: finalResult.command,
          gated: true,
          policy: finalResult.policy,
        };
      }
      if (cmd === "cmd_coverage_pty_finish") {
        return finalResult;
      }
      return undefined;
    }) as unknown as typeof import("../ipc/invoke").invoke;

    const handle = await startCoveragePtyAction(
      {
        repoPath: "/repo",
        argv: ["cargo", "llvm-cov", "--lcov", "--output-path", "lcov.info"],
        actionKind: "coverage_generator",
        journalKind: "coverage-script",
        label: "cargo llvm-cov",
        onOutput: (bytes) => receivedChunks.push(bytes),
      },
      {
        bus,
        invokeFn,
        recordAction: (entry) => recorded.push(entry as unknown as Record<string, unknown>),
      },
    );

    const chunk = new TextEncoder().encode("\u001b[32mCompiling...\u001b[0m\r\n");
    emitOutput(chunk);
    emitEnd();
    emitExit({
      id: "term-1-1",
      exit_code: 0,
      signal: "",
      error: null,
      reaped: true,
      ended_by_gitpulse: false,
    });

    const res = await handle.result;
    expect(res).toEqual(finalResult);
    expect(receivedChunks).toHaveLength(1);
    expect(new TextDecoder().decode(receivedChunks[0])).toContain("Compiling...");
    expect(calls.some((c) => c.cmd === "cmd_terminal_ack" && c.args.bytes === chunk.byteLength)).toBe(true);
    expect(recorded).toHaveLength(1);
    expect(recorded[0]).toMatchObject({
      repoPath: "/repo",
      kind: "coverage-script",
      label: "cargo llvm-cov",
      ok: true,
    });
  });

  it("stops the PTY session, preserves tail, and records action once even if exit arrives later", async () => {
    const { bus, emitEnd, emitExit } = makeTestBus();
    const recorded: Array<Record<string, unknown>> = [];
    const stoppedResult: TerminalRunResult = {
      command: "pytest --cov=.",
      gated: true,
      policy: null,
      timed_out: false,
      exit_code: null,
      stdout_tail: "collecting ... hung on fixture\n",
      stderr_tail: "",
      truncated: false,
      truncation_reason: null,
      duration_ms: 4200,
    };

    const invokeFn = vi.fn(async (cmd: string) => {
      if (cmd === "cmd_coverage_pty_start") {
        return {
          id: "term-1-2",
          run_id: "cov-1-2",
          shell: "pytest",
          cwd: "/repo",
          command: "pytest --cov=.",
          gated: true,
          policy: null,
        };
      }
      if (cmd === "cmd_coverage_pty_stop") {
        return stoppedResult;
      }
      return stoppedResult;
    }) as unknown as typeof import("../ipc/invoke").invoke;

    const handle = await startCoveragePtyAction(
      {
        repoPath: "/repo",
        argv: ["pytest", "--cov=."],
        actionKind: "coverage_generator",
        journalKind: "coverage-script",
        label: "pytest --cov=.",
      },
      {
        bus,
        invokeFn,
        recordAction: (entry) => recorded.push(entry as unknown as Record<string, unknown>),
      },
    );

    const stopped = await handle.stop();
    expect(stopped.stdout_tail).toContain("hung on fixture");

    emitEnd();
    emitExit({
      id: "term-1-2",
      exit_code: null,
      signal: "SIGTERM",
      error: null,
      reaped: true,
      ended_by_gitpulse: true,
    });

    expect(await handle.result).toEqual(stoppedResult);
    expect(recorded).toHaveLength(1);
    expect(recorded[0].ok).toBe(false);
  });

  it("hands off live session to dock Console without killing it", async () => {
    const { bus } = makeTestBus();
    const calls: string[] = [];
    const consoleOpens: Array<{ repoPath: string; sessionId: string; name: string }> = [];

    const invokeFn = vi.fn(async (cmd: string) => {
      calls.push(cmd);
      if (cmd === "cmd_coverage_pty_start") {
        return {
          id: "term-1-3",
          run_id: "cov-1-3",
          shell: "vitest",
          cwd: "/repo",
          command: "npx --no-install vitest run --coverage",
          gated: true,
          policy: null,
        };
      }
      return true;
    }) as unknown as typeof import("../ipc/invoke").invoke;

    const handle = await startCoveragePtyAction(
      {
        repoPath: "/repo",
        argv: ["npx", "--no-install", "vitest", "run", "--coverage"],
        actionKind: "coverage_generator",
        journalKind: "coverage-script",
        label: "vitest",
      },
      {
        bus,
        invokeFn,
        recordAction: () => {},
        openConsoleTab: async (repoPath, sessionId, name) => {
          consoleOpens.push({ repoPath, sessionId, name });
        },
      },
    );

    expect(handle.handedOff).toBe(false);
    await handle.handoffToConsole();
    expect(handle.handedOff).toBe(true);
    expect(calls).toContain("cmd_terminal_detach");
    expect(calls).not.toContain("cmd_coverage_pty_stop");
    expect(consoleOpens).toEqual([
      { repoPath: "/repo", sessionId: "term-1-3", name: "Coverage: vitest" },
    ]);
  });
});

describe("PTY stream merging and ANSI classification", () => {
  it("classifies ANSI-colored merged PTY output for planCoverageRecovery and formatRunDetail", () => {
    const res: TerminalRunResult = {
      command: "go test ./... -coverprofile=coverage.out",
      gated: true,
      policy: null,
      timed_out: false,
      exit_code: 1,
      stdout_tail:
        "\u001b[31mgo: directory prefix . does not contain main module or its selected dependencies\u001b[0m\r\n",
      stderr_tail: "",
      truncated: false,
      truncation_reason: null,
      duration_ms: 210,
    };
    const detail = formatRunDetail(res);
    expect(detail).toBe(
      "go: directory prefix . does not contain main module or its selected dependencies",
    );
    expect(formatRunSummary(res)).toContain("does not contain main module");
    const plan = planCoverageRecovery(["go", "test", "./...", "-coverprofile=coverage.out"], detail, {
      repoPath: "/repo",
      goModules: ["backend/go_orchestrator"],
    });
    expect(plan).not.toBeNull();
    expect(plan?.steps[0].argv).toEqual([
      "go",
      "-C",
      "backend/go_orchestrator",
      "test",
      "./...",
      "-coverprofile=coverage.out",
    ]);
  });

  it("preserves partial ANSI output on timeout in formatRunDetail", () => {
    const res: TerminalRunResult = {
      command: "cargo llvm-cov",
      gated: true,
      policy: null,
      timed_out: true,
      exit_code: null,
      stdout_tail: "\u001b[32mCompiling\u001b[0m crate-a\r\nrunning 12 tests\r\n",
      stderr_tail: "",
      truncated: true,
      truncation_reason: "Output exceeded the bounded PTY tail cap.",
      duration_ms: 900_000,
    };
    const detail = formatRunDetail(res);
    expect(detail).toContain("Timed out after 15m0s and was killed.");
    expect(detail).toContain("Compiling crate-a");
    expect(detail).toContain("(output clipped)");
  });

  it("claims requestAttach payloads cleanly for dock Console handoff", async () => {
    const requests = createTerminalLaunchRequests();
    const pending = requests.requestAttach("/repo", "term-42-1", { name: "Coverage: pytest" });
    const claimed = requests.take("/repo");
    expect(claimed).not.toBeNull();
    expect(claimedAttach(claimed!)).toEqual({
      sessionId: "term-42-1",
      name: "Coverage: pytest",
    });
    claimed!.complete();
    await pending;
  });
});
