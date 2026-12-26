// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The wiring a page-level "send to agent" uses when nothing is injected. */
import { beforeEach, describe, expect, it, vi } from "vitest";
import { repoStore } from "../stores/repoStore";
import { toastStore } from "../stores/toastStore";
import { terminalLaunchRequests } from "./launchRequests";
import { sendOutsideTextToAgent, sendToAgentFromPage } from "./sendFromPage";

vi.mock("../stores/repoStore", () => ({
  repoStore: { subscribe: (fn: (value: unknown) => void) => { fn({ currentPath: "/repo" }); return () => {}; }, setTerminalOpen: vi.fn() },
}));
vi.mock("../stores/toastStore", () => ({ toastStore: { error: vi.fn() } }));

beforeEach(() => { vi.clearAllMocks(); vi.restoreAllMocks(); });

describe("sendToAgentFromPage in the app", () => {
  it("opens the dock and asks the current repository's terminal to take the text", async () => {
    const request = vi.spyOn(terminalLaunchRequests, "requestReference").mockResolvedValue(undefined as never);
    await expect(sendToAgentFromPage("@file.ts", "/repo/wt")).resolves.toBe(true);
    expect(repoStore.setTerminalOpen).toHaveBeenCalledWith(true);
    expect(request).toHaveBeenCalledWith("/repo", "@file.ts", "/repo/wt");
  });

  it("toasts why the text did not go in", async () => {
    vi.spyOn(terminalLaunchRequests, "requestReference").mockRejectedValue(new Error("no agent tab"));
    await expect(sendToAgentFromPage("@file.ts")).resolves.toBe(false);
    expect(toastStore.error).toHaveBeenCalledWith(expect.stringContaining("no agent tab"));
  });

  it("asks for outside text to be kept out of a plain terminal", async () => {
    const request = vi.spyOn(terminalLaunchRequests, "requestReference").mockResolvedValue(undefined as never);
    await expect(sendOutsideTextToAgent("log", "/repo/wt")).resolves.toBe(true);
    expect(request).toHaveBeenCalledWith("/repo", "log", "/repo/wt", undefined, { outside: true });
  });
});
