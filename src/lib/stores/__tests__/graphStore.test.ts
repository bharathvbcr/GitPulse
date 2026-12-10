import { describe, expect, it } from "vitest";
import { get } from "svelte/store";
import type { VisualCommitRow } from "../../canvas/GraphRenderer";
import {
  createGraphStore,
  graphPayloadSignature,
  type InvokeFn,
  type RefDecoration,
} from "../graphStore";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}


/** The verdict for a commit with no signature, for mocks that do not care about signing. */
const NO_SIGNATURE = { signature: "none", status: "none", key: "", signer: "" } as const;

function grow(id: string, overrides: Partial<VisualCommitRow> = {}): VisualCommitRow {
  return {
    id,
    parent_ids: [],
    summary: id,
    author_name: "ada",
    author_email: "ada@example.com",
    timestamp: 1,
    lane: 0,
    color_index: 0,
    active_lanes: [0],
    active_lane_colors: [0],
    connections: [],
    is_merge: false,
    is_root: false,
    ...overrides,
  };
}

function payload(id: string) {
  return {
    rows: [{ id, summary: id, author_name: "ada", timestamp: 1, lane: 0, parent_ids: [] }],
    head_id: id,
  };
}

describe("graphStore generation", () => {
  it("does not apply a slower load from repo A after repo B is visible", async () => {
    const slow = deferred<ReturnType<typeof payload>>();
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        const path = String(args?.repoPath);
        if (path === "/r/a") return slow.promise as never;
        return payload("b") as never;
      }
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, summary: "d", changed_files: [], total_additions: 0, total_deletions: 0 } as never;
      }
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    const loadA = store.loadGraph("/r/a");
    store.showRepo("/r/b");
    await store.loadGraph("/r/b");
    expect(get(store).rows[0]?.id).toBe("b");
    slow.resolve(payload("a"));
    await loadA;
    expect(get(store).rows[0]?.id).toBe("b");
    expect(get(store).visiblePath).toBe("/r/b");
  });

  it("restores a cached graph immediately on showRepo", async () => {
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") return payload(String(args?.repoPath)) as never;
      if (cmd === "cmd_get_commit_details") return { id: "x", summary: "d", changed_files: [] } as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    store.showRepo("/r/b");
    store.showRepo("/r/a");
    expect(get(store).rows[0]?.id).toBe("/r/a");
    expect(get(store).isLoading).toBe(false);
  });

  it("keeps the previous cache when a refresh fails instead of wiping it", async () => {
    let failNext = false;
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        if (failNext) throw new Error("index.lock held");
        return payload(String(args?.repoPath)) as never;
      }
      if (cmd === "cmd_get_commit_details") return { id: "x", summary: "d", changed_files: [] } as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    expect(get(store).rows.length).toBe(1);

    failNext = true;
    await store.loadGraph("/r/a");
    expect(get(store).error).toContain("index.lock");
    expect(get(store).rows.length).toBe(1);

    // Tab away and back: the poisoned-empty result must not be served.
    store.showRepo("/r/b");
    store.showRepo("/r/a");
    expect(get(store).rows.length).toBe(1);
    expect(get(store).error).toBe(null);

    failNext = false;
    await store.loadGraph("/r/a");
    expect(get(store).error).toBe(null);
  });

  it("never lets a stale commit selection overwrite a newer one", async () => {
    const detailGates = new Map<string, ReturnType<typeof deferred<unknown>>>();
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") return payload(String(args?.repoPath)) as never;
      if (cmd === "cmd_get_commit_details") {
        const id = String(args?.commitId);
        if (id !== "commit-a" && id !== "commit-b") {
          return { id, summary: "auto", changed_files: [] } as never;
        }
        if (!detailGates.has(id)) detailGates.set(id, deferred());
        return detailGates.get(id)!.promise as never;
      }
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");

    const rowA = { ...get(store).rows[0], id: "commit-a", summary: "commit-a" };
    const rowB = { ...rowA, id: "commit-b", summary: "B" };
    const selA = store.selectCommit(rowA, "/r/a");
    const selB = store.selectCommit(rowB, "/r/a");

    // A's details resolve LAST but must lose to B.
    detailGates.get("commit-a")!.resolve({ id: "commit-a", summary: "A", changed_files: [] });
    detailGates.get("commit-b")!.resolve({ id: "commit-b", summary: "B", changed_files: [] });
    await Promise.all([selA, selB]);

    expect(get(store).selectedCommitDetails?.summary).toBe("B");
  });

  it("keeps an evicted repo's in-flight load dead after pruning its ordering state", async () => {
    // evict() deletes the generation/selection entries for the path. That is
    // only safe because tokens come from store-wide monotonic counters: a
    // per-path counter reset to 1 would hand the fresh load the same token
    // the orphaned fetch holds, and the stale payload would win.
    const gates = [deferred<ReturnType<typeof payload>>(), deferred<ReturnType<typeof payload>>()];
    let graphCall = 0;
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        graphCall += 1;
        if (graphCall === 1) return gates[0].promise as never;
        return payload("fresh") as never;
      }
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, summary: "d", changed_files: [], total_additions: 0, total_deletions: 0 } as never;
      }
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/prune");
    const staleLoad = store.loadGraph("/r/prune");

    store.evict("/r/prune");
    store.showRepo("/r/prune");
    await store.loadGraph("/r/prune");
    expect(get(store).rows[0]?.id).toBe("fresh");

    // The pre-evict fetch resolves last; it must stay dead.
    gates[0].resolve(payload("stale"));
    await staleLoad;
    expect(get(store).rows[0]?.id).toBe("fresh");
  });

  it("surfaces backend read warnings in state and the diagnostics channel, once, named by repo", async () => {
    // Asserted on the injected diagnostics seam rather than by spying on
    // console.warn: the store used to do BOTH, so every warning was recorded
    // twice — and the console copy fired on every load, not only when the
    // warning set changed. Spying on the global console is also why that
    // duplication went unnoticed; this seam is the channel that matters.
    const warned: Array<[string, unknown]> = [];
    const consoleWarned: string[] = [];
    const originalWarn = console.warn;
    console.warn = (msg?: unknown) => {
      consoleWarned.push(String(msg));
    };
    try {
      const withWarnings = {
        ...payload("w"),
        refs: [],
        has_more: false,
        warnings: ["ref decorations unavailable: fatal: broken ref"],
      };
      const invoke: InvokeFn = async (cmd) => {
        if (cmd === "cmd_get_commit_graph") return withWarnings as never;
        if (cmd === "cmd_get_commit_details")
          return { id: "x", summary: "d", changed_files: [] } as never;
        if (cmd === "cmd_verify_commit_signature") return NO_SIGNATURE as never;
        throw new Error(cmd);
      };
      const store = createGraphStore({
        invoke,
        diagnostics: { warn: (source, detail) => warned.push([source, detail]) },
      });
      store.showRepo("/r/a");
      await store.loadGraph("/r/a");
      expect(get(store).warnings).toEqual([
        "ref decorations unavailable: fatal: broken ref",
      ]);
      expect(warned).toEqual([
        ["graph", "/r/a: ref decorations unavailable: fatal: broken ref"],
      ]);
      // A second load of the same warning set is not news, and must not add a
      // second breadcrumb through any channel.
      await store.loadGraph("/r/a");
      expect(warned).toHaveLength(1);
      expect(
        consoleWarned.filter((w) => w.includes("ref decorations unavailable")),
        "the graph warning must reach diagnostics only, never a second console channel"
      ).toEqual([]);
    } finally {
      console.warn = originalWarn;
    }
  });

  it("defaults warnings to empty for payloads without them", async () => {
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_get_commit_graph") return payload("p") as never;
      if (cmd === "cmd_get_commit_details")
        return { id: "x", summary: "d", changed_files: [] } as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    expect(get(store).warnings).toEqual([]);
  });
});

