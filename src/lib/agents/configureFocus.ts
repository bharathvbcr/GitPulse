import { get, writable } from "svelte/store";

export type ConfigureSubTab = "defaults" | "rules" | "mcp" | "skills";

export interface ConfigureFocusRequest {
  tab: ConfigureSubTab;
  repoPath: string | null;
  seq: number;
}

const pending = writable<ConfigureFocusRequest | null>(null);
let nextSeq = 0;

export const configureFocusRequest = { subscribe: pending.subscribe };

export function requestConfigureFocus(
  tab: ConfigureSubTab = "defaults",
  repoPath: string | null = null,
): void {
  const cleanRepo = typeof repoPath === "string" ? repoPath.trim() : "";
  nextSeq += 1;
  pending.set({
    tab,
    repoPath: cleanRepo || null,
    seq: nextSeq,
  });
}

export function takeConfigureFocus(): ConfigureFocusRequest | null {
  const current = get(pending);
  if (current) pending.set(null);
  return current;
}
