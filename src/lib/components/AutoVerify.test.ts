// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

// No DOM library is installed, so the components are rendered on the server
// and what a press does is tested where it is decided.
import { readFileSync } from "node:fs";
import { render } from "svelte/server";
import { beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));

import AutoVerifyQuestion from "./AutoVerifyQuestion.svelte";
import { AUTO_VERIFY_QUESTION, startsAfterAnswer, switchStep, type AutoVerifyView } from "../workbench/autoVerify";
import { decodeVerification, getVerdicts, runVerification } from "../workbench/verification";

const read = (name: string) => readFileSync(new URL(name, import.meta.url), "utf8");
const view = (answer: boolean | null, ask: boolean | null): AutoVerifyView => ({ answer, state: "off", ask });
const calls: { method: string; input: Record<string, unknown> }[] = [];
beforeEach(() => {
  calls.length = 0;
  invoke.mockReset().mockImplementation(async (_command: string, args: Record<string, unknown>) => {
    calls.push({ method: args.method as string, input: JSON.parse(args.input as string) as Record<string, unknown> });
    return JSON.stringify({ ok: true });
  });
});

describe("the question before Claude checks a finished task", () => {
  it("names what is sent and both ends of the answer", () => {
    for (const part of ["title and acceptance criteria", "changed paths", "32 KB of the diff", "results of local checks", "names of related tests", "read other files in that worktree"]) {
      expect(AUTO_VERIFY_QUESTION.body).toContain(part);
    }
    expect(AUTO_VERIFY_QUESTION.body).not.toMatch(/secret|redact/i);
  });

  it("is a group named by its title, with both answers", () => {
    const { body } = render(AutoVerifyQuestion, { props: { onanswered: () => {} } });
    const label = /role="group" aria-labelledby="([^"]+)"/.exec(body)?.[1];
    expect(label).toBeTruthy();
    expect(body).toContain(`id="${label}">${AUTO_VERIFY_QUESTION.title}<`);
    for (const id of ["auto-verify-consent", "auto-verify-allow", "auto-verify-keep-off"]) expect(body).toContain(`data-testid="${id}"`);
  });

  it("is shown by a press or a waiting card, takes the focus on a press and gives it back", () => {
    const source = read("./TaskVerification.svelte");
    expect(source).toContain('e.code === "verification_needs_answer") pressAsks = true');
    expect(source).toContain('verification?.waiting === "ask"');
    expect(source).toContain("<AutoVerifyQuestion focus={pressAsks}");
    expect(source).toContain("verifyButton?.focus()");
    expect(read("./AutoVerifyQuestion.svelte")).toContain("if (focus) group?.focus()");
  });

  it("starts the check only when a press was allowed and the host will not start it", () => {
    expect(startsAfterAnswer(true, true, undefined)).toBe(true);
    expect(startsAfterAnswer(true, false, undefined)).toBe(false);
    expect(startsAfterAnswer(false, true, undefined)).toBe(false);
    expect(startsAfterAnswer(true, true, "ask")).toBe(false);
  });

  it("is asked before the switch turns checks on with no model chosen", async () => {
    const unread = () => Promise.reject(new Error("nothing is read again"));
    expect(await switchStep(true, view(false, true), unread)).toBe("ask");
    expect(await switchStep(true, view(null, false), unread)).toBe("save");
    expect(await switchStep(true, view(true, null), unread)).toBe("save");
    expect(await switchStep(false, view(null, null), unread)).toBe("save");
  });

  it("is read again before the switch gives up on turning checks on", async () => {
    expect(await switchStep(true, view(false, null), async () => view(false, true))).toBe("ask");
    expect(await switchStep(true, view(false, null), async () => view(false, null))).toBe("unreadable");
    expect(await switchStep(true, view(false, null), async () => null)).toBe("none");
  });

  it("can be kept off while the machine is too busy to read Manvi", () => {
    const source = read("./AutoVerifySettings.svelte");
    expect(source).toMatch(/view\?\.state === "busy"\}[\s\S]*?data-testid="auto-verify-busy-keep-off"[^>]*onclick=\{\(\) => void toggle\(false\)\}/);
  });
});

describe("a check that waits", () => {
  it("is carried on the verdict and ignored when unknown", () => {
    const decode = (value: string) => decodeVerification({ ok: true, state: "none", stale: false, record: null, waiting: value });
    expect(decode("off").waiting).toBe("off");
    expect(decode("local").waiting).toBe("local");
    expect(decode("something new").waiting).toBeUndefined();
  });

  it("stays on the board for a card with no record", async () => {
    invoke.mockReset().mockResolvedValue(JSON.stringify({ ok: true, items: { a: { ok: true, state: "none", stale: false, record: null, waiting: "off" } } }));
    expect((await getVerdicts(["a"])).get("a")).toEqual({ state: "none", stale: false, waiting: "off" });
  });

  it("is not marked as a press unless it was one, as a wave's run is not", async () => {
    await runVerification("t1");
    await runVerification("t1", { pressed: true });
    expect(calls.map((call) => call.input)).toEqual([{ id: "t1" }, { id: "t1", pressed: true }]);
  });
});
