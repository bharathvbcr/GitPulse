// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { wallClockBudget } from "../../testing/wallClock";
import {
  activeRange,
  applyMirrors,
  expandSnippet,
  mirrorChanges,
  moveSession,
  sessionHolds,
  startSession,
  stepSession,
  type SnippetSession,
} from "./snippets";

const context = { filePath: "src/lib/thing.test.ts", now: new Date(2026, 0, 5, 7, 8, 9), random: () => 0.5 };
const expand = (body: string, extra = {}) => expandSnippet(body, { ...context, ...extra })!;
const texts = (body: string, extra = {}) => {
  const { text, stops } = expand(body, extra);
  return stops.map((stop) => [stop.index, ...stop.ranges.map((r) => text.slice(r.from, r.to))]);
};

describe("expandSnippet", () => {
  it("refuses stops that double the work at every level without adding text", () => {
    const body = Array.from({ length: 40 }, (_, i) => `\${${i + 1}:$${i + 2}$${i + 2}}`).join("");
    expect(body.length).toBeLessThan(1_000);
    expect(expandSnippet(body, context)).toBeNull();
  });

  it("walks stops in number order with $0 last, adding one when there is none", () => {
    expect(expand("for ($2; $1) {$0}").text).toBe("for (; ) {}");
    expect(expand("for ($2; $1) {$0}").stops.map((s) => s.index)).toEqual([1, 2, 0]);
    expect(expand("a$1b").stops.at(-1)).toMatchObject({ index: 0, ranges: [{ from: 2, to: 2 }] });
  });

  it("repeats a default wherever the stop appears, even before it", () => {
    expect(expand("$1 = ${1:name}; $1").text).toBe("name = name; name");
    // The one with the default is typed in, so it is first.
    expect(expand("$1 = ${1:name}").stops[0].ranges[0]).toMatchObject({ from: 7, to: 11 });
  });

  it("nests defaults", () => {
    expect(texts("${1:a ${2:b} c}$0")).toEqual([[1, "a b c"], [2, "b"], [0, ""]]);
  });

  it("offers choices and starts on the first", () => {
    const { text, stops } = expand("${1|one,two\\,2,three|}");
    expect(text).toBe("one");
    expect(stops[0].choices).toEqual(["one", "two,2", "three"]);
  });

  it("fills in variables, and falls back to the default or the name", () => {
    expect(expand("$TM_FILENAME ${TM_FILENAME_BASE} $TM_DIRECTORY").text).toBe("thing.test.ts thing.test src/lib");
    expect(expand("$CURRENT_YEAR-$CURRENT_MONTH-$CURRENT_DATE $CURRENT_HOUR").text).toBe("2026-01-05 07");
    expect(expand("${TM_SELECTED_TEXT:none} ${NO_SUCH:dflt} $NO_SUCH").text).toBe("none dflt NO_SUCH");
    expect(expand("$TM_SELECTED_TEXT", { selectedText: "picked" }).text).toBe("picked");
    expect(expand("$UUID").text).toMatch(/^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/);
  });

  it("drops a transform and keeps the text it would have changed", () => {
    expect(expand("${TM_FILENAME/(.*)\\.(.{2,3})\\..+$/${1:/upcase}/}!").text).toBe("thing.test.ts!");
    expect(expand("${1:ab} ${1/(.*)/${1:/upcase}/g}").text).toBe("ab ab");
  });

  it("reads escapes, and takes malformed syntax as text", () => {
    expect(expand("\\$1 \\} \\\\ $ ${ ${1 ${1:open").text).toBe("$1 } \\ $ ${ ${1 ${1:open");
    expect(expand("a\\nb").text).toBe("a\\nb");
  });

  it("indents continuation lines and turns tabs into the file's unit", () => {
    expect(expand("if {\n\t$0\n}", { indentation: "  ", indentUnit: "    " }).text).toBe("if {\n      \n  }");
  });

  it("does not follow a stop into itself", () => {
    expect(expand("${1:a$1b}").text).toBe("ab");
  });

  it("refuses a body that expands without bound, and survives deep nesting", () => {
    const bomb = "${1:aaaaaaaaaa}" + Array.from({ length: 40 }, (_, i) => `\${${i + 2}:$${i + 1}$${i + 1}}`).join("");
    const started = performance.now();
    expect(expandSnippet(bomb, context)).toBeNull();
    expect(performance.now() - started).toBeLessThan(wallClockBudget(2_000));
    for (const opening of ["${1:", "${1|", "${1/a/"]) {
      const body = opening.repeat(5_000);
      expect(expandSnippet(body, context)?.text).toBe(body);
    }
    expect(performance.now() - started).toBeLessThan(wallClockBudget(4_000));
  });
});

