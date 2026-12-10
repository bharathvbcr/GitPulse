import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import {
  ACTIVITY_PUBLISH_MS,
  ATTENTION_EVENTS,
  MAX_TRACKED_ACTIVITY,
  PEER_QUIESCENCE_MS,
  asksForReader,
  bindAttention,
  canAutoWakePeerInbox,
  classifyAttentionUrgency,
  clean,
  createSessionActivity,
  isBlockingAttention,
  isInformationalAttention,
  isReaderInput,
  parseAttention,
  setSignalledAsksForReader,
} from "./sessionActivity";

const here = dirname(fileURLToPath(import.meta.url));

describe("the attention vocabulary matches the native notifier's", () => {
  it("names every hook event the bridge announces, and nothing it does not", () => {
    // Read from the Rust table rather than listed here, so an event added
    // there fails this test instead of reaching the pane as "Signalled".
    const bridge = readFileSync(join(here, "../../../src-tauri/src/alerts/bridge.rs"), "utf8");
    const table = bridge.slice(
      bridge.indexOf("pub const EVENTS"),
      bridge.indexOf("];", bridge.indexOf("pub const EVENTS")),
    );
    const rows = [
      ...table.matchAll(
        /name:\s*"([a-z_]+)"[^}]*need:\s*Need::(\w+)[^}]*urgency:\s*Urgency::(\w+)/g,
      ),
    ].map((match) => ({ name: match[1], need: match[2], urgency: match[3] }));
    expect(rows.length).toBeGreaterThanOrEqual(12);
    expect(Object.keys(ATTENTION_EVENTS).sort()).toEqual(rows.map((r) => r.name).sort());
    // Urgency drives the frontend kind so `idle_prompt` (Need::Ask +
    // Urgency::Informational) is never treated as a blocking request by legacy
    // kind-only surfaces.
    const URGENCY = {
      Blocking: "blocking",
      Error: "error",
      Informational: "informational",
      Clear: "clear",
    } as const;
    const KIND_BY_URGENCY = {
      Blocking: "needs-you",
      Error: "error",
      Informational: "finished",
      Clear: "clear",
    } as const;
    for (const { name, need, urgency } of rows) {
      const entry = ATTENTION_EVENTS[name as keyof typeof ATTENTION_EVENTS];
      expect(entry.urgency, name).toBe(URGENCY[urgency as keyof typeof URGENCY]);
      expect(entry.kind, name).toBe(KIND_BY_URGENCY[urgency as keyof typeof KIND_BY_URGENCY]);
      if (name === "idle_prompt") {
        expect(need).toBe("Ask");
      }
    }
  });

  it("listens on the event name the notifier emits", () => {
    const alerts = readFileSync(join(here, "../../../src-tauri/src/alerts/mod.rs"), "utf8");
    expect(alerts).toContain('pub const ATTENTION_EVENT: &str = "gitpulse-session-attention";');
  });

  it("parses the payload exactly as the notifier serializes it", () => {
    // The Rust test `attention_crosses_to_the_renderer_in_the_shape_it_parses`
    // pins these literals to `serde_json::to_string(&Attention)`; reading them
    // from there means neither side can change the shape alone.
    const tests = readFileSync(join(here, "../../../src-tauri/src/alerts/tests.rs"), "utf8");
    const wire = (name: string) => {
      const found = tests.match(new RegExp(`const ${name}: &str = r#"(.*)"#;`));
      if (!found) throw new Error(`${name} is missing from alerts/tests.rs`);
      return JSON.parse(found[1]) as unknown;
    };
    expect(parseAttention(wire("WIRE_HOOK"), 1_000)).toEqual({
      session: "term-1",
      attention: {
        kind: "needs-you",
        urgency: "blocking",
        event: "permission_prompt",
        channel: "hook",
        label: "Needs your permission",
        detail: "Bash: cargo test",
        at: 1_000,
      },
    });
    expect(parseAttention(wire("WIRE_SIGNAL"), 1_000)).toEqual({
      session: "term-1",
      attention: {
        kind: "signalled",
        urgency: "informational",
        event: null,
        channel: "bell",
        label: "Signalled",
        detail: null,
        at: 1_000,
      },
    });
  });

  it("replays what stood exactly as the notifier serializes it", () => {
    const tests = readFileSync(join(here, "../../../src-tauri/src/alerts/tests.rs"), "utf8");
    const found = tests.match(/const WIRE_STANDING: &str = r#"(.*)"#;/);
    if (!found) throw new Error("WIRE_STANDING is missing from alerts/tests.rs");
    const activity = createSessionActivity(() => 60_000);
    expect(activity.replay(JSON.parse(found[1]) as unknown, 0)).toBe(1);
    expect(get(activity).get("term-1")?.attention).toEqual({
      kind: "needs-you",
      urgency: "blocking",
      event: "permission_request",
      channel: "hook",
      label: "Needs your permission",
      detail: "Bash: cargo test",
      at: 55_000,
    });
  });
});

