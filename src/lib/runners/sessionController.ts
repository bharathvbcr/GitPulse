/**
 * Shared frontend runner session controller and explicit 4-state auto-reconnect
 * state machine used by both Waylode Primary and Waylode Labs.
 *
 * Consolidates:
 * - `openRunnerTerminalTab`: marks the PTY as a runner window, ensures the
 *   target repository is active, switches to the repository surface, opens the
 *   terminal dock, and hands the pre-bound PTY to `terminalLaunchRequests.requestAttach`.
 * - `startRunnerInteractiveSignIn`: invokes `cmd_runner_interactive_signin`
 *   with a bound `ptyBus` output channel and opens a visible terminal tab so
 *   the user can complete SSH authentication (`BatchMode=no`, `ControlMaster=yes`).
 *   On PTY exit, the Rust `SignInExitObserver` notifies the machine's async
 *   supervisor actor so background reconnects resume immediately.
 * - `stepRunnerReconnect` / `createRunnerReconnectController`: explicit 4-state
 *   machine (`attached`, `disconnected_waiting_exit`, `awaiting_machine`,
 *   `reattaching`) so out-of-order `connected` / `exited` events never drop
 *   `restart()`.
 */

import { invoke } from "@tauri-apps/api/core";
import { get } from "svelte/store";
import type { PtyBus } from "../terminal/ptyBus";
import { ptyBus } from "../terminal/ptyBus.tauri";
import type { TerminalSpawned } from "../terminal/runResult";
import { terminalLaunchRequests } from "../terminal/launchRequests";
import type { LauncherKind } from "../terminal/tabs";
import { repoStore } from "../stores/repoStore";
import { interfaceStore } from "../stores/interfaceStore";
import type { MachineConnectionState } from "./machineStateStore";
import { markRunnerPty } from "./tab";

export type RunnerReconnectState =
  | "attached"
  | "disconnected_waiting_exit"
  | "awaiting_machine"
  | "reattaching";

export interface RunnerReconnectSnapshot {
  state: RunnerReconnectState;
  /**
   * True when the machine already transitioned back to `"connected"` while we
   * were still waiting for the dying SSH PTY to emit `exited`. Ensures an
   * out-of-order `connected` -> `exited` sequence immediately triggers
   * `restart()` once `pty_exited` arrives instead of dropping it.
   */
  machineReconnected: boolean;
  lastMachineState: MachineConnectionState | null;
}

export type RunnerReconnectEvent =
  | { type: "machine_state"; state: MachineConnectionState }
  | { type: "pty_exited" }
  | { type: "reattach_started" }
  | { type: "reattach_succeeded" }
  | { type: "reattach_failed" }
  | { type: "reset" };

export interface RunnerReconnectStepResult {
  snapshot: RunnerReconnectSnapshot;
  shouldRestart: boolean;
}

export const INITIAL_RUNNER_RECONNECT_SNAPSHOT: RunnerReconnectSnapshot = Object.freeze({
  state: "attached",
  machineReconnected: false,
  lastMachineState: null,
});

/**
 * Pure transition function for the 4-state runner terminal auto-reconnect
 * state machine.
 */
