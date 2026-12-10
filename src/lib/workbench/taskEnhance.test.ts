import { describe, expect, it } from "vitest";
import { ENHANCEMENT_STATES, type Enhancement, type EnhancementSummary, type Task } from "./client";
import {
  acceptEnhancementInput,
  appendedHistory,
  enhancementMoved,
  createEnhancementInput,
  refreshedHistory,
  runAppleEnhancement,
  assistEngineName,
  draftingKind,
  draftingVerb,
  liveEnhancement,
  enhancementApplyBlock,
  enhancementOptionLabel,
  DEFAULT_ASSIST_ENGINE,
  ASSIST_ENGINE_LIST,
  ENHANCEMENT_STATE_LABELS,
  type DraftingKind,
} from "./taskEnhance";

const task: Task = {
  id: "t1",
  revision: 4,
  updated_at: 1,
  title: "Keep E42",
  description: "evidence",
  kind: "bug",
  status: "ready",
  priority: 1,
  severity: null,
  owner: null,
  due_at: null,
  labels: [],
  acceptance_criteria: [],
  repository_ids: ["r"],
  primary_repository_id: "r",
  home_workspace_id: null,
  position: 1,
  archived: false,
  completed_at: null,
  checklist: [],
  links: [],
  locked_fields: ["title"],
};

describe("the drafting kind and the button that names it", () => {
  it("chooses from the three fields, notes first", () => {
    expect(draftingKind({ notes: "raw E42 dump", title: "Keep E42", description: "d" })).toBe(
      "extract",
    );
    expect(draftingKind({ title: "Keep E42" })).toBe("improve");
    expect(draftingKind({ description: "evidence" })).toBe("improve");
    expect(draftingKind({})).toBe("draft");
    // Whitespace is not content in any of the three.
    expect(draftingKind({ notes: "  \n ", title: " ", description: "\t" })).toBe("draft");
    expect(draftingKind({ notes: " ", title: "Keep E42" })).toBe("improve");
  });

  it("only ever returns a kind the bridge accepts", () => {
    // The Rust and Swift sides refuse anything else before a model runs, so a
    // fourth value here would be a request that always fails.
    const accepted: readonly DraftingKind[] = ["draft", "improve", "extract"];
    for (const notes of ["", "n"]) {
      for (const title of ["", "t"]) {
        for (const description of ["", "d"]) {
          expect(accepted).toContain(draftingKind({ notes, title, description }));
        }
      }
    }
  });

  it("derives the verb from the kind, so the button cannot name a different operation", () => {
    // The defect this replaces: the button read "Draft" while the request
    // carried `extract`, and "Improve" while it carried `draft`, because the
    // two were read from the state separately.
    expect(draftingVerb(draftingKind({ notes: "raw notes" }), false)).toBe("Draft");
    expect(draftingVerb(draftingKind({ notes: "raw notes" }), true)).toBe("Draft");
    expect(draftingVerb(draftingKind({ title: "Keep E42" }), false)).toBe("Improve");
    expect(draftingVerb(draftingKind({ title: "Keep E42" }), true)).toBe("Enhance");
    expect(draftingVerb(draftingKind({}), false)).toBe("Draft");
    // Every kind has a verb; a missing one would render "undefined with Manvi".
    for (const kind of ["draft", "improve", "extract"] as const) {
      for (const quick of [true, false]) expect(draftingVerb(kind, quick)).toMatch(/^[A-Z][a-z]+$/);
    }
  });
});

describe("createEnhancementInput", () => {
  it("drops locked fields, empty providers and oversize models", () => {
    expect(
      createEnhancementInput(task, ["title", "description"], "local", "m", {
        id: "e",
        requestId: "r",
      }),
    ).toMatchObject({
      fields: ["description"],
      task_id: "t1",
      source_revision: 4,
      expected_revision: 0,
    });
    expect(
      createEnhancementInput(task, ["title"], "local", "m", { id: "e", requestId: "r" }),
    ).toBeNull();
    expect(
      createEnhancementInput(task, ["description"], "  ", "m", { id: "e", requestId: "r" }),
    ).toBeNull();
    expect(
      createEnhancementInput(task, ["description"], "local", "x".repeat(513), {
        id: "e",
        requestId: "r",
      }),
    ).toBeNull();
    expect(
      createEnhancementInput(task, ["description"], "local", "m", { id: "", requestId: "r" }),
    ).toBeNull();
  });
});