describe("graphStore payload signature", () => {
  const full = () => ({
    rows: [
      grow("a"),
      grow("b", { lane: 1, parent_ids: ["a"] }),
    ],
    head_id: "a",
    // Typed as the payload contract (RefDecoration) rather than left to local
    // inference: the "changes whenever rendered history changes" case adds a
    // tag ref, which the locally-inferred "local"-only literal type rejects.
    refs: [{ name: "main", kind: "local", commit_id: "a", is_head: true }] as RefDecoration[],
    has_more: true,
  });

  it("hashes each reload's rows once and never re-walks the cached page", async () => {
    // ft-0ff882a6: a reload used to hash the new payload AND re-derive the
    // cached page's signature from its rows — two walks over up to 100k rows
    // on every watcher refresh. Each row here counts reads of `summary`, which
    // the signature reads once per row.
    const ROWS = 50;
    const counted = (reads: { n: number }) =>
      Array.from({ length: ROWS }, (_, i) => {
        const row = grow(`c${i}`);
        const summary = row.summary;
        Object.defineProperty(row, "summary", {
          enumerable: true,
          get: () => {
            reads.n += 1;
            return summary;
          },
        });
        return row;
      });
    const first = { n: 0 };
    const second = { n: 0 };
    const pages = [counted(first), counted(second)];
    let call = 0;
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_get_commit_graph") return { rows: pages[call++], head_id: "c0" } as never;
      if (cmd === "cmd_get_commit_details") return { id: "c0", summary: "d", changed_files: [] } as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    const rowsAfterFirst = get(store).rows;

    first.n = 0;
    await store.loadGraph("/r/a");
    // The cached page is compared by its stored signature, not re-hashed.
    expect(first.n).toBe(0);
    // The new payload is hashed exactly once.
    expect(second.n).toBe(ROWS);
    // And the identical reload still short-circuits, keeping array identity.
    expect(get(store).rows).toBe(rowsAfterFirst);
  });

  it("is equal for structurally identical payloads with fresh identities", () => {
    expect(graphPayloadSignature(full())).toBe(graphPayloadSignature(full()));
  });

  it("changes whenever rendered history changes", () => {
    const base = graphPayloadSignature(full());
    const headMoved = full();
    headMoved.head_id = "b";
    expect(graphPayloadSignature(headMoved)).not.toBe(base);

    const grew = full();
    grew.rows = [...grew.rows, grow("c", { parent_ids: ["b"] })];
    expect(graphPayloadSignature(grew)).not.toBe(base);

    const refAdded = full();
    refAdded.refs = [...refAdded.refs, { name: "v1", kind: "tag", commit_id: "b", is_head: false } satisfies RefDecoration];
    expect(graphPayloadSignature(refAdded)).not.toBe(base);
  });

  it("changes when the pinned mainline moves, is renamed, or a row joins it", () => {
    // The straight column-0 rail is rendered state: a payload whose rows
    // are byte-identical except for which chain is pinned must repaint.
    const base = graphPayloadSignature(full());
    const anchored = { ...full(), mainline_id: "a", mainline_name: "main" };
    expect(graphPayloadSignature(anchored)).not.toBe(base);
    expect(graphPayloadSignature({ ...anchored })).toBe(graphPayloadSignature(anchored));

    const renamed = { ...anchored, mainline_name: "origin/main" };
    expect(graphPayloadSignature(renamed)).not.toBe(graphPayloadSignature(anchored));

    const moved = { ...anchored, mainline_id: "b" };
    expect(graphPayloadSignature(moved)).not.toBe(graphPayloadSignature(anchored));

    const rowJoined = full();
    rowJoined.rows = [{ ...rowJoined.rows[0], is_mainline: true }, rowJoined.rows[1]];
    expect(graphPayloadSignature(rowJoined)).not.toBe(base);

    // Absent and null spell the same "unnamed" mainline, as legacy payloads
    // omit the fields entirely.
    expect(graphPayloadSignature({ ...full(), mainline_id: null, mainline_name: null })).toBe(base);
  });
});

