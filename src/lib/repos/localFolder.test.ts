import { describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { createRepoStore } from "../stores/repoStore";

vi.mock("../stores/modalStore", () => ({
  askConfirm: vi.fn().mockResolvedValue(true),
}));

function createGraphMock() {
  return {
    showRepo: vi.fn(),
    loadGraph: vi.fn().mockResolvedValue(undefined),
    evict: vi.fn(),
    reset: vi.fn(),
  };
}

describe("LocalFolder workspace lifecycle", () => {
  const FOLDER = "/tmp/plain-notes";

  it("opens a plain local folder without invoking Git commands, trusts it, and promotes to Git in place", async () => {
    let trusted = false;
    let isGit = false;
    const calls: string[] = [];

    const invoke = vi.fn(async (cmd: string, _args?: Record<string, unknown>) => {
      calls.push(cmd);
      switch (cmd) {
        case "cmd_resolve_repo":
          if (isGit) {
            return {
              path: FOLDER,
              name: "plain-notes",
              is_bare: false,
              common_dir: `${FOLDER}/.git`,
            };
          }
          throw new Error("Not a valid Git repository");
        case "cmd_resolve_workspace_target":
          if (isGit) {
            return {
              kind: "git_repo",
              path: FOLDER,
              name: "plain-notes",
              is_bare: false,
              common_dir: `${FOLDER}/.git`,
            };
          }
          return {
            kind: "local_folder",
            path: FOLDER,
            name: "plain-notes",
            trusted,
          };
        case "cmd_list_folder_files":
          return {
            folder_path: FOLDER,
            files: ["README.md", "notes.txt"],
            truncated: false,
          };
        case "cmd_inspect_trusted_folder":
          return {
            path: FOLDER,
            identity: "folder-id-1",
            refused: null,
            trusted,
          };
        case "cmd_grant_trusted_folder":
          trusted = true;
          return true;
        case "cmd_watch_repo":
          return FOLDER;
        case "cmd_unwatch_repo":
          return null;
        case "cmd_init_repo":
          isGit = true;
          return {
            path: FOLDER,
            name: "plain-notes",
            is_bare: false,
            common_dir: `${FOLDER}/.git`,
          };
        case "cmd_get_status":
        case "cmd_get_branches":
        case "cmd_get_tags":
        case "cmd_get_stash_list":
        case "cmd_get_remotes":
        case "cmd_get_submodules":
          return [];
        case "cmd_get_repo_operation":
          return { kind: "none" };
        default:
          return null;
      }
    });

    const graph = createGraphMock();
    const store = createRepoStore({
      invoke: invoke as never,
      storage: null,
      graph: graph as never,
    });

    // 1. Open plain folder: opens on "code", untrusted, zero Git IPC calls.
    const opened = await store.openRepo(FOLDER);
    expect(opened).toBe(true);
    let state = get(store);
    expect(state.currentPath).toBe(FOLDER);
    expect(state.workspaceKind).toBe("local_folder");
    expect(state.folderTrusted).toBe(false);
    expect(state.activeTab).toBe("code");
    expect(calls).toContain("cmd_resolve_workspace_target");
    expect(calls).toContain("cmd_list_folder_files");
    expect(calls).not.toContain("cmd_get_status");
    expect(calls).not.toContain("cmd_get_branches");
    expect(calls).not.toContain("cmd_watch_repo");
    expect(graph.loadGraph).not.toHaveBeenCalled();

    // 2. Trust folder: grants folder trust and starts scoped watcher.
    const didTrust = await store.trustLocalFolder(FOLDER);
    expect(didTrust).toBe(true);
    state = get(store);
    expect(state.workspaceKind).toBe("local_folder");
    expect(state.folderTrusted).toBe(true);
    expect(calls).toContain("cmd_inspect_trusted_folder");
    expect(calls).toContain("cmd_grant_trusted_folder");
    expect(calls).toContain("cmd_watch_repo");

    // 3. Promote to Git: initializes repo and upgrades tab in place.
    const promoted = await store.promoteLocalFolderToGit(FOLDER);
    expect(promoted).toBe(true);
    state = get(store);
    expect(state.openTabs).toHaveLength(1);
    expect(state.currentPath).toBe(FOLDER);
    expect(state.workspaceKind).toBe("git_repo");
    expect(calls).toContain("cmd_init_repo");
    expect(calls).toContain("cmd_get_status");
  });
});