describe("acceptEnhancementInput", () => {
  it("accepts only ready, unlocked, proposed fields with a real request identity", () => {
    const ready = {
      id: "e",
      task_id: "t1",
      source_revision: 4,
      revision: 3,
      state: "ready",
      fields: ["title", "description"],
    } as never;
    expect(acceptEnhancementInput(ready, task, ["title", "description"], "r")).toMatchObject({
      fields: ["description"],
      expected_task_revision: 4,
    });
    expect(acceptEnhancementInput(ready, task, ["title"], "r")).toBeNull();
    expect(
      acceptEnhancementInput(
        { id: "e", revision: 3, state: "pending", fields: ["description"] } as never,
        task,
        ["description"],
        "r",
      ),
    ).toBeNull();
    expect(acceptEnhancementInput(ready, task, ["description"], "")).toBeNull();
  });
});

describe("runAppleEnhancement", () => {
  const open: Task = { ...task, locked_fields: [] };
  const source = {
    kind: "draft" as const,
    notes: "the menu has no due date",
    title: "",
    description: "",
    context: "Repository: GitPulse",
  };
  const proposal = (over: Record<string, unknown> = {}) =>
    ({
      id: "e",
      task_id: "t1",
      source_revision: 4,
      revision: 1,
      state: "pending",
      fields: ["title", "description"],
      proposed: {},
      ...over,
    }) as never;

  function harness(over: Partial<Parameters<typeof runAppleEnhancement>[3]> = {}) {
    const calls: { create: unknown[]; complete: unknown[]; draft: unknown[] } = {
      create: [],
      complete: [],
      draft: [],
    };
    const io = {
      create: async (_method: never, input: Record<string, unknown>) => {
        calls.create.push(input);
        return proposal({ id: input.id, fields: input.fields });
      },
      complete: async (input: Record<string, unknown>) => {
        calls.complete.push(input);
        return proposal({
          id: input.id,
          revision: 2,
          state: "ready",
          proposed: { title: input.title, description: input.description },
        });
      },
      draft: async (input: unknown) => {
        calls.draft.push(input);
        return {
          title: "Add a due date to the board menu",
          description: "Set a due date without opening the sheet.",
          rationale: "on device",
        };
      },
      ...over,
    } as Parameters<typeof runAppleEnhancement>[3];
    return { io, calls };
  }

  it("creates the proposal in the store and completes it here", async () => {
    const { io, calls } = harness();
    const result = await runAppleEnhancement(open, ["title", "description"], source, io);
    expect(result.state).toBe("ready");
    // The engine is recorded on the proposal, so the history drawer can say
    // which one wrote a given revision months later.
    expect(calls.create[0]).toMatchObject({
      provider: "apple-intelligence",
      model: "on-device",
      source_revision: 4,
    });
    expect(calls.draft[0]).toMatchObject({
      kind: "draft",
      fields: ["title", "description"],
      notes: source.notes,
    });
    // The completion must target the proposal that was just created, not a
    // fresh identity: a mismatch would publish text onto someone else's record.
    const created = calls.create[0] as { id: string };
    expect(calls.complete[0]).toMatchObject({
      id: created.id,
      expected_revision: 1,
      title: "Add a due date to the board menu",
      description: "Set a due date without opening the sheet.",
      rationale: "on device",
    });
    // No `failure` on the success path: the store refuses a completion that
    // carries both a proposal and a reason it failed.
    expect(calls.complete[0]).not.toHaveProperty("failure");
  });

  it("never proposes a field the store was not told to expect", async () => {
    // `enhancements.complete` refuses a proposal touching an unrequested
    // field, and it refuses it after the model has already run.
    const { io, calls } = harness();
    await runAppleEnhancement(
      { ...open, locked_fields: ["title"] },
      ["title", "description"],
      source,
      io,
    );
    expect(calls.create[0]).toMatchObject({ fields: ["description"] });
    expect(calls.complete[0]).not.toHaveProperty("title");
    expect(calls.complete[0]).toMatchObject({
      description: "Set a due date without opening the sheet.",
    });
  });

  it("writes a failed proposal back before rethrowing, so nothing stays pending", async () => {
    const { io, calls } = harness({
      draft: async () => {
        throw { code: "refused", message: "Apple Intelligence declined." };
      },
    });
    await expect(runAppleEnhancement(open, ["title"], source, io)).rejects.toMatchObject({
      code: "refused",
    });
    // A pending record holds the store's "one live attempt" lock for its whole
    // lease. Leaving one behind would block the next try for three minutes.
    expect(calls.complete).toHaveLength(1);
    expect(calls.complete[0]).toMatchObject({
      id: (calls.create[0] as { id: string }).id,
      failure: "Apple Intelligence declined.",
    });
    expect(calls.complete[0]).not.toHaveProperty("title");
  });

  it("reports the generation failure even when the cleanup also fails", async () => {
    const { io } = harness({
      draft: async () => {
        throw { code: "too_large", message: "Too long for the on-device model." };
      },
      complete: async () => {
        throw new Error("store is closed");
      },
    });
    await expect(runAppleEnhancement(open, ["title"], source, io)).rejects.toMatchObject({
      code: "too_large",
      message: "Too long for the on-device model.",
    });
  });

  it("refuses a confirmation that does not match what it asked for", async () => {
    const wrongTask = harness({ create: async () => proposal({ task_id: "other" }) });
    await expect(runAppleEnhancement(open, ["title"], source, wrongTask.io)).rejects.toMatchObject({
      code: "protocol_error",
    });
    const wrongRevision = harness({ create: async () => proposal({ source_revision: 3 }) });
    await expect(
      runAppleEnhancement(open, ["title"], source, wrongRevision.io),
    ).rejects.toMatchObject({ code: "protocol_error" });
    const noAdvance = harness({ complete: async () => proposal({ revision: 1, state: "ready" }) });
    await expect(runAppleEnhancement(open, ["title"], source, noAdvance.io)).rejects.toMatchObject({
      code: "protocol_error",
    });
  });

  it("refuses when every requested field is locked", async () => {
    const { io, calls } = harness();
    await expect(runAppleEnhancement(task, ["title"], source, io)).rejects.toMatchObject({
      code: "invalid_input",
    });
    expect(calls.create).toHaveLength(0);
    expect(calls.draft).toHaveLength(0);
  });
});