describe("graphStore mainline fields", () => {
  const details = { id: "a", summary: "d", changed_files: [] };

  it("carries the pinned mainline into state and back out of the cache", async () => {
    const anchored = {
      rows: [grow("a", { is_mainline: true }), grow("b", { lane: 1, parent_ids: ["a"] })],
      head_id: "b",
      refs: [],
      has_more: false,
      mainline_id: "a",
      mainline_name: "main",
    };
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_get_commit_graph") return anchored as never;
      if (cmd === "cmd_get_commit_details") return details as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    expect(get(store).mainlineId).toBe("a");
    expect(get(store).mainlineName).toBe("main");

    // Switching away and back serves the cached mainline, not a blank one.
    store.showRepo(null);
    expect(get(store).mainlineId).toBeNull();
    store.showRepo("/r/a");
    expect(get(store).mainlineId).toBe("a");
    expect(get(store).mainlineName).toBe("main");
  });

  it("normalizes a legacy payload without mainline fields to an unnamed mainline", async () => {
    const legacy = { rows: [grow("a")], head_id: "a", refs: [], has_more: false };
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_get_commit_graph") return legacy as never;
      if (cmd === "cmd_get_commit_details") return details as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    expect(get(store).mainlineId).toBeNull();
    expect(get(store).mainlineName).toBeNull();
  });
});

