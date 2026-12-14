/**
 * Lightweight prompt-launcher predicates shared by terminal view controls and
 * launch requests without pulling `launchRequests.ts` into the startup graph.
 */
import type { LauncherKind } from "./tabs";

export type PromptLauncher = Extract<LauncherKind, "claude" | "codex" | "grok" | "agy">;

export const PROMPT_LAUNCHERS: readonly PromptLauncher[] = ["claude", "codex", "grok", "agy"];

export function isPromptLauncher(value: unknown): value is PromptLauncher {
  return PROMPT_LAUNCHERS.some((launcher) => launcher === value);
}
