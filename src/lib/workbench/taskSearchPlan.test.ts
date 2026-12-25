// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { Page, TaskCard } from "./client";
import { parseTaskQuery } from "./taskQuery";
import { bucketByStatus, canLoadMore, candidatesComplete, describeSearch, MAX_CANDIDATES, mergeCandidates, planSearch, readAllCandidates, reloadCandidates, retextCandidates, serverWords, storeCredited, textMatched, storeText, storeWords } from "./taskSearchPlan";

const repos = [
  { id: "r1", name: "GitPulse", identity_key: "local:/Users/me/code/GitPulse/.git" },
  { id: "r2", name: "Manvi", identity_key: "github.com/acme/manvi" },
  { id: "r3", name: "manvi-docs", identity_key: "github.com/acme/manvi-docs" },
];
const plan = (text: string, scope: Parameters<typeof planSearch>[0] = { kind: "global" }, complete = true) =>
  planSearch(scope, parseTaskQuery(text), repos, complete);
function card(id: string, over: Partial<TaskCard> = {}): TaskCard {
  return {
    id, revision: 1, updated_at: 1, title: id, kind: "task", status: "backlog", priority: 2, severity: null, owner: null,
    due_at: null, labels: [], repository_ids: ["r1"], primary_repository_id: "r1", home_workspace_id: null, position: 1,
    archived: false, completed_at: null, ...over,
  };
}
const page = (items: TaskCard[], total: number, cursor: string | null = null): Page<TaskCard> => ({ items, total, shown: items.length, has_more: cursor !== null, next_cursor: cursor });

describe("serverWords", () => {
  const words = (text: string) => serverWords(parseTaskQuery(text));
  it("sends the longest required words, most selective first, each trimmed to the prefix its forms share", () => {
    expect(words("fix login crash")).toEqual({ words: ["login", "crash", "fix"], phrase: false });
    expect(words("upgrade dependencies").words).toEqual(["dependenc", "upgrade"]);
    expect(words("kernel segfault scheduler deadlock panic").words).toEqual(["schedul", "segfault", "deadlock"]);
  });

  it("sends a word once, not again as the prefix of another", () => {
    expect(words("test tests testing").words).toEqual(["test"]);
  });

  it("sends a phrase's words only without a required word, and says so", () => {
    expect(words('"memory leak"')).toEqual({ words: ["memory", "leak"], phrase: true });
    expect(words('"memory leak" crash')).toEqual({ words: ["crash"], phrase: false });
  });

  it("does not send a word only one side of an OR needs, nor a filter", () => {
    expect(words("login OR signin").words).toEqual([]);
    expect(words("label:ui").words).toEqual([]);
    expect(words("a").words).toEqual([]);
    expect(words("-crash").words).toEqual([]);
  });
});

describe("storeWords", () => {
  it("leaves stopwords out and trims each word to its stem, so the store's AND cannot demand them", () => {
    expect(storeWords(parseTaskQuery("crash in the login"))).toEqual(["crash", "login"]);
    expect(storeText(parseTaskQuery("upgrade dependencies"))).toBe("upgrade dependenc");
    expect(storeText(parseTaskQuery("Café is:bug"))).toBe("cafe");
  });

  it("keeps stopwords when they are all there is, and sends phrase words but never an OR side or an exclusion", () => {
    expect(storeText(parseTaskQuery("the"))).toBe("the");
    expect(storeText(parseTaskQuery('"sign in" crash'))).toBe("sign crash");
    expect(storeText(parseTaskQuery("login OR signin crash -flaky"))).toBe("crash");
  });

  it("splits as the store does, keeping a camel-case word whole", () => {
    // One prefix of the store's one token "getuser", not "get" AND "user", which it does not hold.
    expect(storeWords(parseTaskQuery("getUser fails"))).toEqual(["getus", "fail"]);
  });

  it("credits the ranking words of everything sent, stopwords aside", () => {
    expect([...storeCredited(parseTaskQuery("crash in the getUser"))]).toEqual(["crash", "get", "user"]);
    expect([...storeCredited(parseTaskQuery("the"))]).toEqual(["the"]);
  });
});