/** Types `value` over the active stop the way the editor does, mirrors included. */
function typeInStop(text: string, session: SnippetSession, value: string): { text: string; session: SnippetSession } {
  const range = activeRange(session);
  const change = { from: range.from, to: range.to, insert: value };
  let next = text.slice(0, change.from) + value + text.slice(change.to);
  let moved = moveSession(session, change)!;
  const mirrors = mirrorChanges(moved, next);
  moved = applyMirrors(moved, mirrors);
  for (const mirror of [...mirrors].reverse()) next = next.slice(0, mirror.from) + mirror.insert + next.slice(mirror.to);
  return { text: next, session: moved };
}

describe("a snippet session", () => {
  const start = (body: string, before = "") => {
    const expanded = expand(body);
    return { text: before + expanded.text, session: startSession(expanded, before.length)! };
  };

  it("has nothing to walk when only $0 is there", () => {
    expect(startSession(expand("a$0b"), 0)).toBeNull();
  });

  it("keeps repeats and later stops in step while a stop is typed in", () => {
    let { text, session } = start("${1:i} < ${2:n}; $1++ $0", ">> ");
    ({ text, session } = typeInStop(text, session, "index"));
    expect(text).toBe(">> index < n; index++ ");
    session = stepSession(session, 1)!;
    expect(text.slice(activeRange(session).from, activeRange(session).to)).toBe("n");
    ({ text, session } = typeInStop(text, session, "len"));
    session = stepSession(session, 1)!;
    expect(activeRange(session).from).toBe(text.length);
    expect(stepSession(session, 1)).toBeNull();
  });

  it("tells adjacent empty stops apart", () => {
    let { text, session } = start("$1$2$3");
    for (const word of ["a", "bb", "c"]) {
      ({ text, session } = typeInStop(text, session, word));
      session = stepSession(session, 1)!;
    }
    expect(text).toBe("abbc");
    expect(activeRange(session).from).toBe(4);
  });

  it("grows a stop around the one being typed in, and drops the stops typed over", () => {
    let { text, session } = start("${1:a ${2:b} c} $0");
    const inner = stepSession(session, 1)!;
    const typed = typeInStop(text, inner, "longer");
    expect(typed.text.slice(typed.session.stops[0].ranges[0].from, typed.session.stops[0].ranges[0].to)).toBe("a longer c");
    ({ text, session } = typeInStop(text, session, "x"));
    expect(session.stops.map((stop) => stop.index)).toEqual([1, 0]);
    expect(text).toBe("x ");
  });

  it("ends when a change cuts across the active stop", () => {
    const { session } = start("a${1:bcd}e$0");
    expect(moveSession(session, { from: 0, to: 2, insert: "" })).toBeNull();
    expect(moveSession(session, { from: 0, to: 0, insert: "xx" })?.stops[0].ranges[0]).toMatchObject({ from: 3, to: 6 });
    expect(sessionHolds(session, 0, 0)).toBe(false);
    expect(sessionHolds(session, 2, 3)).toBe(true);
  });

  it("holds for any arrangement of stops: repeats agree and other stops keep their text", () => {
    let seed = 11;
    const pick = (n: number) => (seed = (seed * 48271) % 2147483647) % n;
    for (let round = 0; round < 1_500; round += 1) {
      const body = Array.from({ length: 1 + pick(7) }, () => {
        const n = 1 + pick(3);
        return [`$${n}`, `\${${n}:d${n}}`, "-", "ab"][pick(4)];
      }).join("");
      let { text, session } = start(body, "pre");
      if (!session) continue;
      for (;;) {
        const others = session.stops.filter((_, i) => i !== session.active).map((s) => [s.index, text.slice(s.ranges[0].from, s.ranges[0].to)]);
        const word = ["", "x", "long"][pick(3)];
        ({ text, session } = typeInStop(text, session, word));
        for (const range of session.stops[session.active].ranges) expect(text.slice(range.from, range.to), body).toBe(word);
        const after = session.stops.filter((_, i) => i !== session.active).map((s) => [s.index, text.slice(s.ranges[0].from, s.ranges[0].to)]);
        expect(after, body).toEqual(others);
        expect(text.startsWith("pre")).toBe(true);
        const next = stepSession(session, 1);
        if (!next || next.stops[next.active].index === 0) break;
        session = next;
      }
    }
  });
});