describe("isReaderInput", () => {
  it("counts keys, text, Enter and Ctrl-C as the reader's", () => {
    for (const data of [
      "y",
      "2",
      "\r",
      "\x03",
      "\x1bOP",
      "hello world",
      "\x1b[200~pasted\x1b[201~",
      "\x1b",
    ]) {
      expect(isReaderInput(data), JSON.stringify(data)).toBe(true);
    }
  });

  it("does not count a navigation key: a menu is answered by Enter, Escape or a digit, not by moving through it", () => {
    for (const data of [
      "\x1b[A",
      "\x1b[B",
      "\x1b[C\x1b[D",
      "\x1b[1;5A",
      "\x1b[3~",
      "\x1b[Z",
      "\x1b[H",
      "\x1b[200~\x1b[201~",
      "\x1bOA",
      "\x1bOB",
      "\x1bOH",
      "\x1bOF",
    ]) {
      expect(isReaderInput(data), JSON.stringify(data)).toBe(false);
    }
  });

  it("counts the answer that arrives in the same chunk as a navigation key", () => {
    expect(isReaderInput("\x1b[B\r")).toBe(true);
    expect(isReaderInput("\x1b[A2")).toBe(true);
  });

  it("does not count replies xterm sends on the program's behalf", () => {
    for (const data of [
      "\x1b[I",
      "\x1b[O",
      "\x1b[12;40R",
      "\x1b[?1;2c",
      "\x1b[>0;276;0c",
      "\x1b[?2004;1$y",
      "\x1b]11;rgb:0000/0000/0000\x07",
      "\x1b]10;rgb:ffff/ffff/ffff\x1b\\",
      "\x1b[<0;10;5M",
      "\x1b[M !!",
      "\x1b[I\x1b[12;40R",
      "",
    ]) {
      expect(isReaderInput(data), JSON.stringify(data)).toBe(false);
    }
  });

  it("counts a keystroke that arrives in the same chunk as a reply", () => {
    expect(isReaderInput("\x1b[Iy")).toBe(true);
  });
});

describe("parseAttention", () => {
  it("turns a hook event into what it asks of the reader", () => {
    expect(
      parseAttention(
        {
          session: "term-1-a",
          channel: "hook",
          event: "permission_prompt",
          detail: "Bash: cargo test",
        },
        5,
      ),
    ).toEqual({
      session: "term-1-a",
      attention: {
        kind: "needs-you",
        urgency: "blocking",
        event: "permission_prompt",
        channel: "hook",
        label: "Needs your permission",
        detail: "Bash: cargo test",
        at: 5,
      },
    });
    expect(
      parseAttention({ session: "t", channel: "hook", event: "agent_completed" }, 5)?.attention
        ?.kind,
    ).toBe("finished");
    expect(
      parseAttention({ session: "t", channel: "hook", event: "error" }, 5)?.attention?.kind,
    ).toBe("error");
  });

  it("calls a terminal signal with no event signalled — never needs-you", () => {
    expect(parseAttention({ session: "t", channel: "bell" }, 5)?.attention).toEqual({
      kind: "signalled",
      urgency: "informational",
      event: null,
      channel: "bell",
      label: "Signalled",
      detail: null,
      at: 5,
    });
    expect(parseAttention({ session: "t", channel: "bell", event: null }, 5)?.attention?.kind).toBe(
      "signalled",
    );
  });

  it("drops an event the table does not name, saying so once, instead of counting it as asking", () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    try {
      expect(
        parseAttention({ session: "t", channel: "hook", event: "not_in_table" }, 5),
      ).toBeNull();
      expect(
        parseAttention({ session: "t", channel: "hook", event: "not_in_table" }, 6),
      ).toBeNull();
      expect(warn).toHaveBeenCalledTimes(1);
      expect(String(warn.mock.calls[0][0])).toContain("not_in_table");
      // Inherited names are not table entries, and neither is a non-string.
      expect(parseAttention({ session: "t", channel: "hook", event: "constructor" }, 5)).toBeNull();
      expect(parseAttention({ session: "t", channel: "hook", event: 7 }, 5)).toBeNull();
      // A replayed row with one is skipped, and the pane never shows it.
      const activity = createSessionActivity(() => 100);
      activity.announce({ session: "term-1", channel: "hook", event: "future_event" });
      expect(get(activity).has("term-1")).toBe(false);
      expect(
        activity.replay(
          [{ session: "term-1", channel: "hook", event: "future_event", age_ms: 1 }],
          0,
        ),
      ).toBe(0);
    } finally {
      warn.mockRestore();
    }
  });

  it("refuses a malformed announcement rather than guessing", () => {
    for (const raw of [
      null,
      "x",
      [],
      {},
      { session: "", channel: "hook" },
      { session: "../x", channel: "hook" },
      { session: "t" },
      { session: "a".repeat(129), channel: "bell" },
    ]) {
      expect(parseAttention(raw, 1), JSON.stringify(raw)).toBeNull();
    }
  });

  it("strips control characters and bounds what the program said", () => {
    const parsed = parseAttention(
      { session: "t", channel: "osc9", detail: `\x1b[31m${"z".repeat(5000)}\x07` },
      1,
    );
    expect(parsed?.attention?.detail?.length).toBeLessThanOrEqual(240);
    // biome-ignore lint/suspicious/noControlCharactersInRegex: intentional control-character/ANSI pattern
    expect(parsed?.attention?.detail).not.toMatch(/[\x00-\x1f]/);
    expect(
      parseAttention({ session: "t", channel: "osc9", detail: "   " }, 1)?.attention?.detail,
    ).toBeNull();
  });
});

