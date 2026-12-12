import type { WorktreeHooksConfig } from "../branches/types";
export { MAX_UI_SCRIPT_LOG_LINES, appendScriptLogLine } from "./scriptLogs";

export interface WorktreeScriptTemplate {
  id: "node" | "rust" | "python";
  label: string;
  post_create: string[];
  run: string[];
  pre_remove: string[];
  worktreeInclude: string;
}

/** One-click starter templates for the Repository Scripts drawer. */
export const WORKTREE_SCRIPT_TEMPLATES: readonly WorktreeScriptTemplate[] = [
  {
    id: "node",
    label: "Node / pnpm",
    post_create: ["pnpm install --frozen-lockfile"],
    run: ["pnpm dev"],
    pre_remove: ["pnpm clean"],
    worktreeInclude: ".env\n.env.local\n.env.development.local\n",
  },
  {
    id: "rust",
    label: "Rust / Cargo",
    post_create: ["cargo fetch"],
    run: ["cargo run"],
    pre_remove: ["cargo clean --doc"],
    worktreeInclude: ".env\n.env.local\n.cargo/config.local.toml\n",
  },
  {
    id: "python",
    label: "Python",
    post_create: ["uv sync --frozen || pip install -r requirements.txt"],
    run: ["uv run pytest -q || pytest -q"],
    pre_remove: ["rm -rf .pytest_cache"],
    worktreeInclude: ".env\n.env.local\n.python-version\n",
  },
];

/** Returns a fresh empty WorktreeHooksConfig. */
export function emptyHooksConfig(): WorktreeHooksConfig {
  return {
    post_create: [],
    pre_merge: [],
    post_merge: [],
    pre_remove: [],
    run: [],
  };
}

/** Clones a WorktreeHooksConfig with safe defaults for any missing arrays. */
export function cloneHooksConfig(config: Partial<WorktreeHooksConfig> | null | undefined): WorktreeHooksConfig {
  return {
    post_create: [...(config?.post_create ?? [])],
    pre_merge: [...(config?.pre_merge ?? [])],
    post_merge: [...(config?.post_merge ?? [])],
    pre_remove: [...(config?.pre_remove ?? [])],
    run: [...(config?.run ?? [])],
  };
}
