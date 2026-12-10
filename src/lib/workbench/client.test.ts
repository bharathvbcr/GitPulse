import { describe, expect, it } from "vitest";
import { enhancement, enhancementKind, enhancementSummary, page, storedRefinement, taskCard, task, taskDraft, taskRun, taskWrite, scopeParams, taskSuggestions } from "./client";

const full = { id: "t1", revision: 2, updated_at: 1, title: "Preserve task evidence", description: "exact error: E42", acceptance_criteria: ["Round-trip evidence"], kind: "bug", status: "ready", priority: 1, severity: null, owner: null, due_at: null, labels: ["regression"], repository_ids: ["r1", "r2"], primary_repository_id: "r1", home_workspace_id: null, position: 10 };
describe("workbench boundary", () => {
  it("does not use a card as a full task for replacement", () => {
    const card = taskCard(full);
    expect(card).not.toHaveProperty("description");
    expect(() => task(card)).toThrow("invalid response");
    const body = taskWrite(full.id, full.revision, { ...taskDraft(task(full)), status: "review" });
    expect(body).toMatchObject({ description: "exact error: E42", acceptance_criteria: ["Round-trip evidence"], labels: ["regression"], repository_ids: ["r1", "r2"], expected_revision: 2, status: "review" });
    expect(body).not.toHaveProperty("updated_at");
    expect(body).not.toHaveProperty("due_at");
  });
  it("preserves original counts and rejects failed or inconsistent pages", () => {
    const response = { ok: true, items: [full], shown: 1, total: 100, has_more: true, next_cursor: "1:10:t1" };
    expect(page(response, taskCard).total).toBe(100);
    for (const mutation of [{ ok: false }, { shown: 0 }, { total: 0 }, { next_cursor: null }, { items: null }, { total: Infinity }, { has_more: "true" }]) expect(() => page({ ...response, ...mutation }, taskCard)).toThrow();
  });
  it("reads a task a store still holds as inbox as backlog", () => {
    expect(taskCard({ ...full, status: "inbox" }).status).toBe("backlog");
    expect(task({ ...full, status: "inbox" }).status).toBe("backlog");
  });
  it("preserves optional tracker provenance on taskCard and task while leaving local-only tasks unchanged", () => {
    const localCard = taskCard(full);
    expect(localCard).not.toHaveProperty("source_tracker");
    expect(localCard).not.toHaveProperty("external_key");
    expect(localCard).not.toHaveProperty("external_id");
    expect(localCard).not.toHaveProperty("external_url");

    const imported = {
      ...full,
      source_tracker: "linear",
      external_key: "ENG-42",
      external_id: "lin-uuid-42",
      external_url: "https://linear.app/acme/issue/ENG-42",
    };
    const importedCard = taskCard(imported);
    expect(importedCard.source_tracker).toBe("linear");
    expect(importedCard.external_key).toBe("ENG-42");
    expect(importedCard.external_id).toBe("lin-uuid-42");
    expect(importedCard.external_url).toBe("https://linear.app/acme/issue/ENG-42");

    const importedTask = task(imported);
    expect(importedTask.source_tracker).toBe("linear");
    expect(importedTask.external_key).toBe("ENG-42");
    const writeBody = taskWrite(imported.id, imported.revision, taskDraft(importedTask));
    expect(writeBody.source_tracker).toBe("linear");
    expect(writeBody.external_key).toBe("ENG-42");
    expect(writeBody.external_id).toBe("lin-uuid-42");
    expect(writeBody.external_url).toBe("https://linear.app/acme/issue/ENG-42");
  });
  it("rejects malformed links, unknown state and non-versioned records", () => {
    for (const change of [{ revision: 0 }, { status: "probably_done" }, { priority: 5 }, { repository_ids: [] }, { repository_ids: ["r1", "r1"] }, { primary_repository_id: "other" }, { title: null }]) expect(() => taskCard({ ...full, ...change })).toThrow();
  });
  it("maps all three board scopes", () => {
    expect(scopeParams({ kind: "global" })).toEqual({});
    expect(scopeParams({ kind: "workspace", id: "w" })).toEqual({ workspace_id: "w" });
    expect(scopeParams({ kind: "repository", id: "r" })).toEqual({ repository_id: "r" });
  });
  it("preserves field locks through complete-record edits and refuses unknown lock targets", () => {
    const loaded = task({ ...full, locked_fields: ["title"] });
    expect(taskWrite(full.id, full.revision, taskDraft(loaded))).toHaveProperty("locked_fields", ["title"]);
    for (const locked_fields of [["title", "title"], ["push"], "title", ["title", "description", "title"]]) {
      expect(() => task({ ...full, locked_fields })).toThrow("invalid response");
    }
  });
  it("decodes the acceptance_criteria lock schema 12 added, so a locked task still loads", () => {
    const loaded = task({ ...full, locked_fields: ["title", "acceptance_criteria"] });
    expect(loaded.locked_fields).toEqual(["title", "acceptance_criteria"]);
    expect(taskWrite(full.id, full.revision, taskDraft(loaded))).toHaveProperty("locked_fields", ["title", "acceptance_criteria"]);
  });
  it("tells refinement proposals from text ones, and never reads one as the other", () => {
    const stored = { id: "e1", revision: 2, updated_at: 1, kind: "refine", state: "ready", task_id: "t1", source_revision: 2, fields: ["acceptance_criteria", "split_into"], provider: "p", model: "m", automatic: false, created_at: 1, expires_at: 2,
      proposed: { acceptance_criteria: ["a"], split_into: [{ title: "T", description: "D" }], duplicate_of: [] } };
    expect(enhancementKind(stored)).toBe("refine");
    expect(enhancementKind({ ...stored, kind: undefined })).toBe("text");
    expect(() => enhancementKind({ ...stored, kind: "other" })).toThrow("invalid response");
    expect(() => enhancementSummary(stored)).toThrow("invalid response");
    expect(() => enhancement({ ...stored, source: full })).toThrow("invalid response");
    expect(storedRefinement(stored).proposed.split_into).toEqual([{ title: "T", description: "D" }]);
    expect(storedRefinement({ ...stored, state: "accepted", accepted_fields: ["split_into"], created_item_ids: ["ft-a"], applied_task_revision: 3 })).toMatchObject({ created_item_ids: ["ft-a"], applied_task_revision: 3 });
    for (const bad of [{ fields: ["title"] }, { fields: [] }, { created_item_ids: [1] }, { kind: "text" }]) expect(() => storedRefinement({ ...stored, ...bad })).toThrow("invalid response");
  });
  it("round-trips pasted logs and treats a missing field as absent rather than invalid", () => {
    expect(task(full).logs).toBeUndefined();
    const dumped = "error: E42\n    at src/main.rs:12";
    const loaded = task({ ...full, logs: dumped });
    expect(loaded.logs).toBe(dumped);
    expect(taskWrite(full.id, full.revision, taskDraft(loaded))).toMatchObject({ logs: dumped });
    expect(taskWrite(full.id, full.revision, taskDraft(task(full)))).not.toHaveProperty("logs");
    expect(() => task({ ...full, logs: 12 })).toThrow("invalid response");
    expect(() => task({ ...full, logs: "a\0b" })).toThrow("invalid response");
  });
});

