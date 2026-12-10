import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { get } from "svelte/store";
import { describe, expect, it } from "vitest";
import { memoryStorage } from "../../repos/persist";
import { createGraphStore, type InvokeFn as GraphInvokeFn, type RefDecoration } from "../graphStore";
import { createRepoStore, type InvokeFn as RepoInvokeFn, type TagInfo } from "../repoStore";

function makeTag(name: string, commit_id: string): TagInfo {
  return {
    name,
    commit_id,
    message: null,
    commits_ahead_of_base: 0,
    commits_behind_base: 0,
    compared_to: null,
  };
}

function makeGraphPayload(commitIds: string[], refs: RefDecoration[] = []) {
  return {
    rows: commitIds.map((id, i) => ({
      id,
      summary: `commit ${id}`,
      author_name: "ada",
      author_email: "ada@example.com",
      timestamp: 1_700_000_000 - i,
      lane: 0,
      parent_ids: i + 1 < commitIds.length ? [commitIds[i + 1]] : [],
    })),
    refs,
    head_id: commitIds[0] ?? null,
  };
}

const NO_SIGNATURE = { signature: "none", status: "none", key: "", signer: "" } as const;

describe("repoStore.tags field store", () => {
  it("starts empty, suppresses unrelated publishes, and notifies once when tags change", async () => {
    let tags: TagInfo[] = [makeTag("v1.0.0", "c1")];
    const invoke: RepoInvokeFn = async (cmd, args) => {
      switch (cmd) {
        case "cmd_resolve_repo":
          return { path: String(args?.repoPath), name: "r", is_bare: false } as never;
        case "cmd_list_branches":
          return [] as never;
        case "cmd_get_status":
          return [] as never;
        case "cmd_list_tags":
          return { tags, truncated: false } as never;
        case "cmd_stash_list":
          return { entries: [], truncated: false } as never;
        case "cmd_repo_operation":
          return null as never;
        case "cmd_watch_repo":
          return String(args?.repoPath) as never;
        case "cmd_unwatch_repo":
        case "cmd_note_tab_activated":
        case "cmd_set_recent_menu":
          return undefined as never;
        default:
          throw new Error(`unexpected command ${cmd}`);
      }
    };

    const store = createRepoStore({
      invoke,
      storage: memoryStorage(),
      caseInsensitive: true,
      graph: { showRepo: () => {}, loadGraph: async () => {}, evict: () => {} },
    });

    expect(get(store.tags)).toEqual([]);

    await store.openRepo("/r/tags-field");
    expect(get(store.tags)).toHaveLength(1);

    let rootNotifies = 0;
    let tagNotifies = 0;
    let firstRoot = true;
    let firstTag = true;
    const stopRoot = store.subscribe(() => {
      if (firstRoot) firstRoot = false;
      else rootNotifies += 1;
    });
    const stopTags = store.tags.subscribe(() => {
      if (firstTag) firstTag = false;
      else tagNotifies += 1;
    });

    // Unrelated publishes: setError and selectFilePath publish fresh RepoState
    // objects while keeping active.tags reference-identical.
    store.setError("transient");
    store.setError(null);
    store.selectFilePath("README.md");
    expect(rootNotifies).toBeGreaterThanOrEqual(3);
    expect(tagNotifies).toBe(0);

    // Refreshing tags with a new array notifies exactly once.
    tags = [makeTag("v1.0.0", "c1"), makeTag("v1.1.0", "c2")];
    await store.refresh("/r/tags-field", "all");
    expect(tagNotifies).toBe(1);
    expect(get(store.tags).map((t) => t.name)).toEqual(["v1.0.0", "v1.1.0"]);

    stopTags();
    stopRoot();
  });
});