describe("planSearch", () => {
  it("browses with nothing to search or filter by, and searches with a word, a filter or a Filters choice", () => {
    expect(plan("").mode).toBe("browse");
    expect(plan("priority:huge").mode).toBe("browse");
    expect(plan("login crash")).toMatchObject({ mode: "search", scope: { kind: "global" }, words: ["login", "crash"] });
    expect(plan("is:bug")).toMatchObject({ mode: "search", words: [] });
    expect(plan("priority:high").mode).toBe("search");
  });

  it("only refetches when the scope, the server words or a narrowing changes", () => {
    const a = plan("login crash");
    expect(plan("login crash label:ui -flaky").key).toBe(a.key);
    expect(plan("crash login").key).toBe(a.key);
    expect(plan("authentication crash").key).not.toBe(a.key);
    expect(plan("authentication crash").broadKey).toBe(a.broadKey);
  });

  it("keeps the broad read across word changes on the same scope", () => {
    const a = plan("login");
    expect(plan("authentication").broadKey).toBe(a.broadKey);
    expect(plan("authentication").key).not.toBe(a.key);
    expect(plan("login repo:gitpulse").broadKey).not.toBe(a.broadKey);
  });

  it("narrows the global board to one unambiguous repository", () => {
    expect(plan("repo:gitpulse").scope).toEqual({ kind: "repository", id: "r1" });
    expect(plan("repo:r1").scope).toEqual({ kind: "repository", id: "r1" });
    // "manvi" names two repositories; ambiguous stays global and filters locally.
    expect(plan("repo:manvi").scope).toEqual({ kind: "global" });
    expect(plan("repo:gitpulse,manvi-docs").scope).toEqual({ kind: "global" });
    expect(plan("repo:gitpulse repo:manvi-docs").scope).toEqual({ kind: "global" });
    expect(plan("-repo:gitpulse").scope).toEqual({ kind: "global" });
    expect(plan("repo:gitpulse", { kind: "workspace", id: "w" }).scope).toEqual({ kind: "workspace", id: "w" });
    // A catalog still paging could hold a second repository that answers.
    expect(plan("repo:gitpulse", { kind: "global" }, false).scope).toEqual({ kind: "global" });
  });

  it("narrows to the repository the Filters bar's select writes by id, even while the catalog pages", () => {
    expect(plan("repo:r2").scope).toEqual({ kind: "repository", id: "r2" });
    expect(plan("repo:r2", { kind: "global" }, false).scope).toEqual({ kind: "repository", id: "r2" });
    expect(plan("repo:r2", { kind: "repository", id: "r1" }).scope).toEqual({ kind: "repository", id: "r1" });
  });
});