describe("graphStore background reload stability", () => {
  function clone<T>(value: T): T {
    return JSON.parse(JSON.stringify(value)) as T;
  }
  const payload = () => ({
    rows: [grow("a")],
    head_id: "a",
    refs: [{ name: "main", kind: "local" as const, commit_id: "a", is_head: true }],
    has_more: false,
  });
  const details: InvokeFn = async (_cmd, args) =>
    ({ id: args?.commitId, summary: "d", changed_files: [], total_additions: 0, total_deletions: 0 }) as never;
  const flushMicro = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

  it("an identical background reload emits nothing and preserves row identity", async () => {
    let graphCalls = 0;
    const slow = deferred<unknown>();
    const store = createGraphStore({
      invoke: async (cmd, args) => {
        if (cmd === "cmd_get_commit_graph") {
          graphCalls += 1;
          // Hold the SECOND load in flight to observe stale-while-revalidate.
          if (graphCalls === 2) return slow.promise as never;
          return clone(payload()) as never;
        }
        return details(cmd, args);
      },
    });
    store.showRepo("/r/hold");
    await store.loadGraph("/r/hold");
    const rowsBefore = get(store).rows;

    let emissions = 0;
    const unsub = store.subscribe(() => {
      emissions += 1;
    });
    await flushMicro(); // writable fires the subscriber once on subscribe
    const baseline = emissions;

    const reloading = store.loadGraph("/r/hold");
    await flushMicro();
    // Cached rows stay presented: no spinner flip, no subscriber churn.
    expect(get(store).isLoading).toBe(false);
    expect(emissions - baseline).toBe(0);

    slow.resolve(clone(payload()));
    await reloading;
    // Identical payload: still nothing, and row identities survive.
    expect(emissions - baseline).toBe(0);
    expect(get(store).rows).toBe(rowsBefore);
    unsub();
  });

  it("compares a reload against the signature stored with the cache entry", async () => {
    // The cached payload's signature is computed once, when the entry is set;
    // a reload must not re-serialize every cached row to compare against it.
    // A getter on a field only the signature reads counts serializations of
    // the FIRST payload's rows.
    let reads = 0;
    const counted = grow("a");
    const email = counted.author_email;
    Object.defineProperty(counted, "author_email", {
      enumerable: true,
      get: () => {
        reads += 1;
        return email;
      },
    });
    let graphCalls = 0;
    const store = createGraphStore({
      invoke: async (cmd, args) => {
        if (cmd === "cmd_get_commit_graph") {
          graphCalls += 1;
          return (graphCalls === 1 ? { ...payload(), rows: [counted] } : clone(payload())) as never;
        }
        return details(cmd, args);
      },
    });
    store.showRepo("/r/sig");
    await store.loadGraph("/r/sig");
    const rowsBefore = get(store).rows;
    const readsAfterFirst = reads;
    expect(readsAfterFirst).toBeGreaterThan(0);

    await store.loadGraph("/r/sig");
    await store.loadGraph("/r/sig");
    // Still recognized as identical (row identity survives) without touching
    // the cached rows again.
    expect(get(store).rows).toBe(rowsBefore);
    expect(reads).toBe(readsAfterFirst);
  });

  it("a genuinely changed payload still republishes", async () => {
    const firstPayload = {
      rows: [{ id: "a", summary: "a", author_name: "ada", timestamp: 1, lane: 0, parent_ids: [] }],
      head_id: "a",
      refs: [] as Array<{ name: string; kind: "local"; commit_id: string; is_head: boolean }>,
      has_more: false,
    };
    const secondPayload = {
      ...firstPayload,
      head_id: "new",
      rows: [
        { id: "new", summary: "n", author_name: "ada", timestamp: 2, lane: 0, parent_ids: ["a"] },
        ...firstPayload.rows,
      ],
    };
    let calls = 0;
    const store = createGraphStore({
      invoke: async (cmd, args) => {
        if (cmd === "cmd_get_commit_graph") {
          calls += 1;
          return clone(calls === 1 ? firstPayload : secondPayload) as never;
        }
        return details(cmd, args);
      },
    });
    store.showRepo("/r/move");
    await store.loadGraph("/r/move");
    const rowsBefore = get(store).rows;
    await store.loadGraph("/r/move");
    expect(get(store).rows).not.toBe(rowsBefore);
    expect(get(store).headId).toBe("new");
  });
});

describe("graphStore background load failure breadcrumb", () => {
  function makeInvoke(failPaths: Set<string>): InvokeFn {
    return async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        const path = String(args?.repoPath);
        if (failPaths.has(path)) throw new Error("index.lock held");
        return { rows: [], head_id: null } as never;
      }
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, summary: "d", changed_files: [] } as never;
      }
      throw new Error(cmd);
    };
  }

  it("leaves a diagnostics breadcrumb when a non-visible repo's load fails", async () => {
    const warnings: Array<{ source: string; detail: string }> = [];
    const store = createGraphStore({
      invoke: makeInvoke(new Set(["/r/broken-bg"])),
      diagnostics: {
        warn: (source, detail) => warnings.push({ source, detail: String(detail) }),
      },
    });
    // A different repo owns the pane; the failing load is pure background.
    store.showRepo("/r/watching");
    await store.loadGraph("/r/watching");
    await store.loadGraph("/r/broken-bg");

    expect(warnings).toHaveLength(1);
    expect(warnings[0].source).toBe("graph-load");
    expect(warnings[0].detail).toContain("/r/broken-bg");
    expect(warnings[0].detail).toContain("index.lock held");

    // The visible pane's state must be untouched by the invisible failure.
    expect(get(store).visiblePath).toBe("/r/watching");
    expect(get(store).error).toBe(null);
    expect(get(store).isLoading).toBe(false);
  });

  it("does not double-report a visible failure — the error banner is the breadcrumb", async () => {
    const warnings: Array<{ source: string; detail: string }> = [];
    const store = createGraphStore({
      invoke: makeInvoke(new Set(["/r/failed-visible"])),
      diagnostics: {
        warn: (source, detail) => warnings.push({ source, detail: String(detail) }),
      },
    });
    store.showRepo("/r/failed-visible");
    await store.loadGraph("/r/failed-visible");

    expect(warnings).toHaveLength(0);
    expect(get(store).error).toContain("index.lock held");
  });
});