describe("createSessionActivity's default clock", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("reads the page's wall clock when it is asked, not the one it was built with", () => {
    const activity = createSessionActivity();
    vi.spyOn(Date, "now").mockReturnValue(5_000);
    activity.announce({ session: "term-1", channel: "hook", event: "agent_completed" });
    expect(get(activity).get("term-1")?.attention).toMatchObject({ kind: "finished", at: 5_000 });
  });
});

describe("createSessionActivity", () => {
  let now = 1_000_000;
  beforeEach(() => {
    vi.useFakeTimers();
    now = 1_000_000;
  });
  afterEach(() => {
    vi.useRealTimers();
  });
  const make = () => createSessionActivity(() => now);

  it("keeps attention until the reader types, however much the agent prints", () => {
    const activity = make();
    activity.announce({ session: "term-1", channel: "hook", event: "agent_completed" });
    for (let i = 0; i < 20; i += 1) {
      now += 300;
      activity.output("term-1");
    }
    activity.input("term-1", "\x1b[I");
    expect(get(activity).get("term-1")?.attention?.kind).toBe("finished");
    activity.input("term-1", "y");
    expect(get(activity).get("term-1")?.attention).toBeNull();
  });

  it("replaces an older announcement with the newer one", () => {
    const activity = make();
    activity.announce({ session: "term-1", channel: "hook", event: "agent_completed" });
    now += 10;
    activity.announce({ session: "term-1", channel: "hook", event: "permission_prompt" });
    expect(get(activity).get("term-1")?.attention).toMatchObject({ kind: "needs-you", at: now });
  });

  it("publishes output at most once a second per session, and the last one still lands", () => {
    const activity = make();
    let publishes = 0;
    const stop = activity.subscribe(() => {
      publishes += 1;
    });
    publishes = 0;
    for (let i = 0; i < 100; i += 1) {
      now += 10;
      activity.output("term-1");
    }
    expect(publishes).toBe(1);
    now += ACTIVITY_PUBLISH_MS;
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(publishes).toBe(2);
    expect(get(activity).get("term-1")?.lastOutputAt).toBe(1_000_000 + 1000);
    stop();
  });

  it("publishes output at most once a second across all sessions, and every session's last output still lands", () => {
    // Each publish copies the whole map and re-runs every subscriber (the menu
    // state serialises itself on each one), so twenty chattering agents must
    // not cost twenty publishes a second.
    const activity = make();
    let publishes = 0;
    const stop = activity.subscribe(() => {
      publishes += 1;
    });
    publishes = 0;
    const sessions = Array.from({ length: 20 }, (_, i) => `term-${i}`);
    for (let tick = 0; tick < 10; tick += 1) {
      now += 10;
      for (const session of sessions) activity.output(session);
    }
    expect(publishes).toBe(1);
    now += ACTIVITY_PUBLISH_MS;
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(publishes).toBe(2);
    for (const session of sessions)
      expect(get(activity).get(session)?.lastOutputAt).toBe(1_000_000 + 100);
    stop();
  });

  it("treats a title change as a sign of life and keeps the title clean", () => {
    const activity = make();
    activity.title("term-1", "\x1b]0;✳ Fixing the importer\x07");
    expect(get(activity).get("term-1")).toMatchObject({
      title: "]0;✳ Fixing the importer",
      lastOutputAt: now,
    });
    activity.title("term-2", "x".repeat(1000));
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(get(activity).get("term-2")?.title?.length).toBe(120);
  });

  it("forgets a session that ended, and ignores ids that are not session ids", () => {
    const activity = make();
    activity.output("term-1");
    activity.forget("term-1");
    expect(get(activity).has("term-1")).toBe(false);
    activity.output("../../etc");
    activity.output("");
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    expect(get(activity).size).toBe(0);
  });

  it("stays bounded, giving way the longest-quiet session first", () => {
    const activity = make();
    for (let i = 0; i < MAX_TRACKED_ACTIVITY + 25; i += 1) {
      now += 1;
      activity.output(`term-${i}`);
    }
    vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS);
    const tracked = get(activity);
    expect(tracked.size).toBe(MAX_TRACKED_ACTIVITY);
    expect(tracked.has("term-0")).toBe(false);
    expect(tracked.has(`term-${MAX_TRACKED_ACTIVITY + 24}`)).toBe(true);
  });
});