describe("graphStore.rows and graphStore.refs field stores", () => {
  it("suppress notifications on selectCommit, fetchDetails, and verifySignature, and notify once when rows or refs change", async () => {
    let currentRefs: RefDecoration[] = [
      { commit_id: "c1", name: "main", kind: "local", is_head: true },
    ];
    let currentCommits = ["c1", "c2"];

    const invoke: GraphInvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return makeGraphPayload(currentCommits, currentRefs) as never;
      }
      if (cmd === "cmd_get_commit_details") {
        return {
          id: String(args?.commitId),
          parent_ids: [],
          author_name: "ada",
          author_email: "ada@example.com",
          author_date: "2026-01-01",
          committer_name: "ada",
          committer_email: "ada@example.com",
          committer_date: "2026-01-01",
          summary: `commit ${String(args?.commitId)}`,
          body: "",
          co_authors: [],
          changed_files: [],
          total_additions: 0,
          total_deletions: 0,
        } as never;
      }
      if (cmd === "cmd_verify_commit_signature") {
        return NO_SIGNATURE as never;
      }
      throw new Error(`unexpected command ${cmd}`);
    };

    const store = createGraphStore({ invoke });
    expect(get(store.rows)).toEqual([]);
    expect(get(store.refs)).toEqual([]);

    store.showRepo("/r/graph-fields");
    await store.loadGraph("/r/graph-fields");
    await Promise.resolve();
    await Promise.resolve();

    expect(get(store.rows).map((r) => r.id)).toEqual(["c1", "c2"]);
    expect(get(store.refs)).toHaveLength(1);

    let rootNotifies = 0;
    let rowsNotifies = 0;
    let refsNotifies = 0;
    let firstRoot = true;
    let firstRows = true;
    let firstRefs = true;

    const stopRoot = store.subscribe(() => {
      if (firstRoot) firstRoot = false;
      else rootNotifies += 1;
    });
    const stopRows = store.rows.subscribe(() => {
      if (firstRows) firstRows = false;
      else rowsNotifies += 1;
    });
    const stopRefs = store.refs.subscribe(() => {
      if (firstRefs) firstRefs = false;
      else refsNotifies += 1;
    });

    // Clicking a commit triggers select, fetchDetails (loading + ready), and verifySignature.
    const secondRow = get(store.rows)[1];
    await store.selectCommit(secondRow, "/r/graph-fields");
    // Flush microtasks for verifySignature.
    await Promise.resolve();
    await Promise.resolve();

    expect(rootNotifies).toBeGreaterThanOrEqual(4);
    expect(rowsNotifies).toBe(0);
    expect(refsNotifies).toBe(0);

    // Reloading with updated rows and refs notifies each field store once.
    currentCommits = ["c3", "c1", "c2"];
    currentRefs = [
      { commit_id: "c3", name: "main", kind: "local", is_head: true },
      { commit_id: "c1", name: "release", kind: "local", is_head: false },
    ];
    await store.loadGraph("/r/graph-fields");
    await Promise.resolve();
    await Promise.resolve();

    expect(rowsNotifies).toBe(1);
    expect(refsNotifies).toBe(1);
    expect(get(store.rows).map((r) => r.id)).toEqual(["c3", "c1", "c2"]);
    expect(get(store.refs)).toHaveLength(2);

    stopRefs();
    stopRows();
    stopRoot();
  });
});

describe("CommitGraphRail field-store contract", () => {
  it("binds graphStore.rows and the field-scoped shared ref index instead of reading the whole stores", () => {
    const railPath = join(
      dirname(fileURLToPath(import.meta.url)),
      "..",
      "..",
      "components",
      "CommitGraphRail.svelte",
    );
    const source = readFileSync(railPath, "utf8");
    expect(source).toContain("const graphRowsStore = graphStore.rows;");
    expect(source).toContain("const rows = $derived($graphRowsStore);");
    expect(source).toContain("const refsByCommit = $derived($refsByCommitStore);");
    expect(source).not.toContain("$graphStore.rows");
    expect(source).not.toContain("$graphStore.refs");
    expect(source).not.toContain("$repoStore.tags");

    // The shared ref index the rail reads is itself bound to the field stores.
    const sharedPath = join(dirname(fileURLToPath(import.meta.url)), "..", "graphRefsStore.ts");
    const shared = readFileSync(sharedPath, "utf8");
    expect(shared).toContain("derived(graphStore.refs,");
    expect(shared).toContain("derived(repoStore.tags,");
  });
});
