import { describe, expect, it } from "vitest";
import { EditorState } from "@codemirror/state";
import { blameLinesField, formatBlameRelativeDate, setBlameLinesEffect } from "./blameGutter";
import type { BlameLine } from "../files/types";

describe("blameGutter", () => {
  it("stores blame lines indexed by 1-based line number via StateEffect", () => {
    const lines: BlameLine[] = [
      {
        line_no: 1,
        commit_id: "abcdef1234567890",
        author_name: "Ada",
        author_email: "ada@example.com",
        timestamp: 1_700_000_000,
        content: "const x = 1;",
      },
      {
        line_no: 2,
        commit_id: "0000000000000000000000000000000000000000",
        author_name: "Not Committed Yet",
        author_email: "not.committed.yet",
        timestamp: 0,
        content: "const y = 2;",
      },
    ];

    let state = EditorState.create({
      doc: "const x = 1;\nconst y = 2;",
      extensions: [blameLinesField],
    });
    expect(state.field(blameLinesField).byLine.size).toBe(0);

    state = state.update({
      effects: setBlameLinesEffect.of({ lines, nowMs: 1_700_003_600_000 }),
    }).state;

    const data = state.field(blameLinesField);
    expect(data.byLine.size).toBe(2);
    expect(data.byLine.get(1)?.author_name).toBe("Ada");
    expect(data.byLine.get(2)?.line_no).toBe(2);
  });

  it("formats compact relative dates for blame gutter rows", () => {
    const now = 1_700_000_000_000;
    expect(formatBlameRelativeDate(0, now)).toBe("");
    expect(formatBlameRelativeDate(now / 1000 - 30, now)).toBe("now");
    expect(formatBlameRelativeDate(now / 1000 - 120, now)).toBe("2m");
    expect(formatBlameRelativeDate(now / 1000 - 7200, now)).toBe("2h");
    expect(formatBlameRelativeDate(now / 1000 - 86400 * 5, now)).toBe("5d");
    expect(formatBlameRelativeDate(now / 1000 - 86400 * 60, now)).toBe("2mo");
    expect(formatBlameRelativeDate(now / 1000 - 86400 * 400, now)).toBe("1y");
  });
});