describe("graphStore loadGraph query forwarding", () => {
  const details = { id: "a", summary: "d", changed_files: [], total_additions: 0, total_deletions: 0 };

  it("forwards every query to cmd_get_commit_graph in canonical form", async () => {
    // The backend owns the filter language (author, sha, type, text, path)
    // and rewrites history so filtered graphs stay connected; the client
    // only normalizes whitespace so the cache and the scheduler key agree.
    const forwarded: unknown[] = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        forwarded.push(args?.query);
        return payload("a") as never;
      }
      if (cmd === "cmd_get_commit_details") return details as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a", "author:ada");
    expect(forwarded).toEqual(["author:ada"]);
    await store.loadGraph("/r/a", "  path:src   fix:  ");
    expect(forwarded[1]).toBe("path:src fix:");
    await store.loadGraph("/r/a", "   ");
    expect(forwarded[2]).toBeNull();
  });

  it("shows the loading state while a different query or branch loads over cached rows", async () => {
    // Stale-while-revalidate is for reloads of the SAME view. When the rows
    // on screen answer a different query, the user just typed a filter and
    // must see it working; a silent row swap later reads as a broken filter.
    const gate = deferred<void>();
    let calls = 0;
    const invoke: InvokeFn = async (cmd) => {
      if (cmd === "cmd_get_commit_graph") {
        calls += 1;
        if (calls === 1) return payload("a") as never;
        await gate.promise;
        return payload("b") as never;
      }
      if (cmd === "cmd_get_commit_details") return details as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    expect(get(store).isLoading).toBe(false);

    const refine = store.loadGraph("/r/a", "author:ada");
    expect(get(store).isLoading).toBe(true);
    // The cached rows stay up while the filtered graph is fetched.
    expect(get(store).rows.map((r) => r.id)).toEqual(["a"]);
    gate.resolve();
    await refine;
    expect(get(store).isLoading).toBe(false);
    expect(get(store).rows.map((r) => r.id)).toEqual(["b"]);

    // A same-view background reload still never flashes the bar.
    const again = store.loadGraph("/r/a", "author:ada");
    expect(get(store).isLoading).toBe(false);
    await again;

    // Switching branches over cached rows is a different view too.
    const branch = store.loadGraph("/r/a", "author:ada", "dev");
    expect(get(store).isLoading).toBe(true);
    await branch;
    expect(get(store).isLoading).toBe(false);
  });
});


describe("graph ref scope", () => {
  /**
   * The scope decides which refs the backend walks, so two scopes answer the
   * same repository with different rows. Sending it is not optional: without
   * it every load would silently take the backend's default, and the setting
   * would appear to do nothing.
   */
  it("sends the current ref scope with every load", async () => {
    const seen: unknown[] = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        seen.push(args?.refScope);
        return payload("a") as never;
      }
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, changed_files: [] } as never;
      }
      throw new Error(cmd);
    };
    let scope: "named" | "all" = "named";
    const store = createGraphStore({ invoke, refScope: () => scope });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    scope = "all";
    await store.loadGraph("/r/a");
    expect(seen).toEqual(["named", "all"]);
  });

  /**
   * A scope change is a different question, not a background refresh of the
   * same one. The store shows the loading state for a view it has no answer
   * for yet — the user just changed what is being asked, and must see it
   * working rather than get a silent row swap half a second later. Without
   * the scope in the cache key this reads as a plain reload and the graph
   * sits on the old scope's lanes with no indication.
   */
  it("shows the loading state while a scope change is in flight", async () => {
    const slow = deferred<ReturnType<typeof payload>>();
    let scope: "named" | "all" = "named";
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return scope === "named" ? (payload("a") as never) : (slow.promise as never);
      }
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, changed_files: [] } as never;
      }
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke, refScope: () => scope });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    expect(get(store).isLoading).toBe(false);

    scope = "all";
    const pending = store.loadGraph("/r/a");
    expect(get(store).isLoading).toBe(true);

    slow.resolve(payload("b"));
    await pending;
    expect(get(store).isLoading).toBe(false);
    expect(get(store).rows.map((r) => r.id)).toEqual(["b"]);
  });
});

