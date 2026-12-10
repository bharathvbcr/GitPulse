import { describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { createAttendance } from "../terminal/attendance";
import { moveMaviAttendance } from "./notify";
import type { ToolItem } from "./types";
import MaviApproval from "../components/mavi/MaviApproval.svelte";

const opened: string[] = [];
vi.mock("./store.svelte", () => ({
  maviStore: {
    recordFor: (sessionId: string) =>
      sessionId === "mavi-1795890000000-3" ? { key: "thread-a" } : undefined,
    open: async (key: string) => {
      opened.push(key);
    },
  },
}));

describe("a Mavi banner click", () => {
  it("opens the thread that holds the session, and says false for one that is gone", async () => {
    const { showMaviSession } = await import("./navigate");
    expect(await showMaviSession("mavi-1795890000000-3")).toBe(true);
    expect(opened).toEqual(["thread-a"]);
    expect(await showMaviSession("mavi-1795890000000-9")).toBe(false);
    expect(await showMaviSession("term-1-a")).toBe(false);
    expect(opened).toEqual(["thread-a"]);
  });
});

describe("moveMaviAttendance", () => {
  it("puts only the shown thread on screen, and forgets it (never off screen) when it leaves", async () => {
    const pushed: [string[], string[]][] = [];
    const attendance = createAttendance(
      async (visible, background) => {
        pushed.push([visible, background]);
      },
      (run) => run(),
    );
    attendance.report("term-1-a", true);
    let attended = moveMaviAttendance(attendance, [], ["mavi-1-0"]);
    expect(attendance.visible()).toEqual(["term-1-a", "mavi-1-0"]);
    attended = moveMaviAttendance(attendance, attended, ["mavi-2-1"]);
    expect(attendance.visible()).toEqual(["term-1-a", "mavi-2-1"]);
    attended = moveMaviAttendance(attendance, attended, []);
    expect(attended).toEqual([]);
    expect(attendance.visible()).toEqual(["term-1-a"]);
    expect(attendance.background()).toEqual([]);
    await attendance.flush();
    expect(pushed.at(-1)).toEqual([["term-1-a"], []]);
  });

  it("does nothing when the shown thread has not changed", () => {
    const report = vi.fn();
    const forget = vi.fn();
    expect(moveMaviAttendance({ report, forget }, ["mavi-1-0"], ["mavi-1-0"])).toEqual([
      "mavi-1-0",
    ]);
    expect(report).not.toHaveBeenCalled();
    expect(forget).not.toHaveBeenCalled();
  });

  it("keeps every thread a pane shows on screen, and moves only the ones that changed", async () => {
    const pushed: [string[], string[]][] = [];
    const attendance = createAttendance(
      async (visible, background) => {
        pushed.push([visible, background]);
      },
      (run) => run(),
    );
    let attended = moveMaviAttendance(attendance, [], ["mavi-1-0", "mavi-2-1"]);
    expect(attendance.visible()).toEqual(["mavi-1-0", "mavi-2-1"]);

    const report = vi.spyOn(attendance, "report");
    const forget = vi.spyOn(attendance, "forget");
    // The second pane switches thread; the first pane's thread is left alone.
    attended = moveMaviAttendance(attendance, attended, ["mavi-1-0", "mavi-3-2"]);
    expect(forget.mock.calls).toEqual([["mavi-2-1"]]);
    expect(report.mock.calls).toEqual([["mavi-3-2", true]]);
    expect(attendance.visible()).toEqual(["mavi-1-0", "mavi-3-2"]);

    // Leaving the page forgets them all, and never reports any off screen.
    attended = moveMaviAttendance(attendance, attended, []);
    expect(attended).toEqual([]);
    expect(attendance.visible()).toEqual([]);
    expect(attendance.background()).toEqual([]);
    await attendance.flush();
    expect(pushed.at(-1)).toEqual([[], []]);
  });

  it("reports a thread once even if the same session is listed twice", () => {
    const report = vi.fn();
    const forget = vi.fn();
    expect(moveMaviAttendance({ report, forget }, [], ["mavi-1-0", "mavi-1-0"])).toEqual([
      "mavi-1-0",
    ]);
    expect(report.mock.calls).toEqual([["mavi-1-0", true]]);
  });
});

function request(name: string, input: Record<string, unknown>): ToolItem {
  return {
    kind: "tool",
    id: "toolu_1",
    turn: 1,
    name,
    input,
    partialInput: "",
    status: "running",
    result: "",
    patch: null,
    parentId: null,
    approval: { requestId: "r-1", state: "open", reason: null },
    background: false,
    startedAt: null,
  };
}

describe("the approval card in a Bypass thread", () => {
  const onAnswer = async () => {};
  const rm = request("Bash", { command: 'rm -f "$W/$f"' });

  it("says why Bypass did not cover the request", () => {
    const { body } = render(MaviApproval, {
      props: { tool: rm, root: "/repo", onAnswer, bypass: true },
    });
    expect(body).toContain("data-bypass-note");
    expect(body.replace(/\s+/g, " ")).toContain("some of its own safety checks stay on in Bypass");
  });

  it("says nothing of Bypass outside it, or on a question", () => {
    expect(
      render(MaviApproval, { props: { tool: rm, root: "/repo", onAnswer } }).body,
    ).not.toContain("data-bypass-note");
    const question = request("AskUserQuestion", { questions: [] });
    expect(
      render(MaviApproval, { props: { tool: question, root: "/repo", onAnswer, bypass: true } })
        .body,
    ).not.toContain("data-bypass-note");
  });
});
