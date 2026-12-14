import { writable } from "svelte/store";

/**
 * Tracks the currently open editor tab paths per repository so Quick Open
 * (`Cmd+P` / `Ctrl+P`) can rank open tabs first even when mounted outside
 * `FileViewer.svelte`.
 */
const state = writable<Readonly<Record<string, readonly string[]>>>({});

export const openTabsRegistry = { subscribe: state.subscribe };

export function recordOpenEditorTabs(repo: string | null, paths: readonly string[]): void {
  if (!repo) return;
  const deduped = [...new Set(paths.filter(Boolean))];
  state.update((prev) => {
    const existing = prev[repo];
    if (
      existing &&
      existing.length === deduped.length &&
      existing.every((p, i) => p === deduped[i])
    ) {
      return prev;
    }
    return { ...prev, [repo]: deduped };
  });
}

export function clearOpenEditorTabs(repo?: string): void {
  if (!repo) {
    state.set({});
    return;
  }
  state.update((prev) => {
    if (!(repo in prev)) return prev;
    const next = { ...prev };
    delete next[repo];
    return next;
  });
}
