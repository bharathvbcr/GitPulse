// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// @vitest-environment jsdom
import { flushSync, mount, unmount } from "svelte";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import AutoVerifySettings from "./AutoVerifySettings.svelte";
import TaskVerification from "./TaskVerification.svelte";
import { AUTO_VERIFY_QUESTION } from "../workbench/autoVerify";
import { decodeVerification, getVerdicts, runVerification, WAITING_LABELS } from "../workbench/verification";

const shown: { component: ReturnType<typeof mount>; target: HTMLElement }[] = [];
const settle = async () => {
  for (let i = 0; i < 8; i += 1) { await new Promise((done) => setTimeout(done, 0)); flushSync(); }
};
function render(component: Parameters<typeof mount>[0], props: Record<string, unknown>) {
  const target = document.body.appendChild(document.createElement("div"));
  shown.push({ component: mount(component, { target, props }), target });
  return target;
}
const byId = (target: HTMLElement, id: string) => target.querySelector<HTMLElement>(`[data-testid="${id}"]`);

/** The host's answers: a card's status, and a press that needs an answer until one is saved. */
let answer: boolean | null;
let waiting: string | undefined;
const workbench: { method: string; input: Record<string, unknown> }[] = [];
beforeEach(() => {
  answer = null; waiting = undefined; workbench.length = 0;
  invoke.mockReset().mockImplementation(async (command: string, args: Record<string, unknown>) => {
    if (command === "cmd_auto_verify_status") return { answer, state: answer === null ? "ask" : answer ? "send" : "off", ask: true };
    if (command === "cmd_auto_verify_save") { answer = args.enabled as boolean; return { answer, state: answer ? "send" : "off", ask: true }; }
    if (command !== "cmd_workbench_request") return null;
    const method = args.method as string;
    const input = JSON.parse(args.input as string) as Record<string, unknown>;
    workbench.push({ method, input });
    if (method === "verifications.status") return JSON.stringify({ ok: true, state: "none", stale: false, record: null, ...(waiting ? { waiting } : {}) });
    if (method === "verifications.run" && answer !== true) throw { code: "verification_needs_answer", message: "Checking this task needs your answer first, so nothing was sent." };
    return JSON.stringify({ ok: true });
  });
});
afterEach(async () => {
  for (const { component, target } of shown.splice(0)) { await unmount(component); target.remove(); }
});
const runs = () => workbench.filter((call) => call.method === "verifications.run");
const saves = () => invoke.mock.calls.filter(([command]) => command === "cmd_auto_verify_save").map(([, args]) => args);