export function stepRunnerReconnect(
  current: RunnerReconnectSnapshot,
  event: RunnerReconnectEvent,
): RunnerReconnectStepResult {
  if (event.type === "reset") {
    return {
      snapshot: { ...INITIAL_RUNNER_RECONNECT_SNAPSHOT },
      shouldRestart: false,
    };
  }

  switch (current.state) {
    case "attached": {
      if (event.type === "machine_state") {
        if (event.state !== "connected") {
          return {
            snapshot: {
              state: "disconnected_waiting_exit",
              machineReconnected: false,
              lastMachineState: event.state,
            },
            shouldRestart: false,
          };
        }
        return {
          snapshot: {
            state: "attached",
            machineReconnected: false,
            lastMachineState: "connected",
          },
          shouldRestart: false,
        };
      }
      if (event.type === "pty_exited") {
        // If the machine was already known to be non-connected, wait for it to
        // recover; otherwise treat as a clean user/agent exit and do not loop.
        if (current.lastMachineState !== null && current.lastMachineState !== "connected") {
          return {
            snapshot: {
              state: "awaiting_machine",
              machineReconnected: false,
              lastMachineState: current.lastMachineState,
            },
            shouldRestart: false,
          };
        }
        return { snapshot: current, shouldRestart: false };
      }
      if (event.type === "reattach_started") {
        return {
          snapshot: {
            state: "reattaching",
            machineReconnected: false,
            lastMachineState: current.lastMachineState,
          },
          shouldRestart: false,
        };
      }
      return { snapshot: current, shouldRestart: false };
    }

    case "disconnected_waiting_exit": {
      if (event.type === "machine_state") {
        if (event.state === "connected") {
          // Out-of-order race: machine came back BEFORE the old SSH PTY exited.
          // Remember `machineReconnected = true` so `pty_exited` triggers restart.
          return {
            snapshot: {
              state: "disconnected_waiting_exit",
              machineReconnected: true,
              lastMachineState: "connected",
            },
            shouldRestart: false,
          };
        }
        return {
          snapshot: {
            state: "disconnected_waiting_exit",
            machineReconnected: false,
            lastMachineState: event.state,
          },
          shouldRestart: false,
        };
      }
      if (event.type === "pty_exited") {
        if (current.machineReconnected || current.lastMachineState === "connected") {
          return {
            snapshot: {
              state: "reattaching",
              machineReconnected: false,
              lastMachineState: "connected",
            },
            shouldRestart: true,
          };
        }
        return {
          snapshot: {
            state: "awaiting_machine",
            machineReconnected: false,
            lastMachineState: current.lastMachineState,
          },
          shouldRestart: false,
        };
      }
      if (event.type === "reattach_started") {
        return {
          snapshot: {
            state: "reattaching",
            machineReconnected: false,
            lastMachineState: current.lastMachineState,
          },
          shouldRestart: false,
        };
      }
      return { snapshot: current, shouldRestart: false };
    }

    case "awaiting_machine": {
      if (event.type === "machine_state") {
        if (event.state === "connected") {
          return {
            snapshot: {
              state: "reattaching",
              machineReconnected: false,
              lastMachineState: "connected",
            },
            shouldRestart: true,
          };
        }
        return {
          snapshot: {
            state: "awaiting_machine",
            machineReconnected: false,
            lastMachineState: event.state,
          },
          shouldRestart: false,
        };
      }
      if (event.type === "reattach_started") {
        return {
          snapshot: {
            state: "reattaching",
            machineReconnected: false,
            lastMachineState: current.lastMachineState,
          },
          shouldRestart: false,
        };
      }
      return { snapshot: current, shouldRestart: false };
    }

    case "reattaching": {
      if (event.type === "machine_state") {
        return {
          snapshot: {
            state: "reattaching",
            machineReconnected: event.state === "connected",
            lastMachineState: event.state,
          },
          shouldRestart: false,
        };
      }
      if (event.type === "reattach_succeeded") {
        return {
          snapshot: {
            state: "attached",
            machineReconnected: false,
            lastMachineState: current.lastMachineState ?? "connected",
          },
          shouldRestart: false,
        };
      }
      if (event.type === "reattach_failed") {
        const nextState: RunnerReconnectState =
          current.lastMachineState !== null && current.lastMachineState !== "connected"
            ? "awaiting_machine"
            : "attached";
        return {
          snapshot: {
            state: nextState,
            machineReconnected: false,
            lastMachineState: current.lastMachineState,
          },
          shouldRestart: false,
        };
      }
      return { snapshot: current, shouldRestart: false };
    }
  }
}

export interface RunnerReconnectController {
  readonly state: RunnerReconnectState;
  readonly snapshot: RunnerReconnectSnapshot;
  dispatch(event: RunnerReconnectEvent): RunnerReconnectStepResult;
  reset(): void;
}

export function createRunnerReconnectController(
  initial: RunnerReconnectSnapshot = INITIAL_RUNNER_RECONNECT_SNAPSHOT,
): RunnerReconnectController {
  let current: RunnerReconnectSnapshot = { ...initial };
  return {
    get state() {
      return current.state;
    },
    get snapshot() {
      return current;
    },
    dispatch(event: RunnerReconnectEvent): RunnerReconnectStepResult {
      const result = stepRunnerReconnect(current, event);
      current = result.snapshot;
      return result;
    },
    reset(): void {
      current = { ...INITIAL_RUNNER_RECONNECT_SNAPSHOT };
    },
  };
}