describe("graph warning breadcrumbs", () => {
  function storeWith(warnings: () => string[]) {
    const warned: string[] = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return { ...payload("a"), warnings: warnings() } as never;
      }
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, changed_files: [] } as never;
      }
      if (cmd === "cmd_verify_commit_signature") return NO_SIGNATURE as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({
      invoke,
      diagnostics: { warn: (_source, detail) => void warned.push(String(detail)) },
    });
    return { store, warned };
  }

  /**
   * A repository whose refs sit outside the walked scope reports the same
   * sentence on every load, and the watcher reloads on every settled write.
   * The diagnostics ring coalesces identical CONSECUTIVE entries, so one
   * persistent warning is fine — but two alternate, each displacing the other
   * as newest, and the ring fills with the same pair forever.
   */
  it("logs a persistent warning set once, not on every reload", async () => {
    const { store, warned } = storeWith(() => [
      "36 commit(s) ... are not drawn",
      "Ref labels are capped for this repository",
    ]);
    store.showRepo("/r/a");
    for (let i = 0; i < 5; i += 1) await store.loadGraph("/r/a");
    expect(warned).toHaveLength(2);
  });

  /**
   * The rows are byte-identical across these loads; only the warning set
   * moves. Warnings are not part of the rendered-history signature, so the
   * identical-payload short-circuit used to return before they were reported
   * — a degradation that appeared while history stood still (a ref listing
   * starting to fail, a namespace starting to hide commits) was never logged
   * at all. Whether history changed and whether the load degraded are two
   * different questions.
   */
  it("logs again as soon as the set actually changes", async () => {
    let current = ["first degradation"];
    const { store, warned } = storeWith(() => current);
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    await store.loadGraph("/r/a");
    expect(warned).toEqual(["/r/a: first degradation"]);

    current = ["first degradation", "second degradation"];
    await store.loadGraph("/r/a");
    expect(warned).toEqual([
      "/r/a: first degradation",
      "/r/a: first degradation",
      "/r/a: second degradation",
    ]);
  });

  /** A degradation that clears and returns must be reported again. */
  it("re-reports a warning that went away and came back", async () => {
    let current: string[] = ["flaky degradation"];
    const { store, warned } = storeWith(() => current);
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    current = [];
    await store.loadGraph("/r/a");
    current = ["flaky degradation"];
    await store.loadGraph("/r/a");
    expect(warned).toEqual(["/r/a: flaky degradation", "/r/a: flaky degradation"]);
  });
});

describe("graphStore signature verification", () => {
  const check = { signature: "ssh", status: "none", key: "", signer: "" } as const;

  async function selecting(verify: (commitId: string) => Promise<unknown>, log: string[] = []) {
    const invoke: InvokeFn = async (cmd, args) => {
      log.push(cmd);
      if (cmd === "cmd_get_commit_graph") return payload("c1") as never;
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, summary: "s", changed_files: [] } as never;
      }
      if (cmd === "cmd_verify_commit_signature") return verify(String(args?.commitId)) as never;
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    const row = { ...get(store).rows[0], id: "c1" };
    return { store, row, log };
  }

  it("shows the details before the verifier answers, then attaches the verdict", async () => {
    const gate = deferred<typeof check>();
    const { store, row, log } = await selecting(() => gate.promise);
    await store.selectCommit(row, "/r/a");
    // The details are in place while the verification is still running.
    expect(get(store).selectedCommitDetails?.summary).toBe("s");
    expect(get(store).selectedCommitDetails?.signature_check).toBeUndefined();
    gate.resolve(check);
    await Promise.resolve();
    await Promise.resolve();
    expect(get(store).selectedCommitDetails?.signature_check).toEqual(check);
    // One verification per details fetch, never one per render or publish.
    const count = (name: string) => log.filter((cmd) => cmd === name).length;
    expect(count("cmd_verify_commit_signature")).toBe(count("cmd_get_commit_details"));
  });

  it("records a verification that could not run as not checked, never as unsigned", async () => {
    const { store, row } = await selecting(async () => {
      throw new Error("signing program timed out");
    });
    await store.selectCommit(row, "/r/a");
    await Promise.resolve();
    await Promise.resolve();
    expect(get(store).selectedCommitDetails?.signature_check).toBeNull();
  });

  it("treats a reply with no verdict in it as a check that did not happen, not as pending", async () => {
    const { store, row } = await selecting(async () => undefined);
    await store.selectCommit(row, "/r/a");
    await Promise.resolve();
    await Promise.resolve();
    expect(get(store).selectedCommitDetails?.signature_check).toBeNull();
  });

  it("drops a verdict that arrives after another commit was selected", async () => {
    const slow = deferred<typeof check>();
    const { store, row } = await selecting((id) =>
      id === "c1" ? slow.promise : new Promise(() => {})
    );
    await store.selectCommit(row, "/r/a");
    await store.selectCommit({ ...row, id: "c2" }, "/r/a");
    slow.resolve(check);
    await Promise.resolve();
    await Promise.resolve();
    expect(get(store).selectedCommitDetails?.id).toBe("c2");
    expect(get(store).selectedCommitDetails?.signature_check).toBeUndefined();
  });
});

