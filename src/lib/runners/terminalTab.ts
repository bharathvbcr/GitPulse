import { get } from "svelte/store";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { interfaceStore } from "../stores/interfaceStore";
import { repoStore } from "../stores/repoStore";
import { LAUNCHERS, type LauncherKind } from "../terminal/tabs";
import { enqueueTaskTerminal, type TaskTerminalRequest } from "../terminal/taskLaunches";

export interface RunnerTerminalTabRequest {
  /** Backend PTY session ID to attach via `cmd_terminal_attach`. */
  sessionId: string;
  /** Repository checkout path whose terminal dock hosts the tab. */
  repoPath: string;
  /** Agent launcher name (`claude`, `codex`, etc.). */
  launcher: string;
  /** Display title for the terminal tab. */
  title: string;
  /** Optional workbench run ID or runner session ID for request identity. */
  runId?: string | null;
}

export interface RunnerTerminalTabDeps {
  enqueue: (request: TaskTerminalRequest) => void;
  showRepositorySurface: () => void;
  setTerminalOpen: (open: boolean) => unknown;
  currentRepoPath: () => string | null;
  openRepo: (
    path: string,
    options: { onReady?: () => void },
  ) => Promise<boolean> | boolean;
  caseInsensitive: () => boolean;
}

const DEFAULT_DEPS: RunnerTerminalTabDeps = {
  enqueue: enqueueTaskTerminal,
  showRepositorySurface: () => interfaceStore.setGlobalSurface("repository"),
  setTerminalOpen: (open) => repoStore.setTerminalOpen(open),
  currentRepoPath: () => get(repoStore).currentPath,
  openRepo: (path, options) => repoStore.openRepo(path, options),
  caseInsensitive: isCaseInsensitiveFs,
};

function toLauncherKind(launcher: string): LauncherKind {
  return LAUNCHERS.find((entry) => entry.kind === launcher)?.kind ?? "shell";
}

/**
 * Enqueues a terminal attach request for a live remote runner PTY, brings the
 * repository surface forward, and opens the terminal dock so `TerminalDock`
 * mounts `TerminalPanel` and attaches via `cmd_terminal_attach`.
 */
export async function openRunnerTerminalTab(
  params: RunnerTerminalTabRequest,
  deps: RunnerTerminalTabDeps = DEFAULT_DEPS,
): Promise<void> {
  const repoPath = params.repoPath.trim();
  if (!repoPath) return;

  deps.enqueue({
    runId: params.runId?.trim() || params.sessionId,
    repoPath,
    provider: toLauncherKind(params.launcher),
    title: params.title,
    attach: { sessionId: params.sessionId },
  });

  const activePath = deps.currentRepoPath();
  const options = { caseInsensitive: deps.caseInsensitive() };
  if (activePath && sameRepo(activePath, repoPath, options)) {
    deps.showRepositorySurface();
    deps.setTerminalOpen(true);
    return;
  }

  await deps.openRepo(repoPath, {
    onReady: () => {
      deps.showRepositorySurface();
      deps.setTerminalOpen(true);
    },
  });
}