describe("task suggestions", () => {
  const reply = {
    ok: true, generated_at: 5, candidates: 2,
    suggestions: [{ rank: 1, id: "t1", title: "Fix it", status: "ready", priority: 0, score: 110, reason: "urgent priority", signals: [{ name: "priority", points: 100, detail: "urgent priority" }] }],
    blocked: [{ id: "t2", title: "Held", blocked_by: ["t1"] }],
    excluded: { in_progress: 1, review: 0, duplicate: 0, blocked: 1, filtered: 0 },
    board: { scanned: 4, complete: true, unhydrated: 0 }, verification: { checked: 1, unchecked: 0, failed: 0 },
  };
  it("reads a well-formed answer whole", () => {
    expect(taskSuggestions(reply).suggestions[0]).toMatchObject({ id: "t1", rank: 1, priority: 0, reason: "urgent priority" });
    expect(taskSuggestions(reply).board.complete).toBe(true);
  });
  it("reads a task with no signals from both Manvi builds: [] and the old null", () => {
    for (const signals of [[], null]) {
      const got = taskSuggestions({ ...reply, suggestions: [{ ...reply.suggestions[0], score: 0, signals }] });
      expect(got.suggestions[0].signals).toEqual([]);
    }
  });
  it("reads the unread count when Manvi sends it and takes 0 from a build that does not", () => {
    expect(taskSuggestions(reply).excluded.unread).toBe(0);
    expect(taskSuggestions({ ...reply, excluded: { ...reply.excluded, unread: 7 } }).excluded.unread).toBe(7);
    for (const unread of [-1, "3", null, 1.5]) expect(() => taskSuggestions({ ...reply, excluded: { ...reply.excluded, unread } })).toThrow("invalid response");
  });
  it("still refuses signals that are neither an array nor null", () => {
    for (const signals of ["x", {}, 3, undefined]) expect(() => taskSuggestions({ ...reply, suggestions: [{ ...reply.suggestions[0], signals }] })).toThrow("invalid response");
  });
  it("refuses a malformed or failed answer instead of showing part of it", () => {
    const bad: unknown[] = [
      { ...reply, ok: false }, { ...reply, suggestions: null }, { ...reply, board: { ...reply.board, complete: "yes" } },
      { ...reply, suggestions: [{ ...reply.suggestions[0], priority: 9 }] }, { ...reply, suggestions: [{ ...reply.suggestions[0], status: "doing" }] },
      { ...reply, suggestions: Array(21).fill(reply.suggestions[0]) }, { ...reply, excluded: { ...reply.excluded, blocked: -1 } }, null, [],
    ];
    for (const value of bad) expect(() => taskSuggestions(value)).toThrow("invalid response");
  });
});