describe("engine names", () => {
  /**
   * Two components write this name — the picker in the assist section, and the
   * sheet around it (placeholders, and the message that refuses a shortcut
   * while a draft is running). Before this, the sheet spelled "Manvi" inline,
   * so selecting Apple Intelligence produced a field that still offered to let
   * Manvi write it. Asserting the table here, rather than the components'
   * markup, is what keeps a third spelling from appearing.
   */
  it("names every engine it can run, with no unnamed member", () => {
    expect(ASSIST_ENGINE_LIST).toEqual(["manvi", "apple"]);
    for (const engine of ASSIST_ENGINE_LIST) {
      expect(assistEngineName(engine), engine).toMatch(/^\S.*\S$/);
    }
    expect(assistEngineName("manvi")).toBe("Manvi");
    expect(assistEngineName("apple")).toBe("Apple Intelligence");
  });

  it("defaults to an engine every build has", () => {
    // Apple Intelligence is compiled in only on a macOS host with the SDK, so
    // it cannot be the default a sheet seeds itself with.
    expect(DEFAULT_ASSIST_ENGINE).toBe("manvi");
    expect(ASSIST_ENGINE_LIST).toContain(DEFAULT_ASSIST_ENGINE);
  });

  it("cannot be reached through a polluted prototype", () => {
    expect(assistEngineName("constructor" as never)).toBeUndefined();
    expect(assistEngineName("__proto__" as never)).toBeUndefined();
  });
});

describe("paged suggestion history", () => {
  const entry = (id: string): EnhancementSummary => ({ ...summary(), id });
  it("a refresh replaces a single loaded page", () => {
    const next = refreshedHistory(
      { entries: [entry("a"), entry("b")], cursor: "2", extended: false },
      { items: [entry("n"), entry("a")], next_cursor: "2" },
    );
    expect(next).toEqual({ entries: [entry("n"), entry("a")], cursor: "2", extended: false });
  });
  it("a refresh keeps the older pages the reader loaded, and the cursor past them", () => {
    const loaded = appendedHistory(
      { entries: [entry("c"), entry("b")], cursor: "2", extended: false },
      { items: [entry("a")], next_cursor: null },
    );
    expect(loaded).toEqual({
      entries: [entry("c"), entry("b"), entry("a")],
      cursor: null,
      extended: true,
    });
    const next = refreshedHistory(loaded, { items: [entry("d"), entry("c")], next_cursor: "2" });
    expect(next.entries.map((item) => item.id)).toEqual(["d", "c", "b", "a"]);
    expect(next.cursor).toBeNull();
  });
  it("appending never lists an entry twice", () => {
    const next = appendedHistory(
      { entries: [entry("b")], cursor: "1", extended: false },
      { items: [entry("b"), entry("a")], next_cursor: null },
    );
    expect(next.entries.map((item) => item.id)).toEqual(["b", "a"]);
  });
});

