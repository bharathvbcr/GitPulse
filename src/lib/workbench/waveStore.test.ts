// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import type { Task, TaskCard, TaskDraft, TaskStatus } from "./client";
import { readFileSync } from "node:fs";
import { DISCOVERY_PAGES, WAVE_LABEL_PREFIX, WAVE_MARK, clearUnreadable, createWavePersister, decodeWave, encodeWave, endWave, findActiveWave, waveLabel, type WaveTaskApi } from "./waveStore";
import { stoppedWave, type WaveMember, type WaveRecord } from "./waveLaunch";

const member = (taskId: string, phase: WaveMember["phase"] = "running"): WaveMember => ({ taskId, title: `T ${taskId}`, phase, runId: `run-${taskId}`, requestId: `req-${taskId}`, cwd: `/wt/${taskId}`, head: null, detail: "", startedAt: 5 });
const record = (patch: Partial<WaveRecord> = {}): WaveRecord => ({ v: 1, id: "w1", repositoryId: "r", n: 3, batchesLeft: 1, batch: 1, state: "running", members: [member("a"), member("b")], attempted: ["a", "b"], note: "", seq: 4, ...patch });

/** An in-memory board: cards by id, each with a revision; a conflict hook can move a card under a write. */
function board(statusOf: Record<string, TaskStatus> = {}) {
  const tasks = new Map<string, Task>();
  const saves: string[] = [];
  const api: WaveTaskApi & { conflictOnce?: string } = {
    getTask: async (id) => { const t = tasks.get(id); if (!t) throw new Error(`no ${id}`); return structuredClone(t); },
    saveTask: async (id, revision, draft: TaskDraft) => {
      const t = tasks.get(id)!;
      if (api.conflictOnce === id) { api.conflictOnce = undefined; t.revision += 1; throw new Error("revision_conflict"); }
      if (t.revision !== revision) throw new Error("revision_conflict");
      const next = { ...t, ...draft, id, revision: revision + 1 } as Task;
      tasks.set(id, next); saves.push(id);
      return next;
    },
    listCards: async (status, cursor) => {
      const all = [...tasks.values()].filter((t) => (statusOf[t.id] ?? "in_progress") === status).map((t) => t as TaskCard);
      const start = cursor ? Number(cursor) : 0;
      const items = all.slice(start, start + 2);
      return { items, has_more: start + 2 < all.length, next_cursor: start + 2 < all.length ? String(start + 2) : null };
    },
  };
  const add = (id: string, extra: Partial<Task> = {}) => tasks.set(id, { id, revision: 1, title: id, labels: [], logs: "", status: statusOf[id] ?? "in_progress", ...extra } as unknown as Task);
  return { api, tasks, add, saves };
}

describe("record codec: the merge gate", () => {
  it("round-trips verifying_merge with where the merge landed, and the priority filter", () => {
    const r = record({ maxPriority: 1, members: [{ ...member("a", "verifying_merge"), mergeBefore: "b".repeat(40), mergeAfter: "c".repeat(40) }] });
    expect(decodeWave(encodeWave(r))).toEqual(r);
  });

  it("decodes a record written before the gate existed: no merge oids, no priority", () => {
    const old = JSON.parse(encodeWave(record({ members: [member("a", "merged")] })).slice(WAVE_MARK.length));
    expect(old.members[0]).not.toHaveProperty("mergeBefore");
    expect(old).not.toHaveProperty("maxPriority");
    const decoded = decodeWave(`${WAVE_MARK}${JSON.stringify(old)}`);
    expect(decoded?.members[0]?.phase).toBe("merged");
    expect(decoded?.members[0]?.mergeBefore).toBeUndefined();
    expect(decoded?.maxPriority).toBeUndefined();
  });

  it("refuses a malformed oid or priority rather than guessing", () => {
    const base = JSON.parse(encodeWave(record({ members: [member("a", "verifying_merge")] })).slice(WAVE_MARK.length));
    const badOid = structuredClone(base); badOid.members[0].mergeBefore = 7;
    expect(decodeWave(`${WAVE_MARK}${JSON.stringify(badOid)}`)).toBeNull();
    const badPriority = { ...structuredClone(base), maxPriority: -1 };
    expect(decodeWave(`${WAVE_MARK}${JSON.stringify(badPriority)}`)).toBeNull();
  });
});