describe("what answers a request", () => {
  const ask = {
    session: "term-1",
    channel: "hook",
    event: "permission_request",
    detail: "Bash: cargo test",
  };

  it("clears on the notifier's word that it was answered, and only then", () => {
    let now = 1_000;
    const activity = createSessionActivity(() => now);
    activity.announce(ask);
    for (const event of ["prompt_submitted", "tool_finished", "session_ended"]) {
      activity.announce(ask);
      now += 1;
      expect(
        activity.announce({ session: "term-1", channel: "hook", event, detail: "ignored" }),
      ).toBe(true);
      expect(get(activity).get("term-1")?.attention, event).toBeNull();
    }
  });

  it("mirrors the notifier, which decides what replaces what", () => {
    // The notifier folds a bell into the request it repeats; one it does
    // announce as a bare signal is one it decided stands.
    const activity = createSessionActivity(() => 5);
    activity.announce(ask);
    activity.announce({ ...ask, event: "error", detail: "rate_limit" });
    expect(get(activity).get("term-1")?.attention?.kind).toBe("error");
    activity.announce({ session: "term-1", channel: "bell", event: null, detail: null });
    expect(get(activity).get("term-1")?.attention?.kind).toBe("signalled");
  });

  it("says when typing answered something, so typing alone costs nothing", () => {
    const activity = createSessionActivity(() => 5);
    expect(activity.input("term-1", "y")).toBe(false);
    activity.announce(ask);
    expect(activity.input("term-1", "\x1b[I")).toBe(false);
    expect(activity.input("term-1", "y")).toBe(true);
    expect(activity.input("term-1", "y")).toBe(false);
  });

  it("replays only sessions not announced since the snapshot was asked for", () => {
    let now = 100;
    const activity = createSessionActivity(() => now);
    const since = now;
    now = 150;
    // Answered after the page started listening, before the snapshot arrived.
    activity.announce(ask);
    activity.announce({ session: "term-1", channel: "hook", event: "prompt_submitted" });
    const snapshot = [
      { ...ask, age_ms: 10 },
      { session: "term-2", channel: "hook", event: "turn_finished", detail: null, age_ms: 40 },
    ];
    expect(activity.replay(snapshot, since)).toBe(1);
    expect(get(activity).get("term-1")?.attention).toBeNull();
    expect(get(activity).get("term-2")?.attention).toMatchObject({ kind: "finished", at: 110 });
  });

  it("refuses a hostile snapshot without throwing", () => {
    const activity = createSessionActivity(() => 1_000);
    for (const raw of [
      null,
      {},
      "x",
      [
        null,
        7,
        { session: "../x" },
        { session: "term-1", channel: "hook", event: "prompt_submitted" },
      ],
    ]) {
      expect(activity.replay(raw, 0)).toBe(0);
    }
    // An absurd or negative age does not reach back past a week or forward in time.
    activity.replay(
      [
        { ...ask, age_ms: Number.MAX_SAFE_INTEGER },
        { ...ask, session: "term-2", age_ms: -5 },
      ],
      0,
    );
    expect(get(activity).get("term-1")?.attention?.at).toBe(1_000 - 7 * 24 * 60 * 60 * 1000);
    expect(get(activity).get("term-2")?.attention?.at).toBe(1_000);
    // Bounded however long the list.
    const flood = Array.from({ length: MAX_TRACKED_ACTIVITY * 10 }, (_, i) => ({
      ...ask,
      session: `term-${i}`,
    }));
    activity.replay(flood, 0);
    expect(get(activity).size).toBeLessThanOrEqual(MAX_TRACKED_ACTIVITY);
  });

  it("binds before it catches up, and a failed catch-up does not undo the listener", async () => {
    const order: string[] = [];
    const listen = async () => {
      order.push("listen");
      return () => {};
    };
    const activity = createSessionActivity(() => 1);
    const unlisten = await bindAttention(listen, activity, async () => {
      order.push("standing");
      return [];
    });
    expect(order).toEqual(["listen", "standing"]);
    expect(typeof unlisten).toBe("function");
    let reported: unknown = null;
    const kept = await bindAttention(
      listen,
      activity,
      async () => {
        throw new Error("host gone");
      },
      (error) => {
        reported = error;
      },
    );
    expect(typeof kept).toBe("function");
    expect(String(reported)).toContain("host gone");
  });

  it("cleans every row of the shared table exactly as the Rust cleaner does", () => {
    // `src-tauri/src/alerts/text_tests.rs` reads the same file and asserts the
    // same `clean` column against `alerts::text::sanitize`.
    const table = JSON.parse(
      readFileSync(join(here, "../../../scripts/fixtures/sanitize-cases.json"), "utf8"),
    ) as {
      cases: Array<{ name: string; input: string; clean: string }>;
    };
    expect(table.cases.length).toBeGreaterThanOrEqual(15);
    for (const row of table.cases) {
      expect(clean(row.input, 240) ?? "", row.name).toBe(row.clean);
    }
    const names = table.cases.map((row) => row.input).join("");
    for (const probe of ["‮", "⁦", "⁩", "​", "‏", "﻿", "\u{e0001}", ""]) {
      expect(
        names.includes(probe),
        `no row exercises U+${probe.codePointAt(0)!.toString(16)}`,
      ).toBe(true);
    }
  });

  it("holds every attention and title path to that cleaner", () => {
    const activity = createSessionActivity(() => 10);
    activity.announce({
      session: "term-1",
      channel: "hook",
      event: "permission_prompt",
      detail: "rm‮ -rf​ /",
    });
    expect(get(activity).get("term-1")?.attention?.detail).toBe("rm -rf /");
    activity.title("term-1", "⁦build⁩﻿ ok");
    expect(get(activity).get("term-1")?.title).toBe("build ok");
  });

  it("leaves a bell and a finished agent out of asksForReader by default", () => {
    expect(
      [..."needs-you error signalled finished".split(" "), null].map((kind) =>
        asksForReader(kind as never),
      ),
    ).toEqual([true, true, false, false, false]);
  });

  describe("the bell setting", () => {
    afterEach(() => setSignalledAsksForReader(false));

    it("with the bell setting on, signalled is an ask; off drops signalled while needs-you/error stay", () => {
      setSignalledAsksForReader(true);
      expect(
        [..."needs-you error signalled finished".split(" "), null].map((kind) =>
          asksForReader(kind as never),
        ),
      ).toEqual([true, true, true, false, false]);
      setSignalledAsksForReader(false);
      expect(asksForReader("signalled")).toBe(false);
      expect(asksForReader("needs-you")).toBe(true);
      expect(asksForReader("error")).toBe(true);
    });
  });

  describe("Antigravity peer auto-wake invariants", () => {
    it("latches dirtyPrompt on any human keystroke (including Backspace and Escape) and clears only on prompt_submitted", () => {
      let now = 10_000;
      const activity = createSessionActivity(() => now);
      const convId = "11111111-2222-4333-8444-555555555555";
      activity.announce({
        session: "term-agy",
        channel: "hook",
        event: "turn_finished",
        fully_idle: true,
        provider_session_id: convId.toUpperCase(),
      });
      expect(get(activity).get("term-agy")).toMatchObject({
        fullyIdle: true,
        dirtyPrompt: false,
        providerSessionId: convId,
      });

      // Terminal reply does NOT set dirtyPrompt.
      activity.input("term-agy", "\x1b[I");
      expect(get(activity).get("term-agy")?.dirtyPrompt).toBe(false);

      // Typing half a prompt latches dirtyPrompt; Backspace and Escape MUST NOT clear it!
      now += 100;
      activity.input("term-agy", "fix");
      expect(get(activity).get("term-agy")?.dirtyPrompt).toBe(true);
      now += 50;
      activity.input("term-agy", "\x7f\x7f\x7f");
      expect(get(activity).get("term-agy")?.dirtyPrompt).toBe(true);
      now += 50;
      activity.input("term-agy", "\x1b");
      expect(get(activity).get("term-agy")?.dirtyPrompt).toBe(true);

      // Even after >=3s silence, dirtyPrompt blocks auto-wake.
      now += PEER_QUIESCENCE_MS + 500;
      expect(
        canAutoWakePeerInbox({
          autoWake: true,
          activity: get(activity).get("term-agy"),
          foregroundProcess: "agy",
          inboxGeneration: 1,
          attemptedGeneration: 0,
          now,
        }),
      ).toBe(false);

      // PreInvocation (`prompt_submitted`) clears dirtyPrompt and fullyIdle and stamps lastPromptSubmittedAt.
      now += 100;
      activity.announce({
        session: "term-agy",
        channel: "hook",
        event: "prompt_submitted",
        fully_idle: false,
        provider_session_id: convId,
      });
      expect(get(activity).get("term-agy")).toMatchObject({
        dirtyPrompt: false,
        fullyIdle: false,
        lastPromptSubmittedAt: now,
        providerSessionId: convId,
      });
    });

    it("enforces all 5 Verdict 2 invariants in canAutoWakePeerInbox", () => {
      let now = 50_000;
      const activity = createSessionActivity(() => now);
      activity.output("term-agy");
      activity.announce({
        session: "term-agy",
        channel: "hook",
        event: "turn_finished",
        fully_idle: true,
      });
      const snap = () => get(activity).get("term-agy");

      // Invariant 4: <3s output silence -> false
      expect(
        canAutoWakePeerInbox({
          autoWake: true,
          activity: snap(),
          foregroundProcess: "agy",
          inboxGeneration: 1,
          attemptedGeneration: 0,
          now: now + PEER_QUIESCENCE_MS - 1,
        }),
      ).toBe(false);

      now += PEER_QUIESCENCE_MS;
      // All 5 hold -> true
      expect(
        canAutoWakePeerInbox({
          autoWake: true,
          activity: snap(),
          foregroundProcess: "agy",
          inboxGeneration: 1,
          attemptedGeneration: 0,
          now,
        }),
      ).toBe(true);

      // Invariant 1: autoWake off -> false
      expect(
        canAutoWakePeerInbox({
          autoWake: false,
          activity: snap(),
          foregroundProcess: "agy",
          inboxGeneration: 1,
          attemptedGeneration: 0,
          now,
        }),
      ).toBe(false);

      // Invariant 2: foreground is zsh (post-exit shell) -> false
      expect(
        canAutoWakePeerInbox({
          autoWake: true,
          activity: snap(),
          foregroundProcess: "zsh",
          inboxGeneration: 1,
          attemptedGeneration: 0,
          now,
        }),
      ).toBe(false);

      // Invariant 5: single-shot per inboxGeneration -> false once attempted
      expect(
        canAutoWakePeerInbox({
          autoWake: true,
          activity: snap(),
          foregroundProcess: "agy",
          inboxGeneration: 1,
          attemptedGeneration: 1,
          now,
        }),
      ).toBe(false);
    });
  });

  describe("spinner frame normalization on sessionActivity.title", () => {
    it("strips Braille/quarter-circle spinner glyphs without republishing unchanged titles while preserving static icons", async () => {
      const { stripTitleSpinner } = await import("./sessionActivity");
      expect(stripTitleSpinner("⠋ Running tests")).toBe("Running tests");
      expect(stripTitleSpinner("Running tests ◓")).toBe("Running tests");
      expect(stripTitleSpinner("✳ Reviewing diff")).toBe("✳ Reviewing diff");
      expect(stripTitleSpinner("⠋")).toBe("");
      expect(stripTitleSpinner("✢ Refactoring split panes")).toBe("Refactoring split panes");
      expect(stripTitleSpinner("✶ Refactoring split panes")).toBe("Refactoring split panes");
      expect(stripTitleSpinner("✻ Refactoring split panes")).toBe("Refactoring split panes");
      expect(stripTitleSpinner("✽ Refactoring split panes")).toBe("Refactoring split panes");
      expect(stripTitleSpinner("· Refactoring split panes")).toBe("Refactoring split panes");
      expect(stripTitleSpinner("Refactoring split panes ✻")).toBe("Refactoring split panes");
      expect(stripTitleSpinner("✶")).toBe("");
      expect(stripTitleSpinner("·")).toBe("");
      expect(stripTitleSpinner("✳ All tests green")).toBe("✳ All tests green");
      expect(stripTitleSpinner("api · worker")).toBe("api · worker");
      expect(stripTitleSpinner("·claude")).toBe("·claude");

      vi.useFakeTimers();
      try {
        let now = 20_000;
        const activity = createSessionActivity(() => now);
        let publishes = 0;
        const stop = activity.subscribe(() => {
          publishes += 1;
        });
        publishes = 0;

        activity.title("term-spin", "⠋ Compiling crate");
        expect(publishes).toBe(1);
        expect(get(activity).get("term-spin")?.title).toBe("Compiling crate");

        // Within ACTIVITY_PUBLISH_MS (9 Braille frames + 5 starburst/dot frames at 50ms = 700ms < 1000ms), zero republishes or scheduled timers fire!
        for (const glyph of ["⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]) {
          now += 50;
          activity.title("term-spin", `${glyph} Compiling crate`);
        }
        vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS * 2);
        expect(publishes).toBe(1);
        expect(get(activity).get("term-spin")?.title).toBe("Compiling crate");

        // Starburst and dot frames immediately following do not republish either.
        const beforeStarburst = publishes;
        for (const glyph of ["·", "✢", "✶", "✻", "✽"]) {
          now += 50;
          activity.title("term-spin", `${glyph} Compiling crate`);
        }
        expect(publishes).toBe(beforeStarburst);
        expect(get(activity).get("term-spin")?.title).toBe("Compiling crate");

        // Across multiple seconds of spinner frames, liveness heartbeats stay bounded to <= 1/sec while title stays normalized.
        for (const glyph of ["◐", "◓", "◑", "◒"]) {
          now += 400;
          activity.title("term-spin", `${glyph} Compiling crate`);
        }
        vi.advanceTimersByTime(ACTIVITY_PUBLISH_MS * 2);
        expect(publishes).toBeLessThanOrEqual(3);
        expect(get(activity).get("term-spin")?.title).toBe("Compiling crate");

        // Actual title change publishes cleanly.
        const beforeChange = publishes;
        now += ACTIVITY_PUBLISH_MS;
        activity.title("term-spin", "✳ All tests green");
        expect(publishes).toBe(beforeChange + 1);
        expect(get(activity).get("term-spin")?.title).toBe("✳ All tests green");
        stop();
      } finally {
        vi.useRealTimers();
      }
    });
  });

  describe("native hook attention bridging to split/pill agent status", () => {
    it("maps needs-you, error, finished, and opt-in bell attention to agent status and zoomed hidden-sibling warnings", async () => {
      const { activityAttentionLabel, activityToAgentStatus } = await import("./sessionActivity");
      const { splitPane, summarizeHiddenSplitSiblings } = await import("./splitTree");
      const activity = createSessionActivity(() => 50_000);

      activity.announce({
        session: "pty-claude",
        channel: "claude-hooks",
        event: "permission_prompt",
        detail: "Bash: cargo test",
      });
      const mappedBlocked = activityToAgentStatus(get(activity).get("pty-claude"));
      expect(mappedBlocked).toEqual({ state: "blocked", detail: "Bash: cargo test" });
      expect(activityAttentionLabel(get(activity).get("pty-claude"))).toBe("Needs input");

      // Drives zoomed hidden-sibling alert even when no Herdr OSC 7501 sequence was emitted
      const tree = splitPane(null, "pane-1", "pane-2", "row");
      const summary = summarizeHiddenSplitSiblings(tree, "pane-1", new Set(), {
        "pane-2": mappedBlocked,
      });
      expect(summary.blockedCount).toBe(1);
      expect(summary.badgeLabel).toBe("Needs input");
      expect(summary.tone).toBe("warn");
      expect(summary.urgentPaneId).toBe("pane-2");

      // Error and finished mappings
      activity.announce({
        session: "pty-claude",
        channel: "claude-hooks",
        event: "error",
      });
      expect(activityToAgentStatus(get(activity).get("pty-claude"))).toEqual({
        state: "error",
        detail: "Stopped on an error",
      });
      expect(activityAttentionLabel(get(activity).get("pty-claude"))).toBe("Failed");

      activity.announce({
        session: "pty-claude",
        channel: "claude-hooks",
        event: "turn_finished",
      });
      expect(activityToAgentStatus(get(activity).get("pty-claude"))).toEqual({
        state: "done",
        detail: "Finished its turn",
      });
      expect(activityAttentionLabel(get(activity).get("pty-claude"))).toBeNull();

      // Bell (`signalled`) respects `setSignalledAsksForReader`
      setSignalledAsksForReader(false);
      activity.announce({
        session: "pty-bell",
        channel: "bell",
      });
      expect(activityToAgentStatus(get(activity).get("pty-bell"))).toBeNull();
      setSignalledAsksForReader(true);
      try {
        expect(activityToAgentStatus(get(activity).get("pty-bell"))).toEqual({
          state: "blocked",
          detail: "Signalled",
        });
      } finally {
        setSignalledAsksForReader(false);
      }
    });
  });

  describe("F10 urgency classification, idle_prompt, and dismiss transitions", () => {
    afterEach(() => setSignalledAsksForReader(false));

    it("treats idle_prompt as informational finished rather than blocking", async () => {
      const { activityAttentionLabel, activityToAgentStatus } = await import("./sessionActivity");
      const parsed = parseAttention(
        {
          session: "term-idle",
          channel: "hook",
          event: "idle_prompt",
          urgency: "informational",
          at: 42_000,
        },
        99_000,
      );
      expect(parsed).toEqual({
        session: "term-idle",
        attention: {
          kind: "finished",
          urgency: "informational",
          event: "idle_prompt",
          channel: "hook",
          label: "Waiting for you",
          detail: null,
          at: 42_000,
        },
      });
      expect(asksForReader(parsed?.attention)).toBe(false);
      expect(asksForReader(parsed?.attention?.kind)).toBe(false);
      expect(isBlockingAttention(parsed?.attention)).toBe(false);
      expect(isInformationalAttention(parsed?.attention)).toBe(true);
      expect(
        activityToAgentStatus({ lastOutputAt: null, title: null, attention: parsed!.attention }),
      ).toEqual({
        state: "done",
        detail: "Waiting for you",
      });
      expect(
        activityAttentionLabel({ lastOutputAt: null, title: null, attention: parsed!.attention }),
      ).toBeNull();
    });

    it("preserves M3a Attention payload fields and handles event-less urgency values", () => {
      expect(
        parseAttention(
          {
            session: "term-osc",
            channel: "osc9",
            event: null,
            urgency: "informational",
            detail: "Build finished",
            at: 12_345,
          },
          50_000,
        ),
      ).toEqual({
        session: "term-osc",
        attention: {
          kind: "signalled",
          urgency: "informational",
          event: null,
          channel: "osc9",
          label: "Signalled",
          detail: "Build finished",
          at: 12_345,
        },
      });

      expect(
        parseAttention(
          {
            session: "term-osc",
            channel: "osc7501",
            event: null,
            urgency: "blocking",
            detail: "Approve",
          },
          5_000,
        ),
      ).toEqual({
        session: "term-osc",
        attention: {
          kind: "needs-you",
          urgency: "blocking",
          event: null,
          channel: "osc7501",
          label: "Needs your input",
          detail: "Approve",
          at: 5_000,
        },
      });

      expect(
        parseAttention(
          {
            session: "term-osc",
            channel: "osc7501",
            event: null,
            urgency: "error",
            detail: "Crashed",
          },
          5_000,
        ),
      ).toEqual({
        session: "term-osc",
        attention: {
          kind: "error",
          urgency: "error",
          event: null,
          channel: "osc7501",
          label: "Stopped on an error",
          detail: "Crashed",
          at: 5_000,
        },
      });

      expect(
        parseAttention(
          { session: "term-osc", channel: "osc7501", event: null, urgency: "clear" },
          5_000,
        ),
      ).toEqual({
        session: "term-osc",
        attention: null,
      });

      // Unknown/malformed urgency with event: null defaults safely to informational signalled.
      expect(
        parseAttention(
          { session: "term-osc", channel: "bell", event: null, urgency: "unknown_future", at: 0 },
          7_777,
        ),
      ).toEqual({
        session: "term-osc",
        attention: {
          kind: "signalled",
          urgency: "informational",
          event: null,
          channel: "bell",
          label: "Signalled",
          detail: null,
          at: 7_777,
        },
      });
    });

    it("hydrates urgency, event, and channel across StandingAttention replay", () => {
      const activity = createSessionActivity(() => 100_000);
      const applied = activity.replay(
        [
          {
            session: "s-block",
            channel: "hook",
            event: "permission_request",
            detail: "Bash: rm",
            age_ms: 1_000,
          },
          { session: "s-idle", channel: "hook", event: "idle_prompt", detail: null, age_ms: 2_000 },
          {
            session: "s-done",
            channel: "hook",
            event: "turn_finished",
            detail: "Done",
            age_ms: 3_000,
          },
          { session: "s-err", channel: "hook", event: "error", detail: "API 500", age_ms: 4_000 },
          { session: "s-osc", channel: "osc9", event: null, detail: "Tests green", age_ms: 5_000 },
        ],
        0,
      );
      expect(applied).toBe(5);
      const map = get(activity);
      expect(map.get("s-block")?.attention).toMatchObject({
        urgency: "blocking",
        event: "permission_request",
        channel: "hook",
        at: 99_000,
      });
      expect(map.get("s-idle")?.attention).toMatchObject({
        kind: "finished",
        urgency: "informational",
        event: "idle_prompt",
        channel: "hook",
        at: 98_000,
      });
      expect(map.get("s-done")?.attention).toMatchObject({
        kind: "finished",
        urgency: "informational",
        event: "turn_finished",
        channel: "hook",
        at: 97_000,
      });
      expect(map.get("s-err")?.attention).toMatchObject({
        kind: "error",
        urgency: "error",
        event: "error",
        channel: "hook",
        at: 96_000,
      });
      expect(map.get("s-osc")?.attention).toMatchObject({
        kind: "signalled",
        urgency: "informational",
        event: null,
        channel: "osc9",
        at: 95_000,
      });
    });

    it("provides pure M4 urgency helpers independent of global bell state", () => {
      setSignalledAsksForReader(false);
      const bellAttention = {
        kind: "signalled" as const,
        urgency: "informational" as const,
        event: null,
        channel: "bell",
        label: "Signalled",
        detail: null,
        at: 1,
      };
      expect(classifyAttentionUrgency(bellAttention, false)).toBe("informational");
      expect(classifyAttentionUrgency(bellAttention, true)).toBe("blocking");
      expect(asksForReader(bellAttention, false)).toBe(false);
      expect(asksForReader(bellAttention, true)).toBe(true);
      expect(isBlockingAttention(bellAttention, false)).toBe(false);
      expect(isBlockingAttention(bellAttention, true)).toBe(true);
      expect(isInformationalAttention(bellAttention, false)).toBe(true);
      expect(isInformationalAttention(bellAttention, true)).toBe(false);

      // Explicit global override does not leak into explicit 2-arg calls.
      setSignalledAsksForReader(true);
      expect(asksForReader(bellAttention, false)).toBe(false);
      expect(isInformationalAttention(bellAttention, false)).toBe(true);

      // Error is asksForReader=true, isBlockingAttention=false, isInformationalAttention=false.
      expect(classifyAttentionUrgency("error")).toBe("error");
      expect(asksForReader("error")).toBe(true);
      expect(isBlockingAttention("error")).toBe(false);
      expect(isInformationalAttention("error")).toBe(false);

      // Legacy fixture without urgency/event/channel falls back cleanly.
      expect(
        classifyAttentionUrgency({ kind: "needs-you", label: "Ask", detail: null, at: 1 }),
      ).toBe("blocking");
      expect(classifyAttentionUrgency(null)).toBeNull();
      expect(isBlockingAttention(undefined)).toBe(false);
      expect(isInformationalAttention(undefined)).toBe(false);
    });

    it("dismiss() clears informational notifications while preserving agent state and refusing blocking asks", () => {
      let now = 20_000;
      const activity = createSessionActivity(() => now);
      const convId = "11111111-2222-4333-8444-555555555555";

      // Antigravity turn_finished with fully_idle + dirtyPrompt + title + output
      activity.output("term-agy");
      activity.title("term-agy", "Reviewing code");
      activity.announce({
        session: "term-agy",
        channel: "hook",
        event: "turn_finished",
        detail: "Plan ready",
        fully_idle: true,
        provider_session_id: convId,
      });
      now += 100;
      expect(activity.dismiss("term-agy")).toBe(true);
      const afterDismiss = get(activity).get("term-agy");
      expect(afterDismiss?.attention).toBeNull();
      expect(afterDismiss?.fullyIdle).toBe(true);
      expect(afterDismiss?.providerSessionId).toBe(convId);
      expect(afterDismiss?.title).toBe("Reviewing code");
      expect(afterDismiss?.lastOutputAt).toBe(20_000);

      // Subsequent replay from before dismiss MUST NOT resurrect the dismissed notification.
      expect(
        activity.replay(
          [
            {
              session: "term-agy",
              channel: "hook",
              event: "turn_finished",
              detail: "Plan ready",
              age_ms: 50,
            },
          ],
          20_050,
        ),
      ).toBe(0);
      expect(get(activity).get("term-agy")?.attention).toBeNull();

      // Dismisses idle_prompt, agent_completed, and passive osc9/bell.
      for (const payload of [
        { session: "s-idle", channel: "hook", event: "idle_prompt" },
        { session: "s-done", channel: "hook", event: "agent_completed" },
        { session: "s-osc9", channel: "osc9", event: null, detail: "Build ok" },
        { session: "s-bell", channel: "bell", event: null },
      ]) {
        activity.announce(payload);
        expect(activity.dismiss(payload.session), payload.session).toBe(true);
        expect(get(activity).get(payload.session)?.attention).toBeNull();
      }

      // Refuses blocking/error asks and invalid/empty sessions.
      for (const event of [
        "permission_prompt",
        "permission_request",
        "agent_needs_input",
        "elicitation_dialog",
        "elicitation_url_dialog",
        "error",
      ]) {
        activity.announce({ session: "s-block", channel: "hook", event, detail: "Action needed" });
        expect(activity.dismiss("s-block"), event).toBe(false);
        expect(get(activity).get("s-block")?.attention).not.toBeNull();
      }

      // Refuses signalled when bellAsksForReader is enabled.
      activity.announce({ session: "s-bell-ask", channel: "bell", event: null });
      setSignalledAsksForReader(true);
      expect(activity.dismiss("s-bell-ask")).toBe(false);
      expect(get(activity).get("s-bell-ask")?.attention?.kind).toBe("signalled");

      expect(activity.dismiss("missing-session")).toBe(false);
      expect(activity.dismiss("../bad")).toBe(false);
    });

    it("rejects out-of-range Date timestamps (> 8.64e15) in parseAttention and falls back to clock now", () => {
      const now = 1_700_000_000_000;
      const parsed = parseAttention(
        {
          session: "s-overflow",
          channel: "hook",
          event: "permission_prompt",
          detail: "Approve",
          at: 8_700_000_000_000_000,
        },
        now,
      );
      expect(parsed?.attention?.at).toBe(now);
      const valid = parseAttention(
        {
          session: "s-valid",
          channel: "hook",
          event: "permission_prompt",
          detail: "Approve",
          at: 1_700_000_000_123,
        },
        now,
      );
      expect(valid?.attention?.at).toBe(1_700_000_000_123);
    });
  });
});