const summary = (over: Partial<EnhancementSummary> = {}): EnhancementSummary => ({
  id: "e1",
  revision: 2,
  updated_at: 10,
  task_id: "t1",
  source_revision: 4,
  fields: ["title"],
  state: "ready",
  provider: "local",
  model: "qwen",
  automatic: false,
  created_at: 100,
  expires_at: 200,
  worker_id: null,
  failure: "",
  accepted_fields: [],
  edited_fields: [],
  outcome_uncertain: false,
  ...over,
});

describe("ENHANCEMENT_STATE_LABELS", () => {
  it("names every state the store can return", () => {
    // A total map: a state added upstream must not render `undefined` in a
    // picker option, which is where a missing label would first be seen.
    for (const state of ENHANCEMENT_STATES) {
      expect(ENHANCEMENT_STATE_LABELS[state], state).toBeTruthy();
    }
    expect(Object.keys(ENHANCEMENT_STATE_LABELS).sort()).toEqual([...ENHANCEMENT_STATES].sort());
  });

  it("cannot be reached through a polluted prototype", () => {
    expect(ENHANCEMENT_STATE_LABELS["constructor" as never]).toBeUndefined();
  });
});

describe("enhancementOptionLabel", () => {
  it("names the attempt, its state, its model, when it ran and what it was written against", () => {
    expect(enhancementOptionLabel(summary(), { ordinal: 7, when: "3m ago" })).toBe(
      "#7 · Ready for review · qwen · 3m ago · rev 4",
    );
  });

  it("tells two runs of the same model on the same revision apart", () => {
    // The old rows read `state · model` + `Task revision N` — for two attempts
    // against one revision with one model that is the same string twice, which
    // is what made the list unusable. Same second, same everything else: the
    // ordinal is what has to separate them.
    const a = enhancementOptionLabel(summary({ id: "a" }), { ordinal: 7, when: "just now" });
    const b = enhancementOptionLabel(summary({ id: "b" }), { ordinal: 6, when: "just now" });
    expect(a).not.toBe(b);
  });

  it("adds a qualifier only when it applies, and only at the end", () => {
    expect(enhancementOptionLabel(summary({ automatic: true }), { ordinal: 1, when: "x" })).toBe(
      "#1 · Ready for review · qwen · x · rev 4 · Automatic",
    );
    expect(
      enhancementOptionLabel(summary({ edited_fields: ["title"] }), { ordinal: 1, when: "x" }),
    ).toMatch(/· Edited$/);
    expect(
      enhancementOptionLabel(summary({ outcome_uncertain: true }), { ordinal: 1, when: "x" }),
    ).toMatch(/· Uncertain$/);
    expect(enhancementOptionLabel(summary(), { ordinal: 1, when: "x" })).not.toMatch(
      /Automatic|Edited|Uncertain/,
    );
  });

  it("stays readable when the summary is missing its model or its timestamp", () => {
    // `gp-select` truncates, so the identifying part is written first and a
    // blank tail must not leave a dangling separator.
    expect(enhancementOptionLabel(summary({ model: "" }), { ordinal: 2, when: "" })).toBe(
      "#2 · Ready for review · unnamed model · rev 4",
    );
  });
});

describe("enhancementApplyBlock", () => {
  const ready = { state: "ready" as const, source_revision: 4 };

  it("allows a ready suggestion written against the task in front of the reader", () => {
    expect(enhancementApplyBlock(ready, { revision: 4, locked_fields: [] })).toBe("");
  });

  it("names the revision gap rather than rendering no button", () => {
    // `acceptEnhancementInput` returns null here and the store re-checks
    // `expected_task_revision`, so this is a fact to state, not a UI choice.
    expect(enhancementApplyBlock(ready, { revision: 6, locked_fields: [] })).toBe(
      "Written against revision 4; this task is at revision 6. Ask for a fresh suggestion.",
    );
  });

  it("names the state when there is nothing left to apply", () => {
    expect(
      enhancementApplyBlock(
        { state: "accepted", source_revision: 4 },
        { revision: 4, locked_fields: [] },
      ),
    ).toBe("This suggestion is accepted, so there is nothing left to apply.");
    expect(
      enhancementApplyBlock(
        { state: "dismissed", source_revision: 4 },
        { revision: 4, locked_fields: [] },
      ),
    ).toMatch(/^This suggestion is dismissed/);
  });

  it("names a fully locked task", () => {
    expect(
      enhancementApplyBlock(ready, { revision: 4, locked_fields: ["title", "description"] }),
    ).toBe("Title and description are locked against enhancement.");
  });

  it("says nothing when there is nothing selected", () => {
    expect(enhancementApplyBlock(null, { revision: 4, locked_fields: [] })).toBe("");
    expect(enhancementApplyBlock(ready, null)).toBe("");
  });

  it("agrees with the input builder about what can be accepted", () => {
    // The message and the refusal must not be able to disagree: a block with
    // an empty reason beside a null input would be a dead Accept button, and a
    // reason beside a live input would be a lie.
    const cases: {
      proposal: Pick<Enhancement, "state" | "source_revision">;
      revision: number;
      locked: Task["locked_fields"];
    }[] = [
      { proposal: ready, revision: 4, locked: [] },
      { proposal: ready, revision: 5, locked: [] },
      { proposal: { state: "accepted", source_revision: 4 }, revision: 4, locked: [] },
      { proposal: ready, revision: 4, locked: ["title", "description"] },
    ];
    for (const entry of cases) {
      const full = {
        ...task,
        revision: entry.revision,
        locked_fields: entry.locked,
      } satisfies Task;
      const proposal = {
        ...entry.proposal,
        id: "e1",
        revision: 2,
        task_id: full.id,
        fields: ["title", "description"],
      } as Enhancement;
      const input = acceptEnhancementInput(proposal, full, ["title", "description"], "req");
      expect(Boolean(enhancementApplyBlock(entry.proposal, full)), JSON.stringify(entry)).toBe(
        input === null,
      );
    }
  });
});