describe("record codec", () => {
  it("round-trips a record through a card's logs, beside other log text", () => {
    const r = record();
    expect(decodeWave(`pasted trace\n${encodeWave(r)}\nmore`)).toEqual(r);
  });

  it("round-trips a refused wave and the person's allowance of an unchecked ranking", () => {
    for (const r of [record({ state: "refused", note: "Nothing was launched: x" }), record({ acceptUnchecked: true }), record({ acceptUnchecked: false })]) {
      expect(decodeWave(encodeWave(r))).toEqual(r);
    }
    // A record from before the allowance existed reads as not allowed, never as allowed.
    const legacy = JSON.parse(JSON.stringify(record()));
    delete legacy.acceptUnchecked;
    expect(decodeWave(`${WAVE_MARK}${JSON.stringify(legacy)}`)?.acceptUnchecked).not.toBe(true);
    expect(decodeWave(`${WAVE_MARK}${JSON.stringify({ ...legacy, acceptUnchecked: "yes" })}`)).toBeNull();
  });

  it("refuses anything it cannot trust, rather than guessing", () => {
    const good = JSON.parse(JSON.stringify(record()));
    const bad: unknown[] = [
      { ...good, v: 2 }, { ...good, state: "paused" }, { ...good, n: 0 }, { ...good, n: 6 }, { ...good, seq: -1 }, { ...good, seq: 1.5 },
      { ...good, members: Array.from({ length: 6 }, (_, i) => member(`m${i}`)) }, { ...good, members: [{ ...member("a"), phase: "teleporting" }] },
      { ...good, members: [{ ...member("a"), runId: "" }] }, { ...good, members: [{ ...member("a"), cwd: 7 }] }, { ...good, attempted: [1] },
      { ...good, id: "" }, null, [], "x",
    ];
    for (const value of bad) expect(decodeWave(`${WAVE_MARK}${JSON.stringify(value)}`), JSON.stringify(value).slice(0, 60)).toBeNull();
    expect(decodeWave(`${WAVE_MARK}{not json`)).toBeNull();
    expect(decodeWave(undefined)).toBeNull();
    expect(decodeWave("no line here")).toBeNull();
  });
});

describe("persister", () => {
  it("labels the current batch and keeps one record line, replacing the last", async () => {
    const b = board(); b.add("a", { logs: "an agent's paste" }); b.add("b");
    const persist = createWavePersister(b.api);
    await persist(record({ seq: 1 }));
    await persist(record({ seq: 2 }));
    const a = b.tasks.get("a")!;
    expect(a.labels).toEqual([waveLabel("w1")]);
    expect(a.logs!.split("\n").filter((l) => l.startsWith(WAVE_MARK))).toHaveLength(1);
    expect(a.logs).toContain("an agent's paste");
    expect(decodeWave(a.logs)!.seq).toBe(2);
  });

  it("moves the label to the next batch, and strips every label when the wave stops running", async () => {
    const b = board(); for (const id of ["a", "b", "c"]) b.add(id);
    const persist = createWavePersister(b.api);
    await persist(record({ seq: 1 }));
    await persist(record({ seq: 2, batch: 2, members: [member("c")] }));
    expect(b.tasks.get("a")!.labels).toEqual([]);
    expect(b.tasks.get("c")!.labels).toEqual([waveLabel("w1")]);
    await persist(record({ seq: 3, batch: 2, state: "done", members: [member("c", "merged")] }));
    expect(b.tasks.get("c")!.labels).toEqual([]);
    expect(decodeWave(b.tasks.get("c")!.logs)!.state).toBe("done");
  });

  it("re-reads a card that moved under the write once, and fails loudly on a second conflict", async () => {
    const b = board(); b.add("a"); b.add("b");
    const persist = createWavePersister(b.api);
    b.api.conflictOnce = "a";
    await persist(record());
    expect(b.tasks.get("a")!.labels).toEqual([waveLabel("w1")]);
    const failing = board(); failing.add("a"); failing.add("b");
    failing.api.saveTask = async () => { throw new Error("revision_conflict"); };
    await expect(createWavePersister(failing.api)(record())).rejects.toThrow("revision_conflict");
  });
});

const none = { record: null, cards: [], unreadable: [], complete: true };