describe("graphStore signature verification, rapid selection", () => {
  type Check = { signature: string; status: string; key: string; signer: string };
  const verdict = (status: string): Check => ({ signature: "pgp", status, key: "", signer: "" });
  const flush = async () => {
    for (let i = 0; i < 6; i++) await Promise.resolve();
  };

  async function harness() {
    const pending: Array<{ id: string; gate: ReturnType<typeof deferred<Check>> }> = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") return payload("c1") as never;
      if (cmd === "cmd_get_commit_details") {
        return { id: args?.commitId, summary: "s", changed_files: [] } as never;
      }
      if (cmd === "cmd_verify_commit_signature") {
        const gate = deferred<Check>();
        pending.push({ id: String(args?.commitId), gate });
        return gate.promise as never;
      }
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    const row = { ...get(store).rows[0], id: "c1" };
    // loadGraph may already have selected a commit: start from a clean slate.
    await flush();
    pending.splice(0, pending.length);
    return { store, row, pending };
  }

  it("A, B, A: only the last selection's own verdict lands, in any resolution order", async () => {
    const { store, row, pending } = await harness();
    await store.selectCommit(row, "/r/a");
    await store.selectCommit({ ...row, id: "c2" }, "/r/a");
    await store.selectCommit(row, "/r/a");
    await flush();
    expect(pending.map((p) => p.id)).toEqual(["c1", "c2", "c1"]);

    // The stale first verification of c1 answers before the current one.
    pending[0].gate.resolve(verdict("bad"));
    await flush();
    expect(get(store).selectedCommitDetails?.id).toBe("c1");
    expect(get(store).selectedCommitDetails?.signature_check).toBeUndefined();

    pending[1].gate.resolve(verdict("none"));
    await flush();
    expect(get(store).selectedCommitDetails?.signature_check).toBeUndefined();

    pending[2].gate.resolve(verdict("good"));
    await flush();
    expect(get(store).selectedCommitDetails?.signature_check).toEqual(verdict("good"));
  });

  it("a verification that rejects after the selection moved on does not blank the new commit's verdict", async () => {
    const { store, row, pending } = await harness();
    await store.selectCommit(row, "/r/a");
    await store.selectCommit({ ...row, id: "c2" }, "/r/a");
    await flush();
    pending[1].gate.resolve(verdict("good"));
    await flush();
    pending[0].gate.promise.catch(() => {});
    pending[0].gate.resolve(undefined as never);
    await flush();
    expect(get(store).selectedCommitDetails?.id).toBe("c2");
    expect(get(store).selectedCommitDetails?.signature_check).toEqual(verdict("good"));
  });

  it("deselecting while a verification runs drops its verdict", async () => {
    const { store, row, pending } = await harness();
    await store.selectCommit(row, "/r/a");
    await flush();
    await store.selectCommit(null as never, "/r/a");
    pending[0].gate.resolve(verdict("good"));
    await flush();
    expect(get(store).selectedCommit).toBeNull();
    expect(get(store).selectedCommitDetails?.signature_check).toBeUndefined();
  });
});

describe("graphStore signature label when the details never load", () => {
  /**
   * The pane labels with `signatureLabel(details?.signature_check)`, and when
   * the details fetch fails `details` stays null, so the label is the one for
   * "still running" for ever: no verification was ever started.
   */
  it("a failed details fetch must not leave the signature label at 'Checking signature…'", async () => {
    const { signatureLabel } = await import("../../format");
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") return payload("c1") as never;
      if (cmd === "cmd_get_commit_details") throw new Error(`no details for ${String(args?.commitId)}`);
      if (cmd === "cmd_verify_commit_signature") throw new Error("never asked");
      throw new Error(cmd);
    };
    const store = createGraphStore({ invoke });
    store.showRepo("/r/a");
    await store.loadGraph("/r/a");
    const row = { ...get(store).rows[0], id: "c1" };
    await store.selectCommit(row, "/r/a");
    for (let i = 0; i < 6; i++) await Promise.resolve();
    const details = get(store).selectedCommitDetails;
    expect(details?.id === "c1" ? details : null).toBeNull();
    expect(signatureLabel(details?.signature_check).text).not.toBe("Checking signature…");
  });
});