describe("the question before Claude checks a finished task", () => {
  it("names what is sent and both ends of the answer", () => {
    for (const part of ["title and acceptance criteria", "changed paths", "32 KB of the diff", "results of local checks", "names of related tests", "read other files in that worktree"]) {
      expect(AUTO_VERIFY_QUESTION.body).toContain(part);
    }
    expect(AUTO_VERIFY_QUESTION.body).not.toMatch(/secret|redact/i);
  });

  it("answers a press with the question, and runs the check once it is allowed", async () => {
    const target = render(TaskVerification, { taskId: "t1", revision: 1 });
    await settle();
    byId(target, "task-verify")!.click();
    await settle();
    expect(runs().map((call) => call.input)).toEqual([{ id: "t1", pressed: true }]);
    expect(byId(target, "auto-verify-consent")?.textContent).toContain(AUTO_VERIFY_QUESTION.title);
    expect(byId(target, "task-verify-error")).toBeNull();
    byId(target, "auto-verify-allow")!.click();
    await settle();
    expect(saves()).toEqual([{ enabled: true }]);
    expect(runs()).toHaveLength(2);
    expect(byId(target, "auto-verify-consent")).toBeNull();
  });

  it("runs nothing when it is kept off", async () => {
    answer = false;
    const target = render(TaskVerification, { taskId: "t1", revision: 1 });
    await settle();
    byId(target, "task-verify")!.click();
    await settle();
    byId(target, "auto-verify-keep-off")!.click();
    await settle();
    expect(saves()).toEqual([{ enabled: false }]);
    expect(runs()).toHaveLength(1);
  });

  it("shows on a card that waits for an answer, without a press", async () => {
    waiting = "ask";
    const target = render(TaskVerification, { taskId: "t1", revision: 1 });
    await settle();
    expect(byId(target, "verification-waiting")?.textContent).toBe(WAITING_LABELS.ask);
    expect(byId(target, "auto-verify-consent")).not.toBeNull();
    expect(runs()).toEqual([]);
  });

  it("is asked before the switch turns checks on with no model chosen", async () => {
    answer = false;
    const target = render(AutoVerifySettings, {});
    await settle();
    target.querySelector<HTMLElement>('[role="switch"]')!.click();
    await settle();
    expect(saves()).toEqual([]);
    expect(byId(target, "auto-verify-consent")).not.toBeNull();
  });

  it("is announced, takes the focus on a press and gives it back", async () => {
    const target = render(TaskVerification, { taskId: "t1", revision: 1 });
    await settle();
    byId(target, "task-verify")!.click();
    await settle();
    const question = byId(target, "auto-verify-consent")!;
    expect(question.getAttribute("role")).toBe("group");
    expect(document.getElementById(question.getAttribute("aria-labelledby")!)?.textContent).toBe(AUTO_VERIFY_QUESTION.title);
    expect(document.activeElement).toBe(question);
    byId(target, "auto-verify-keep-off")!.click();
    await settle();
    expect(document.activeElement).toBe(byId(target, "task-verify"));
  });

  it("does not start a second check for a card the host will start", async () => {
    waiting = "ask";
    const target = render(TaskVerification, { taskId: "t1", revision: 1 });
    await settle();
    byId(target, "task-verify")!.click();
    await settle();
    byId(target, "auto-verify-allow")!.click();
    await settle();
    expect(runs()).toHaveLength(1);
  });

  it("is read again before the switch gives up on turning checks on", async () => {
    let reads = 0;
    invoke.mockImplementation(async (command: string) => {
      if (command === "cmd_auto_verify_status") return { answer: false, state: "off", ask: reads++ === 0 ? null : true };
      return null;
    });
    const target = render(AutoVerifySettings, {});
    await settle();
    target.querySelector<HTMLElement>('[role="switch"]')!.click();
    await settle();
    expect(byId(target, "auto-verify-consent")).not.toBeNull();
    expect(saves()).toEqual([]);
  });

  it("can be kept off while the machine is too busy to read Manvi", async () => {
    invoke.mockImplementation(async (command: string) => {
      if (command === "cmd_auto_verify_status") return { answer: null, state: "busy", ask: null };
      return { answer: false, state: "off", ask: null };
    });
    const target = render(AutoVerifySettings, {});
    await settle();
    byId(target, "auto-verify-busy-keep-off")!.click();
    await settle();
    expect(saves()).toEqual([{ enabled: false }]);
  });
});

describe("a check that waits", () => {
  it("is carried on the verdict and ignored when unknown", () => {
    const read = (value: string) => decodeVerification({ ok: true, state: "none", stale: false, record: null, waiting: value });
    expect(read("off").waiting).toBe("off");
    expect(read("something new").waiting).toBeUndefined();
  });

  it("stays on the board for a card with no record", async () => {
    invoke.mockReset().mockResolvedValue(JSON.stringify({ ok: true, items: { a: { ok: true, state: "none", stale: false, record: null, waiting: "off" } } }));
    expect((await getVerdicts(["a"])).get("a")).toEqual({ state: "none", stale: false, waiting: "off" });
  });

  it("is not marked as a press unless it was one, as a wave's run is not", async () => {
    answer = true;
    await runVerification("t1");
    expect(runs().map((call) => call.input)).toEqual([{ id: "t1" }]);
  });
});
