// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { beforeEach, describe, expect, it, vi } from "vitest";

const order: string[] = [];
vi.mock("../mavi/navigate", () => ({ composeMaviThread: vi.fn(() => { order.push("compose"); }) }));
vi.mock("./taskTerminal", () => ({ openAttemptCheckout: vi.fn(async () => { order.push("open"); return true; }) }));
vi.mock("./client", async (original) => ({ ...(await original<typeof import("./client")>()), getTaskBrief: vi.fn() }));

import { composeMaviThread } from "../mavi/navigate";
import { slugFromMessage } from "../mavi/worktreeStart";
import { getTaskBrief, WorkbenchError, type TaskBrief } from "./client";
import { sendTaskToMavi } from "./maviTaskHandoff";
import { AGENT_COPY_COMPLETION } from "./taskCompose";
import { openAttemptCheckout } from "./taskTerminal";

const brief = (markdown = "# Task brief v1\n\nTask: t1") =>
  ({ id: "t1", revision: 3, markdown, task: { title: "Add retry backoff" } }) as unknown as TaskBrief;

beforeEach(() => {
  order.length = 0;
  vi.clearAllMocks();
  vi.mocked(getTaskBrief).mockResolvedValue(brief());
});

describe("sendTaskToMavi", () => {
  it("opens the task's checkout, then Manvi with the saved revision's brief", async () => {
    await expect(sendTaskToMavi({ id: "t1", revision: 3 }, "/work/app")).resolves.toBe(true);
    expect(getTaskBrief).toHaveBeenCalledWith("t1", 3);
    expect(openAttemptCheckout).toHaveBeenCalledWith({ cwd: "/work/app" });
    expect(order).toEqual(["open", "compose"]);
    const [message, options] = vi.mocked(composeMaviThread).mock.calls[0]!;
    expect(message).toBe(`Add retry backoff\n\n${AGENT_COPY_COMPLETION}\n\n# Task brief v1\n\nTask: t1`);
    expect(slugFromMessage(message!, 1)).toMatch(/^add-retry-backoff/);
    expect(options).toEqual({ newWorktree: false });
  });

  it("asks for a new worktree when the form had one selected", async () => {
    await sendTaskToMavi({ id: "t1", revision: 3 }, "/work/app", { newWorktree: true });
    expect(vi.mocked(composeMaviThread).mock.calls[0]![1]).toEqual({ newWorktree: true });
  });

  it("goes nowhere when the task changed since it was loaded, or its brief is empty", async () => {
    vi.mocked(getTaskBrief).mockRejectedValueOnce(new WorkbenchError("revision_conflict", "Reload the task"));
    await expect(sendTaskToMavi({ id: "t1", revision: 2 }, "/work/app")).rejects.toThrow("Reload the task");
    vi.mocked(getTaskBrief).mockResolvedValueOnce(brief(" "));
    await expect(sendTaskToMavi({ id: "t1", revision: 3 }, "/work/app")).rejects.toThrow("empty");
    expect(order).toEqual([]);
  });

  it("never places the brief over another repository when the checkout does not open", async () => {
    vi.mocked(openAttemptCheckout).mockResolvedValueOnce(false);
    await expect(sendTaskToMavi({ id: "t1", revision: 3 }, "/work/app")).rejects.toThrow("/work/app did not open");
    expect(composeMaviThread).not.toHaveBeenCalled();
  });

  it("opens nothing for a person who closed the sheet while the brief was read", async () => {
    await expect(sendTaskToMavi({ id: "t1", revision: 3 }, "/work/app", { wanted: () => false })).resolves.toBe(false);
    expect(order).toEqual([]);
  });
});

describe("the Send to Manvi buttons", () => {
  const read = (name: string) => readFileSync(new URL(`../components/${name}.svelte`, import.meta.url), "utf8");

  it("send through the form, whose checkout and worktree choice they use", () => {
    expect(read("TaskHandoffForm")).toContain("sendTaskToMavi({ id: taskId, revision }, path, { newWorktree: useWorktree, wanted: () => !disposed })");
    for (const [name, id] of [["TaskHandoffSheet", "task-handoff-mavi"], ["TaskAgentPanel", "task-agent-mavi"]] as const) {
      const host = read(name);
      expect(host, name).toContain(`data-testid="${id}"`);
      expect(host, name).toContain("await form?.sendToMavi()");
      expect(host, name).not.toContain("sendTaskToMavi(");
    }
  });

  it("does not hand over a task with unsaved edits, which the brief would leave out", () => {
    expect(read("TaskAgentPanel")).toContain("disabled={disabled || dirty || launching || preparePending || toMavi}");
  });
});
