import type { WorktreeHooksConfig } from "../branches/types";

export type WorktreeHookKey = keyof WorktreeHooksConfig;

export interface HookSectionMeta {
  key: WorktreeHookKey;
  label: string;
  placeholder: string;
}

/** Ordered lifecycle hook sections rendered by the inline WorktreesPanel editor. */
export const HOOK_SECTIONS: readonly HookSectionMeta[] = [
  { key: "post_create", label: "Post-create", placeholder: "npm ci && cp $ROOT_WORKTREE_PATH/.env .env" },
  { key: "pre_merge", label: "Pre-merge", placeholder: "bun run test" },
  { key: "post_merge", label: "Post-merge", placeholder: "echo merged" },
  { key: "pre_remove", label: "Pre-remove", placeholder: "rm -rf .next" },
  { key: "run", label: "Run", placeholder: "npm run dev -- --port $WAYLODE_PORT" },
];

/** Returns an empty hooks configuration with every lifecycle array (and `run`) initialized. */
export function emptyHooksConfig(): WorktreeHooksConfig {
  return {
    post_create: [],
    pre_merge: [],
    post_merge: [],
    pre_remove: [],
    run: [],
  };
}

/** Deep-clones a hooks configuration so inline edits never mutate preview state. */
export function cloneHooksConfig(config?: Partial<WorktreeHooksConfig> | null): WorktreeHooksConfig {
  return {
    post_create: [...(config?.post_create ?? [])],
    pre_merge: [...(config?.pre_merge ?? [])],
    post_merge: [...(config?.post_merge ?? [])],
    pre_remove: [...(config?.pre_remove ?? [])],
    run: [...(config?.run ?? [])],
  };
}

/** Appends a command row to the given lifecycle hook list. */
export function addHookCommand(
  config: WorktreeHooksConfig,
  key: WorktreeHookKey,
  initial = "",
): WorktreeHooksConfig {
  return {
    ...config,
    [key]: [...config[key], initial],
  };
}

/** Replaces the command text at `index` in `key`. */
export function updateHookCommand(
  config: WorktreeHooksConfig,
  key: WorktreeHookKey,
  index: number,
  value: string,
): WorktreeHooksConfig {
  const next = [...config[key]];
  if (index < 0 || index >= next.length) return config;
  next[index] = value;
  return { ...config, [key]: next };
}

/** Removes the command at `index` from `key`. */
export function removeHookCommand(
  config: WorktreeHooksConfig,
  key: WorktreeHookKey,
  index: number,
): WorktreeHooksConfig {
  const next = config[key].filter((_, i) => i !== index);
  return { ...config, [key]: next };
}

/** Moves the command at `index` up (`delta = -1`) or down (`delta = 1`). */
export function moveHookCommand(
  config: WorktreeHooksConfig,
  key: WorktreeHookKey,
  index: number,
  delta: -1 | 1,
): WorktreeHooksConfig {
  const target = index + delta;
  const list = config[key];
  if (index < 0 || index >= list.length || target < 0 || target >= list.length) {
    return config;
  }
  const next = [...list];
  [next[index], next[target]] = [next[target], next[index]];
  return { ...config, [key]: next };
}

/** Counts non-empty commands across all four lifecycle hook phases. */
export function countHookCommands(config?: Partial<WorktreeHooksConfig> | null): number {
  if (!config) return 0;
  return HOOK_SECTIONS.reduce(
    (sum, section) => sum + (config[section.key]?.filter((cmd) => cmd.trim().length > 0).length ?? 0),
    0,
  );
}

/** Human-friendly label for a detected competitor tool source. */
export function competitorSourceLabel(source: string): string {
  if (source === "conductor") return "Conductor";
  if (source === "cursor") return "Cursor";
  return source;
}
