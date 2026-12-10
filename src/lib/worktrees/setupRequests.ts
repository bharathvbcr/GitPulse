import { writable } from "svelte/store";
import {
  worktreeSetupNotices,
  type WorktreeHooksConfig,
  type WorktreeRunLaunched,
} from "../branches/types";
import { invoke } from "../ipc/invoke";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import { terminalLaunchRequests } from "../terminal/launchRequests";
import { formatError } from "../ui/formatError";

export type WorktreeSetupTab = "scripts" | "include";

export interface WorktreeSetupRequest {
  repoPath: string;
  tab: WorktreeSetupTab;
}

export interface WorktreeHookTemplate {
  id: "node" | "rust" | "python" | "custom";
  label: string;
  description: string;
  config: WorktreeHooksConfig;
  includePatterns: string[];
}

export const WORKTREE_HOOK_TEMPLATES: readonly WorktreeHookTemplate[] = [
  {
    id: "node",
    label: "Node / Bun",
    description: "Install JS dependencies on create and start the dev server on $WAYLODE_PORT.",
    config: {
      post_create: ["npm ci"],
      pre_remove: [],
      pre_merge: ["npm test"],
      post_merge: [],
      run: ["npm run dev -- --port $WAYLODE_PORT"],
    },
    includePatterns: [".env", ".env.local", ".env.*.local"],
  },
  {
    id: "rust",
    label: "Rust",
    description: "Warm Cargo dependencies on create, check before merge, and run with $WAYLODE_PORT.",
    config: {
      post_create: ["cargo fetch"],
      pre_remove: [],
      pre_merge: ["cargo test"],
      post_merge: [],
      run: ["cargo run"],
    },
    includePatterns: [".env", ".env.local"],
  },
  {
    id: "python",
    label: "Python",
    description: "Sync virtual environment on create and launch a local server on $WAYLODE_PORT.",
    config: {
      post_create: ["uv sync"],
      pre_remove: [],
      pre_merge: ["pytest"],
      post_merge: [],
      run: ["python -m http.server $WAYLODE_PORT"],
    },
    includePatterns: [".env", ".env.local"],
  },
  {
    id: "custom",
    label: "Custom",
    description: "Start from an empty configuration and enter your own commands.",
    config: {
      post_create: [],
      pre_remove: [],
      pre_merge: [],
      post_merge: [],
      run: [],
    },
    includePatterns: [".env", ".env.local"],
  },
];

export const COMMON_WORKTREE_INCLUDE_PATTERNS: readonly string[] = [
  ".env",
  ".env.local",
  ".env.*.local",
  ".npmrc",
  "docker-compose.override.yml",
  "*.local.json",
];

function createWorktreeSetupRequests() {
  const { subscribe, set } = writable<WorktreeSetupRequest | null>(null);
  return {
    subscribe,
    open(repoPath: string, tab: WorktreeSetupTab = "scripts") {
      if (!repoPath.trim()) return;
      set({ repoPath, tab });
    },
    close() {
      set(null);
    },
  };
}

export const worktreeSetupRequests = createWorktreeSetupRequests();

/**
 * Emits warning toasts for worktree setup/removal/merge notices.
 *
 * When a hook was skipped because the repository hooks file is unapproved or modified,
 * attaches a one-click "Review hooks" action that opens Worktree Setup.
 */
export function notifyWorktreeSetupNotices(
  done: Parameters<typeof worktreeSetupNotices>[0],
  when: "create" | "merge" | "remove",
  repoPath?: string | null,
): string[] {
  const notices = worktreeSetupNotices(done, when);
  const targetRepo = repoPath?.trim() ?? "";
  for (const notice of notices) {
    if (done.hook_notice && notice === done.hook_notice && targetRepo) {
      toastStore.warning(notice, {
        label: "Review hooks",
        onClick: () => {
          worktreeSetupRequests.open(targetRepo, "scripts");
        },
      });
    } else {
      toastStore.warning(notice);
    }
  }
  return notices;
}

/**
 * Launches the repository's approved `run` script for `worktreePath` on a
 * conflict-free local port (`WAYLODE_PORT` / `GITPULSE_PORT`) and opens a
 * dedicated terminal tab attached to the spawned PTY session.
 */
export async function launchWorktreeRunAction(
  repoPath: string,
  worktreePath: string,
  label?: string,
): Promise<WorktreeRunLaunched | null> {
  try {
    const launched = await invoke<WorktreeRunLaunched>("cmd_run_worktree_action", {
      repoPath,
      worktreePath,
    });
    repoStore.setTerminalOpen(true);
    const shortName =
      label?.trim() ||
      worktreePath
        .split(/[\\/]/)
        .filter(Boolean)
        .pop() ||
      "worktree";
    await terminalLaunchRequests.requestAttach(repoPath, launched.session_id, {
      name: `Run · ${shortName} :${launched.port}`,
      checkout: launched.worktree_path,
    });
    return launched;
  } catch (err: unknown) {
    const message = formatError(err);
    const needsSetup =
      message.includes("not been approved") ||
      message.includes("no `run` commands") ||
      message.includes("no worktree hooks file");
    if (needsSetup && repoPath.trim()) {
      toastStore.warning(message, {
        label: "Worktree Setup",
        onClick: () => {
          worktreeSetupRequests.open(repoPath, "scripts");
        },
      });
    } else {
      toastStore.error(`Couldn't run worktree action: ${message}`);
    }
    return null;
  }
}