describe("finding the wave a restart left running", () => {
  it("returns the highest-seq running record among labelled cards", async () => {
    const b = board(); b.add("a"); b.add("b"); b.add("z");
    await createWavePersister(b.api)(record({ seq: 3 }));
    // b's card is behind: it was written at seq 1 and then lost its update.
    const old = b.tasks.get("b")!; old.logs = encodeWave(record({ seq: 1 }));
    const found = await findActiveWave(b.api);
    expect(found.record!.seq).toBe(3);
    expect(found.cards).toEqual(["a", "b"]);
    expect(found!.complete).toBe(true);
  });

  it("ignores finished waves and a label that disagrees with its record", async () => {
    const b = board();
    b.add("done", { labels: [waveLabel("w1")], logs: encodeWave(record({ state: "done" })) });
    b.add("liar", { labels: [waveLabel("w9")], logs: encodeWave(record({ id: "w1" })) });
    b.add("plain");
    expect(await findActiveWave(b.api)).toEqual(none);
  });

  it("never reads a labelled card whose record cannot be decoded as no wave: it is named", async () => {
    const b = board();
    b.add("junk", { title: "Damaged", labels: [waveLabel("w2")], logs: `${WAVE_MARK}{oops` });
    b.add("newer", { title: "Newer", labels: [waveLabel("w3")], logs: `a trace\n${encodeWave(record({ id: "w3", v: 2 as 1 }))}` });
    expect(await findActiveWave(b.api)).toEqual({
      record: null, cards: [], complete: true,
      unreadable: [{ taskId: "junk", title: "Damaged", label: waveLabel("w2") }, { taskId: "newer", title: "Newer", label: waveLabel("w3") }],
    });
    // Beside a wave that can be read, both are reported.
    b.add("a", { labels: [waveLabel("w1")], logs: encodeWave(record()) });
    const found = await findActiveWave(b.api);
    expect(found.record!.id).toBe("w1");
    expect(found.unreadable).toHaveLength(2);
  });

  it("does not take a label alone for a wave", async () => {
    const b = board();
    b.add("imported", { labels: ["wave:2", "bug"] });
    b.add("split", { labels: [waveLabel("w1")], logs: "a trace that names [gitpulse-wave] in a line" });
    expect(await findActiveWave(b.api)).toEqual(none);
  });

  it("clears a wave that cannot be read on the cards shown, keeping their text, and refuses one that can be read by now", async () => {
    const b = board();
    b.add("junk", { labels: ["bug", waveLabel("w2")], logs: `a trace\n${WAVE_MARK}{oops\nmore` });
    b.add("z");
    const { unreadable } = await findActiveWave(b.api);
    await clearUnreadable(b.api, unreadable);
    expect(b.saves).toEqual(["junk"]);
    expect(b.tasks.get("junk")).toMatchObject({ labels: ["bug"], logs: `a trace\n> ${WAVE_MARK}{oops\nmore` });
    expect(await findActiveWave(b.api)).toEqual(none);

    Object.assign(b.tasks.get("junk")!, { labels: [waveLabel("w1")], logs: encodeWave(record()) });
    await expect(clearUnreadable(b.api, unreadable)).rejects.toThrow(/changed after it was shown/);
    expect(b.tasks.get("junk")!.labels).toEqual([waveLabel("w1")]);
  });

  it("says it looked at only part of the board when a status runs past its page cap", async () => {
    const b = board();
    for (let i = 0; i < (DISCOVERY_PAGES + 1) * 2; i += 1) b.add(`t${i}`);
    b.add("hit", { labels: [waveLabel("w1")], logs: encodeWave(record()) });
    // The labelled card is past the cap: "none found" is reported as a partial look, never as none.
    expect(await findActiveWave(b.api)).toEqual({ ...none, complete: false });
  });
});

describe("ending a wave nobody runs", () => {
  it("takes the mark off the cards that carry it, keeps their other text, and writes to no other card", async () => {
    const b = board(); b.add("a", { labels: ["bug"], logs: "an agent's paste" }); b.add("b"); b.add("z");
    await createWavePersister(b.api)(record());
    b.tasks.get("b")!.labels = [];
    b.saves.length = 0;
    const found = await findActiveWave(b.api);
    expect(found.cards).toEqual(["a"]);
    await endWave(b.api, stoppedWave(found.record!), found.cards);
    expect(b.saves).toEqual(["a"]);
    const a = b.tasks.get("a")!;
    expect(a.labels).toEqual(["bug"]);
    expect(a.logs).toContain("an agent's paste");
    expect(a.logs!.split("\n").filter((l) => l.startsWith(WAVE_MARK))).toHaveLength(1);
    expect(decodeWave(a.logs)).toMatchObject({ state: "cancelled", seq: 5 });
    expect(await findActiveWave(b.api)).toEqual(none);
  });
});

describe("the label and the mark", () => {
  it("are the ones the host leaves to Waylode when a task is filed", () => {
    const intake = readFileSync(new URL("../../../src-tauri/src/workbench/intake.rs", import.meta.url), "utf8");
    expect(intake).toContain(`const WAVE_LABEL_PREFIX: &str = "${WAVE_LABEL_PREFIX}";`);
    expect(intake).toContain(`const WAVE_RECORD_MARK: &str = "${WAVE_MARK.trim()}";`);
  });

  it("are never read from text the host does not refuse", async () => {
    // The cases the host's test reads too (`intake_tests.rs`).
    const cases = JSON.parse(readFileSync(new URL("../../../src-tauri/src/workbench/fixtures/wave_marks.json", import.meta.url), "utf8")) as { name: string; field: "labels" | "logs"; text: string; page: boolean; refused: boolean }[];
    expect(new Set(cases.filter((c) => c.page).map((c) => c.field))).toEqual(new Set(["labels", "logs"]));
    for (const c of cases) {
      let read: boolean;
      if (c.field === "logs") read = decodeWave(c.text.replace("[gitpulse-wave] {}", () => encodeWave(record()))) !== null;
      else {
        // A label taken for a wave's makes the page look at the card's record.
        const b = board();
        b.add("a", { labels: [c.text], logs: `${WAVE_MARK}{oops` });
        read = (await findActiveWave(b.api)).unreadable.length > 0;
      }
      expect(read, c.name).toBe(c.page);
      expect(c.refused || !read, c.name).toBe(true);
    }
  });
});