describe("taskRun external_terminal thread binding", () => {
  const baseRun = {
    id: "run-agy-1",
    revision: 3,
    updated_at: 10,
    kind: "external_terminal",
    task_id: "t1",
    source_revision: 2,
    task_title: "Audit A2A",
    repository_id: "r1",
    provider: "agy",
    permission_mode: "inspect",
    state: "running",
    cwd: "/work/repo",
    created_at: 1,
    expires_at: 300,
    session_id: "term-1",
    exit_code: null,
    reason: "",
    outcome_uncertain: false,
  };

  it("decodes an external_terminal run after runs.bind_thread sets provider_thread_id without provider_state", () => {
    const bound = taskRun({
      ...baseRun,
      provider_thread_id: "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11",
    });
    expect(bound.kind).toBe("external_terminal");
    expect(bound.provider).toBe("agy");
    expect(bound.provider_thread_id).toBe("6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11");
    expect(bound.provider_state).toBeUndefined();

    // Ended external_terminal run retains its bound provider_thread_id for resume/history.
    const exited = taskRun({
      ...baseRun,
      state: "exited",
      exit_code: 0,
      provider_thread_id: "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11",
    });
    expect(exited.provider_thread_id).toBe("6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11");
  });

  it("still rejects provider_thread_id on a prepared external_terminal run, managed runs without provider_state, or turn ids without provider_state", () => {
    expect(() =>
      taskRun({
        ...baseRun,
        state: "prepared",
        provider_thread_id: "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11",
      }),
    ).toThrow("invalid response");
    expect(() =>
      taskRun({
        ...baseRun,
        kind: "managed",
        provider_thread_id: "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11",
      }),
    ).toThrow("invalid response");
    expect(() =>
      taskRun({
        ...baseRun,
        provider_thread_id: "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11",
        provider_turn_id: "turn-1",
      }),
    ).toThrow("invalid response");
  });
});