describe("candidates", () => {
  it("merges pages in board order without duplicates and records description hits", () => {
    const first = mergeCandidates(null, page([card("b", { position: 2 }), card("a", { position: 1 })], 5, "c1"), { login: page([card("z", { position: 9 })], 1) });
    expect(first.cards.map((c) => c.id)).toEqual(["a", "b", "z"]);
    expect([...first.textHits.get("login") ?? []]).toEqual(["z"]);
    expect(textMatched(first, "z", "login")).toBe(true);
    expect(textMatched(first, "z", "logins")).toBe(true);
    expect(textMatched(first, "z", "crash")).toBe(false);
    expect(textMatched(first, "a", "login")).toBe(false);
    expect(candidatesComplete(first)).toBe(false);
    expect(canLoadMore(first)).toBe(true);
    const second = mergeCandidates(first, page([card("z", { position: 9 }), card("c", { position: 3 })], 5));
    expect(second.cards.map((c) => c.id)).toEqual(["a", "b", "c", "z"]);
    expect(second.broad).toEqual({ total: 5, loaded: 4, cursor: null });
    expect(second.text).toEqual({ login: { total: 1, loaded: 1, cursor: null } });
    expect(candidatesComplete(second)).toBe(true);
    expect(canLoadMore(second)).toBe(false);
  });

  it("asks only for the new word on a retext, keeping the scope's tasks and dropping what the old word alone found", async () => {
    const set = mergeCandidates(null, page([card("a"), card("b", { position: 2 })], 900, "c2"), {
      old: page([card("old", { position: 5 }), card("b", { position: 2 })], 2),
      kept: page([card("still", { position: 6 })], 30, "k2"),
    });
    const reads: [string, string | undefined][] = [];
    const next = await retextCandidates(set, ["kept", "auth"], async (query, cursor) => {
      reads.push([query, cursor]);
      return page([card("new", { position: 7 })], 40, "t2");
    });
    expect(reads).toEqual([["auth", undefined]]);
    expect(next.cards.map((c) => c.id)).toEqual(["a", "b", "still", "new"]);
    expect(next.broad).toEqual(set.broad);
    expect(next.text).toEqual({ kept: { total: 30, loaded: 1, cursor: "k2" }, auth: { total: 40, loaded: 1, cursor: "t2" } });
    expect([...next.textHits.keys()]).toEqual(["kept", "auth"]);
    const none = await retextCandidates(set, [], async () => { throw new Error("no read without a word"); });
    expect(none.cards.map((c) => c.id)).toEqual(["a", "b"]);
    expect(none.text).toEqual({});
  });

  it("stops offering more at the candidate ceiling", () => {
    const many = Array.from({ length: MAX_CANDIDATES }, (_, i) => card(`t${i}`, { position: i }));
    expect(canLoadMore(mergeCandidates(null, page(many, MAX_CANDIDATES + 10, "more")))).toBe(false);
  });

  it("buckets candidates into every column", () => {
    const columns = bucketByStatus([card("a", { status: "done" }), card("b", { status: "backlog" })]);
    expect(Object.keys(columns)).toEqual(["backlog", "ready", "in_progress", "review", "done"]);
    expect(columns.done).toEqual({ items: [expect.objectContaining({ id: "a" })], total: 1, shown: 1, has_more: false, next_cursor: null });
  });
});

/**
 * dc-store's `items.list` over `tasks`: board order, an offset cursor, at most
 * `cap` rows a page (the store's 200, or fewer under its byte budget).
 * `inFlight` peaks at how many reads of one query ran at once.
 */
function store(tasks: TaskCard[], cap = 200) {
  const calls: { query: string; cursor: string | undefined }[] = [];
  const running = new Map<string, number>(), inFlight = new Map<string, number>();
  const read = async (query: string, cursor: string | undefined): Promise<Page<TaskCard>> => {
    calls.push({ query, cursor });
    running.set(query, (running.get(query) ?? 0) + 1);
    inFlight.set(query, Math.max(inFlight.get(query) ?? 0, running.get(query) ?? 0));
    await Promise.resolve();
    running.set(query, (running.get(query) ?? 1) - 1);
    const matching = tasks.filter((task) => !query || task.title.includes(query));
    const start = Number(cursor ?? 0), items = matching.slice(start, start + cap), end = start + items.length;
    return page(items, matching.length, end < matching.length ? String(end) : null);
  };
  return { read, calls, inFlight };
}
const tasks = (n: number) => Array.from({ length: n }, (_, i) => card(`t${String(i).padStart(4, "0")}`, { position: i, title: i % 7 ? `task ${i}` : `login ${i}` }));

