// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("../ipc/invoke", async (original) => ({ ...(await original<typeof import("../ipc/invoke")>()), invoke }));

import { cancelPrompt, completePrompt, promptState } from "../stores/modalStore";
import { repoStore } from "../stores/repoStore";
import { pushNamedBranch } from "./pushBranch";

const target = { tabId: "t1", path: "/r/a" };
const to = { remote: "origin", url: "https://example.test/me/app.git" };

/** What the host answers without a confirmation, and with one. */
function host(unconfirmed: boolean, confirmed: boolean) {
  invoke.mockImplementation(async (command: string, args: { unconfirmed: boolean }) => {
    expect(command).toBe("cmd_push_destination");
    if (args.unconfirmed ? unconfirmed : confirmed) return to;
    throw new Error("`feat` would go to origin, but the checked-out branch `main` pushes to fork.");
  });
}

let push: ReturnType<typeof vi.spyOn>;
beforeEach(() => {
  push = vi.spyOn(repoStore, "push").mockResolvedValue({ ok: true });
});
afterEach(() => {
  cancelPrompt();
  invoke.mockReset();
  vi.restoreAllMocks();
});

describe("pushNamedBranch", () => {
  it("pushes without a question where one remote is meant", async () => {
    host(true, true);
    await pushNamedBranch("feat", target);
    expect(get(promptState)).toBeNull();
    expect(push).toHaveBeenCalledExactlyOnceWith(undefined, "feat", false, target);
  });

  it("names the destination first where two could be, and holds the push to it", async () => {
    host(false, true);
    const running = pushNamedBranch("feat", target);
    await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
    expect(get(promptState)!.options.message).toContain("to origin (https://example.test/me/app.git)");
    // The other remote too, as the host names it.
    expect(get(promptState)!.options.message).toContain("`main` pushes to fork.");
    expect(push).not.toHaveBeenCalled();
    completePrompt(true);
    await running;
    expect(push).toHaveBeenCalledExactlyOnceWith("origin", "feat", false, target, to);
  });

  it("pushes nothing when the person says no", async () => {
    host(false, true);
    const running = pushNamedBranch("feat", target);
    await vi.waitFor(() => expect(get(promptState)).not.toBeNull());
    cancelPrompt();
    expect(await running).toBeNull();
    expect(push).not.toHaveBeenCalled();
  });

  it("leaves a refusal without a destination to the push itself", async () => {
    host(false, false);
    await pushNamedBranch("feat", target);
    expect(get(promptState)).toBeNull();
    expect(push).toHaveBeenCalledExactlyOnceWith(undefined, "feat", false, target);
  });

  it("is what the branch list's Push runs", () => {
    const list = readFileSync(new URL("../components/BranchList.svelte", import.meta.url), "utf8");
    expect(list).toContain("void pushNamedBranch(name);");
    expect(list).not.toContain("repoStore.push(");
  });
});