describe("enhancementMoved", () => {
  const read = { id: "e1", revision: 3, updated_at: 100, state: "running" as const };

  it("is false for a re-read that changed nothing", () => {
    expect(enhancementMoved(read, { ...read })).toBe(false);
  });

  it("is true when the revision, the write time, the state or the record changed, or nothing was read yet", () => {
    expect(enhancementMoved(read, { ...read, revision: 4 })).toBe(true);
    expect(enhancementMoved(read, { ...read, updated_at: 101 })).toBe(true);
    expect(enhancementMoved(read, { ...read, state: "ready" })).toBe(true);
    expect(enhancementMoved(read, { ...read, id: "e2" })).toBe(true);
    expect(enhancementMoved(null, read)).toBe(true);
  });

  it("cuts a quiet live run's history reads to the ticks where it moved", () => {
    // The poll loop's request count over a ten-tick run that moves twice:
    // one read of the proposal per tick, plus the history (two reads) only
    // when it moved. The loop used to read the history on every tick.
    const reads = [3, 3, 3, 4, 4, 4, 4, 5, 5, 5].map((revision) => ({
      ...read,
      revision,
      updated_at: revision,
    }));
    let shown: typeof read = { ...read, revision: 3, updated_at: 3 };
    let requests = 0;
    for (const next of reads) {
      requests += 1;
      if (!enhancementMoved(shown, next)) continue;
      shown = next;
      requests += 2;
    }
    expect(requests).toBe(10 + 2 * 2);
  });
});

describe("liveEnhancement", () => {
  // The store counts a pending proposal as live only until `expires_at`
  // (`work_enhancements ... state='pending' AND expires_at>now`); a generate
  // that was lost leaves one behind, and it must not block the next Ask.
  it("a pending proposal is live until it expires, and not after", () => {
    const pending = summary({ state: "pending", created_at: 100, expires_at: 200 });
    expect(liveEnhancement(pending, 199)).toBe(true);
    expect(liveEnhancement(pending, 200)).toBe(false);
    expect(liveEnhancement(pending, 10_000)).toBe(false);
  });
  it("a running or cancelling proposal stays live past its expiry: only recovery ends it", () => {
    for (const state of ["running", "cancel_requested"] as const) {
      expect(liveEnhancement(summary({ state, expires_at: 200 }), 10_000), state).toBe(true);
    }
  });
  it("adversarial: a pending proposal whose expiry is not a usable number stays live (fail closed)", () => {
    // `now >= NaN` is false: a malformed expiry must never read as expired and unblock a second Ask.
    expect(liveEnhancement(summary({ state: "pending", expires_at: Number.NaN }), 10_000)).toBe(
      true,
    );
    // A host clock behind the store's by a second: the boundary is the store's own (`expires_at>now`).
    expect(liveEnhancement(summary({ state: "pending", expires_at: 200 }), 199.999)).toBe(true);
  });
  it("settled and absent proposals are never live", () => {
    for (const state of [
      "ready",
      "failed",
      "cancelled",
      "interrupted",
      "dismissed",
      "accepted",
      "undone",
    ] as const) {
      expect(liveEnhancement(summary({ state, expires_at: 10_000 }), 100), state).toBe(false);
    }
    expect(liveEnhancement(null, 100)).toBe(false);
  });
});