describe("graphStore batched commit refs", () => {
  const details = { id: "c0", summary: "d", changed_files: [], total_additions: 0, total_deletions: 0 };
  const flush = async () => {
    for (let i = 0; i < 6; i++) await Promise.resolve();
  };

  it("prefetches initial viewport refs when refs_batched is true and skips already-fetched ids", async () => {
    const refBatches: Array<{ commitIds: string[]; refScope: unknown; perCommitCap: unknown }> = [];
    const rows = Array.from({ length: 70 }, (_, i) => grow(`c${i}`));
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return {
          rows,
          head_id: "c0",
          refs: [],
          has_more: false,
          graph_token: "tok-1",
          refs_batched: true,
        } as never;
      }
      if (cmd === "cmd_get_commit_refs") {
        const ids = (args?.commitIds as string[]) ?? [];
        refBatches.push({
          commitIds: [...ids],
          refScope: args?.refScope,
          perCommitCap: args?.perCommitCap,
        });
        return {
          commits: ids.map((id) => ({
            commit_id: id,
            refs: id === "c0"
              ? [{ name: "main", kind: "local", commit_id: "c0", is_head: true }]
              : id === "c65"
                ? [{ name: "v1.0", kind: "tag", commit_id: "c65", is_head: false }]
                : [],
            overflow_count: id === "c0" ? 2 : 0,
          })),
        } as never;
      }
      if (cmd === "cmd_get_commit_details") return details as never;
      throw new Error(cmd);
    };

    const store = createGraphStore({ invoke, refScope: () => "named", refBatchDelayMs: 0 });
    store.showRepo("/r/batched");
    await store.loadGraph("/r/batched");
    await flush();

    // Initial viewport prefetch covers the first 60 rows immediately.
    expect(refBatches).toHaveLength(1);
    expect(refBatches[0].commitIds).toHaveLength(60);
    expect(refBatches[0].refScope).toBe("named");
    expect(get(store).refsByCommit.get("c0")?.map((r) => r.name)).toEqual(["main"]);
    expect(get(store).refOverflowByCommit.get("c0")).toBe(2);

    // Asking for already-fetched rows issues no extra IPC.
    store.requestVisibleRefs("/r/batched", ["c0", "c1", "c2"]);
    await new Promise((r) => setTimeout(r, 10));
    expect(refBatches).toHaveLength(1);

    // Scrolling to uncached rows fetches only the missing ids.
    store.requestVisibleRefs("/r/batched", ["c59", "c65", "c66"]);
    await new Promise((r) => setTimeout(r, 10));
    await flush();
    expect(refBatches).toHaveLength(2);
    expect(refBatches[1].commitIds).toEqual(["c65", "c66"]);
    expect(get(store).refsByCommit.get("c65")?.map((r) => r.name)).toEqual(["v1.0"]);
  });

  it("requestAllRefsForCommit fetches uncapped refs (perCommitCap: 0) and clears overflow", async () => {
    const refCalls: Array<{ commitIds: string[]; perCommitCap: unknown }> = [];
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return {
          rows: [grow("c0")],
          head_id: "c0",
          refs: [],
          has_more: false,
          graph_token: "tok-1",
          refs_batched: true,
        } as never;
      }
      if (cmd === "cmd_get_commit_refs") {
        const cap = args?.perCommitCap;
        refCalls.push({ commitIds: [...((args?.commitIds as string[]) ?? [])], perCommitCap: cap });
        if (cap === 0) {
          return {
            commits: [
              {
                commit_id: "c0",
                refs: [
                  { name: "main", kind: "local", commit_id: "c0", is_head: true },
                  { name: "v1", kind: "tag", commit_id: "c0", is_head: false },
                  { name: "v2", kind: "tag", commit_id: "c0", is_head: false },
                ],
                overflow_count: 0,
              },
            ],
          } as never;
        }
        return {
          commits: [
            {
              commit_id: "c0",
              refs: [{ name: "main", kind: "local", commit_id: "c0", is_head: true }],
              overflow_count: 2,
            },
          ],
        } as never;
      }
      if (cmd === "cmd_get_commit_details") return details as never;
      throw new Error(cmd);
    };

    const store = createGraphStore({ invoke, refBatchDelayMs: 0 });
    store.showRepo("/r/overflow");
    await store.loadGraph("/r/overflow");
    await flush();
    expect(get(store).refOverflowByCommit.get("c0")).toBe(2);

    await store.requestAllRefsForCommit("/r/overflow", "c0");
    expect(refCalls.at(-1)).toEqual({ commitIds: ["c0"], perCommitCap: 0 });
    expect(get(store).refsByCommit.get("c0")?.map((r) => r.name)).toEqual(["main", "v1", "v2"]);
    expect(get(store).refOverflowByCommit.has("c0")).toBe(false);
  });

  it("drops stale cmd_get_commit_refs responses after reload or repo eviction", async () => {
    const staleGate = deferred<unknown>();
    let refCall = 0;
    const invoke: InvokeFn = async (cmd, args) => {
      if (cmd === "cmd_get_commit_graph") {
        return {
          rows: [grow("c0")],
          head_id: "c0",
          refs: [],
          has_more: false,
          graph_token: refCall === 0 ? "tok-1" : "tok-2",
          refs_batched: true,
        } as never;
      }
      if (cmd === "cmd_get_commit_refs") {
        refCall += 1;
        if (refCall === 1) return staleGate.promise as never;
        return {
          commits: [
            {
              commit_id: "c0",
              refs: [{ name: "fresh-branch", kind: "local", commit_id: "c0", is_head: true }],
              overflow_count: 0,
            },
          ],
        } as never;
      }
      if (cmd === "cmd_get_commit_details") return details as never;
      throw new Error(cmd);
    };

    const store = createGraphStore({ invoke, refBatchDelayMs: 0 });
    store.showRepo("/r/stale");
    await store.loadGraph("/r/stale");

    // Evict and reload before the first ref batch resolves.
    store.evict("/r/stale");
    store.showRepo("/r/stale");
    await store.loadGraph("/r/stale");
    await flush();
    expect(get(store).refsByCommit.get("c0")?.map((r) => r.name)).toEqual(["fresh-branch"]);

    // Now the stale first batch resolves; generation guard must ignore it.
    staleGate.resolve({
      commits: [
        {
          commit_id: "c0",
          refs: [{ name: "stale-branch", kind: "local", commit_id: "c0", is_head: true }],
          overflow_count: 0,
        },
      ],
    });
    await flush();
    expect(get(store).refsByCommit.get("c0")?.map((r) => r.name)).toEqual(["fresh-branch"]);
  });
});