export interface OpenRunnerTerminalTabRequest {
  repoPath: string;
  terminal: TerminalSpawned;
  launcher: LauncherKind;
  runnerLabel: string;
  runnerSessionId?: string | null;
  title?: string;
}

export interface OpenRunnerTerminalTabDeps {
  getCurrentRepoPath: () => string | null;
  openRepo: (path: string, opts: { activate: boolean }) => Promise<unknown> | void;
  setRepositorySurface: () => void;
  openTerminalDock: () => void;
  requestAttach: (
    repoPath: string,
    options: { terminal: TerminalSpawned; launcher?: LauncherKind; title?: string },
  ) => Promise<void>;
  markPty: (ptyId: string, label: string, sessionId?: string | null) => void;
}

function defaultOpenDeps(): OpenRunnerTerminalTabDeps {
  return {
    getCurrentRepoPath: () => get(repoStore).currentPath,
    openRepo: (path, opts) => repoStore.openRepo(path, opts),
    setRepositorySurface: () => interfaceStore.setGlobalSurface("repository"),
    openTerminalDock: () => repoStore.setTerminalOpen(true),
    requestAttach: (repoPath, options) => terminalLaunchRequests.requestAttach(repoPath, options),
    markPty: markRunnerPty,
  };
}

/**
 * Opens a visible terminal tab for a newly started, reconnected, or interactive
 * sign-in runner PTY.
 */
export async function openRunnerTerminalTab(
  req: OpenRunnerTerminalTabRequest,
  deps: OpenRunnerTerminalTabDeps = defaultOpenDeps(),
): Promise<void> {
  deps.markPty(req.terminal.id, req.runnerLabel, req.runnerSessionId ?? null);
  const currentPath = deps.getCurrentRepoPath();
  const targetRepo = req.repoPath.trim() || currentPath || "";
  if (!targetRepo) return;
  if (currentPath !== targetRepo) {
    await deps.openRepo(targetRepo, { activate: true });
  }
  deps.setRepositorySurface();
  deps.openTerminalDock();
  await deps.requestAttach(targetRepo, {
    terminal: req.terminal,
    launcher: req.launcher,
    title: req.title,
  });
}

export interface RunnerInteractiveSignInParams {
  runnerId: string;
  runnerLabel: string;
  repoPath?: string | null;
  rows?: number;
  cols?: number;
  bus?: Pick<PtyBus, "openOutput">;
  invokeCommand?: typeof invoke;
  openTab?: (req: OpenRunnerTerminalTabRequest) => Promise<void>;
}

/**
 * Spawns a user-visible interactive SSH sign-in PTY (`BatchMode=no`,
 * `ControlMaster=yes`, `ControlPersist=600`) for a runner in `needs_login` and
 * opens it in the terminal dock. When the PTY exits, Rust notifies the
 * machine's async supervisor actor so background reconnects resume immediately.
 */
export async function startRunnerInteractiveSignIn(
  params: RunnerInteractiveSignInParams,
): Promise<TerminalSpawned> {
  const bus = params.bus ?? ptyBus;
  const invokeFn = params.invokeCommand ?? invoke;
  const openTabFn = params.openTab ?? openRunnerTerminalTab;
  const output = bus.openOutput();
  let spawned: TerminalSpawned;
  try {
    spawned = await invokeFn<TerminalSpawned>("cmd_runner_interactive_signin", {
      runnerId: params.runnerId,
      repoPath: params.repoPath?.trim() ? params.repoPath.trim() : null,
      rows: params.rows ?? 32,
      cols: params.cols ?? 120,
      onOutput: output.channel,
    });
    output.bind(spawned.id);
  } catch (err) {
    output.release();
    throw err;
  }

  await openTabFn({
    repoPath: params.repoPath?.trim() ?? "",
    terminal: spawned,
    launcher: "shell",
    runnerLabel: params.runnerLabel,
    title: `Sign in · ${params.runnerLabel}`,
  });

  return spawned;
}
