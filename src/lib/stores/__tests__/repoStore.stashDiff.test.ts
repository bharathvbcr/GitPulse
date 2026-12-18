import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import { createRepoStore, type InvokeFn } from "../repoStore";
import { memoryStorage } from "../../repos/persist";
import type { FilterState } from "../filterStore";

function makeStore(onDiff: (cmd: string, args: Record<string, unknown>) => unknown) {
  const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
  const invoke: InvokeFn = async (cmd, args) => {
    const path = String(args?.repoPath ?? "");
    switch (cmd) {
      case "cmd_resolve_repo": return { path, name: "r", is_bare: false } as never;
      case "cmd_list_branches": return [] as never;
      case "cmd_get_status": return [] as never;
      case "cmd_list_tags": return { tags: [], truncated: false } as never;
      case "cmd_repo_operation": return null as never;
      case "cmd_stash_list": return { entries: [], truncated: false } as never;
      case "cmd_watch_repo": return path as never;
      case "cmd_unwatch_repo": case "cmd_note_tab_activated": case "cmd_set_recent_menu": return undefined as never;
      case "cmd_branch_stats":
        return { compared_to: "main", updates: [], computed: 0, cached: 0, capped: false, compute_failures: 0 } as never;
      default:
        calls.push({ cmd, args: args ?? {} });
        return onDiff(cmd, args ?? {}) as never;
    }
  };
  const filter = writable<FilterState>({ searchQuery: "", selectedBranch: null });
  const store = createRepoStore({
    invoke, storage: memoryStorage(), caseInsensitive: true,
    graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    filter: { subscribe: filter.subscribe, setSearch: () => {}, selectBranch: () => {}, clear: () => {} },
  });
  return { store, calls };
}

const patch = (text: string) => ({ text, truncated: false, truncation_reason: null });

describe("stash diff selection", () => {
  it("opens a stash entry in DiffViewer via cmd_stash_show and marks selectionKind as stash", async () => {
    const { store, calls } = makeStore((cmd) => patch(`${cmd} diff`));
    await store.openRepo("/r/stash");
    await store.selectStashDiff("a".repeat(40));
    const state = get(store);
    expect(calls.at(-1)).toEqual({
      cmd: "cmd_stash_show",
      args: { repoPath: "/r/stash", oid: "a".repeat(40) },
    });
    expect(state.selectionKind).toBe("stash");
    expect(state.selectedCommitId).toBe("a".repeat(40));
    expect(state.selectedFilePath).toBeNull();
    expect(state.activeTab).toBe("history");
    expect(state.viewSections.history).toBe("diff");
    expect(state.selectedDiff).toBe("cmd_stash_show diff");
  });

  it("opens a single file of a stash entry via cmd_stash_file_diff", async () => {
    const { store, calls } = makeStore(() => patch("one stash file"));
    await store.openRepo("/r/stash-file");
    await store.selectStashFileDiff("b".repeat(40), "src/trailing.ts");
    expect(calls.at(-1)).toEqual({
      cmd: "cmd_stash_file_diff",
      args: { repoPath: "/r/stash-file", oid: "b".repeat(40), filePath: "src/trailing.ts" },
    });
    const state = get(store);
    expect(state.selectionKind).toBe("stash");
    expect(state.selectedCommitId).toBe("b".repeat(40));
    expect(state.selectedFilePath).toBe("src/trailing.ts");
    expect(state.selectedDiff).toBe("one stash file");
  });
});