describe("loading every candidate", () => {
  it("reads every page in order, one request per source at a time, and shows each as it lands", async () => {
    const fake = store(tasks(450));
    const first = await reloadCandidates(fake.read, ["login"], null);
    expect(first.broad).toEqual({ total: 450, loaded: 200, cursor: "200" });
    const seen: number[] = [];
    const all = await readAllCandidates(first, ["login"], fake.read, (next) => { seen.push(next.broad.loaded); return true; });
    expect(seen).toEqual([400, 450]);
    expect(candidatesComplete(all)).toBe(true);
    expect(all.cards).toHaveLength(450);
    expect(all.cards.map((c) => c.position)).toEqual([...Array(450).keys()]);
    expect(all.text).toEqual({ login: { total: 65, loaded: 65, cursor: null } });
    expect(fake.calls.filter((c) => c.query === "").map((c) => c.cursor)).toEqual([undefined, "200", "400"]);
    expect(Math.max(...fake.inFlight.values())).toBe(1);
  });

  it("follows a store that returns short pages", async () => {
    const fake = store(tasks(45), 10);
    const all = await readAllCandidates(await reloadCandidates(fake.read, [], null), [], fake.read, () => true);
    expect(all.broad).toEqual({ total: 45, loaded: 45, cursor: null });
  });

  it("stops at the candidate ceiling, and when the reader stops it", async () => {
    const fake = store(tasks(MAX_CANDIDATES + 500));
    const capped = await readAllCandidates(await reloadCandidates(fake.read, [], null), [], fake.read, () => true);
    expect(capped.cards).toHaveLength(MAX_CANDIDATES);
    expect(canLoadMore(capped)).toBe(false);
    expect(candidatesComplete(capped)).toBe(false);
    let pages = 0;
    const stopped = await readAllCandidates(await reloadCandidates(fake.read, [], null), [], fake.read, () => ++pages < 2);
    expect(stopped.broad.loaded).toBe(600);
  });

  it("ends when a store's cursor stops advancing", async () => {
    let reads = 0;
    const stuck = async (): Promise<Page<TaskCard>> => { reads++; return page([card(`s${reads}`)], 10_000, "same"); };
    const set = mergeCandidates(null, page([card("a")], 10_000, "same"));
    await readAllCandidates(set, [], stuck, () => true);
    expect(reads).toBe(1);
  });

  it("re-reads on refresh as far as was loaded, not one page", async () => {
    const fake = store(tasks(450));
    const all = await readAllCandidates(await reloadCandidates(fake.read, ["login"], null), ["login"], fake.read, () => true);
    const again = await reloadCandidates(fake.read, ["login"], all);
    expect(again.broad).toEqual({ total: 450, loaded: 450, cursor: null });
    expect(again.cards).toHaveLength(450);
    expect(again.text).toEqual(all.text);
    expect((await reloadCandidates(fake.read, [], null)).broad.loaded).toBe(200);
  });
});

describe("describeSearch", () => {
  const complete = mergeCandidates(null, page([card("a")], 1), { login: page([], 0) });
  const partial = mergeCandidates(null, page([card("a")], 900, "next"));

  it("states a complete answer plainly", () => {
    expect(describeSearch({ matched: 1, set: complete, words: ["login"], relaxed: false, ranked: true })).toBe(
      "1 match in all 1 task · descriptions searched for “login…” (0) · ranked by title, labels, type, owner and repository, with word forms, related words and close spellings",
    );
  });

  it("never lets a partial answer read as complete", () => {
    const text = describeSearch({ matched: 0, set: partial, words: [], relaxed: false, ranked: false });
    expect(text).toContain("1 of 900 tasks");
    expect(text).toContain("more may match");
  });

  it("names each word's read, and says a phrase's reads find titles, not descriptions", () => {
    const two = mergeCandidates(null, page([card("a")], 1), { segfault: page([card("a")], 1), kernel: page([], 300, "k") });
    expect(describeSearch({ matched: 1, set: two, words: ["segfault", "kernel"], relaxed: false, ranked: false }))
      .toContain("descriptions searched for “segfault…” (1), “kernel…” (0 of 300)");
    expect(describeSearch({ matched: 1, set: two, words: ["segfault"], phraseWords: true, relaxed: false, ranked: false }))
      .toContain("titles past the loaded tasks searched for “segfault…”");
  });

  it("says when results only match some of the words", () => {
    expect(describeSearch({ matched: 2, set: complete, words: [], relaxed: true, ranked: true })).toContain("no task has every word");
  });
});
